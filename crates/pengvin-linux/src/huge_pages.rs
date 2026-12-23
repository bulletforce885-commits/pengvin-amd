//! Joins the process's fully used private memory into 2 MiB pages.
//!
//! Heaps that grow a few pages at a time never get a huge page when they fault, and khugepaged takes many minutes to
//! reach them. `MADV_COLLAPSE` does the same work now, from inside the process and without root. The contents and the
//! addresses stay as they are; only the page size under them changes.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::time::Duration;

const HUGE: usize = 2 << 20;
const PAGE: usize = 4 << 10;
const PAGES: usize = HUGE / PAGE;
/// A chunk with more holes than this is left alone: joining it would spend memory nobody asked for.
const HOLES: usize = 16;
/// Joins in one pass, and the rest between two of them, so page faults elsewhere are never held up for long.
const PER_PASS: usize = 96;
const REST: Duration = Duration::from_millis(3);
const PASS: Duration = Duration::from_secs(4);
/// Passes before a chunk already tried is looked at again.
const AGAIN: u32 = 30;

/// The 2 MiB chunks wholly inside `line`'s mapping, when it is private, writable, anonymous memory.
fn chunks(line: &str) -> Option<Range<usize>> {
    let mut fields = line.split_ascii_whitespace();
    let (start, end) = fields.next()?.split_once('-')?;
    let access = fields.next()?;
    let (_offset, _device, inode) = (fields.next()?, fields.next()?, fields.next()?);
    if access != "rw-p" || inode != "0" || !matches!(fields.next(), None | Some("[heap]")) {
        return None;
    }
    let start = usize::from_str_radix(start, 16).ok()?.checked_next_multiple_of(HUGE)?;
    let end = usize::from_str_radix(end, 16).ok()? / HUGE * HUGE;
    (start < end).then_some(start..end)
}

/// Whether nearly every page of the chunk at `at` is in memory.
fn used(pagemap: &File, at: usize) -> io::Result<bool> {
    let mut entries = [0u8; PAGES * 8];
    pagemap.read_exact_at(&mut entries, (at / PAGE * 8) as u64)?;
    let holes = entries.chunks_exact(8).filter(|e| e[7] & 0x80 == 0).count();
    Ok(holes <= HOLES)
}

fn join(at: usize) -> bool {
    // SAFETY: MADV_COLLAPSE keeps the contents and protection of the range; a range unmapped meanwhile is an error.
    unsafe { libc::madvise(at as *mut libc::c_void, HUGE, libc::MADV_COLLAPSE) == 0 }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Pass {
    pub joined: usize,
    pub refused: usize,
}

#[derive(Default)]
pub struct Joiner {
    pass: u32,
    tried: HashMap<usize, u32>,
}

impl Joiner {
    pub fn pass(&mut self) -> io::Result<Pass> {
        self.pass += 1;
        let now = self.pass;
        self.tried.retain(|_, &mut at| now - at < AGAIN);
        let maps = std::fs::read_to_string("/proc/self/maps")?;
        let pagemap = File::open("/proc/self/pagemap")?;
        let mut done = Pass::default();
        for at in maps.lines().filter_map(chunks).flat_map(|r| r.step_by(HUGE)) {
            if done.joined + done.refused == PER_PASS {
                break;
            }
            if self.tried.contains_key(&at) || !used(&pagemap, at)? {
                continue;
            }
            self.tried.insert(at, now);
            if join(at) {
                done.joined += 1;
            } else {
                done.refused += 1;
            }
            std::thread::sleep(REST);
        }
        Ok(done)
    }
}

/// Runs passes for as long as the process lives.
pub fn keep(mut report: impl FnMut(Pass)) -> io::Error {
    let mut joiner = Joiner::default();
    loop {
        std::thread::sleep(PASS);
        match joiner.pass() {
            Ok(done) => report(done),
            Err(error) => return error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_private_writable_anonymous_memory_is_joined() {
        assert_eq!(chunks("7f0000001000-7f0000600000 rw-p 00000000 00:00 0"), Some(0x7f00_0020_0000..0x7f00_0060_0000));
        assert_eq!(chunks("55a000000000-55a000200000 rw-p 00000000 00:00 0      [heap]"), Some(0x55a0_0000_0000..0x55a0_0020_0000));
        assert_eq!(chunks("7f0000001000-7f0000300000 rw-p 00000000 00:00 0"), None);
        for line in [
            "7f0000000000-7f0000600000 r--p 00000000 00:00 0",
            "7f0000000000-7f0000600000 rw-s 00000000 00:01 7 /memfd:title heap (deleted)",
            "7f0000000000-7f0000600000 rw-p 00000000 00:20 9 /usr/lib/x.so",
            "7ff000000000-7ff000600000 rw-p 00000000 00:00 0      [stack]",
        ] {
            assert_eq!(chunks(line), None, "{line}");
        }
    }

    #[test]
    fn joining_keeps_the_contents() {
        let len = 4 * HUGE;
        // SAFETY: a fresh private mapping, written and read only within its length and unmapped once.
        unsafe {
            let at = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
            assert_ne!(at, libc::MAP_FAILED);
            assert_eq!(libc::madvise(at, len, libc::MADV_NOHUGEPAGE), 0);
            let bytes = std::slice::from_raw_parts_mut(at.cast::<u8>(), len);
            for (i, byte) in bytes.iter_mut().enumerate() {
                *byte = (i / PAGE + i) as u8;
            }
            assert_eq!(libc::madvise(at, len, libc::MADV_HUGEPAGE), 0);
            let first = at.addr().next_multiple_of(HUGE);
            assert!(used(&File::open("/proc/self/pagemap").unwrap(), first).unwrap());
            join(first);
            assert!(bytes.iter().enumerate().all(|(i, &byte)| byte == (i / PAGE + i) as u8));
            libc::munmap(at, len);
        }
    }
}
