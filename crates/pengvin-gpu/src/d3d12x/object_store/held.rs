//! `PENGVIN_SHADERS_HELD=<MiB>` (1..=1024): the shader objects read ahead at the start are kept in our own memory, up
//! to that many MiB, and cold shader code stays packed in memory instead of going to the spill file.
//!
//! Read ahead alone leaves the files in the kernel's page cache. The title runs under a memory limit and streams
//! gigabytes, so those pages are taken back, and the first draw with a stored object then waits for the disk while
//! the frame waits for it (17 ms for one object on an RX 7600 with 16 GB of RAM).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

static LIMIT: OnceLock<u64> = OnceLock::new();
static HELD: RwLock<Option<HashMap<PathBuf, Box<[u8]>>>> = RwLock::new(None);

fn parse(value: &str) -> u64 {
    value.trim().parse::<u64>().ok().filter(|mib| (1..=1024).contains(mib)).map_or(0, |mib| mib << 20)
}

/// The most bytes to hold; 0 when off.
pub(crate) fn limit() -> u64 {
    *LIMIT.get_or_init(|| std::env::var("PENGVIN_SHADERS_HELD").map_or(0, |value| parse(&value)))
}

pub(super) fn keep(entries: HashMap<PathBuf, Box<[u8]>>) {
    *HELD.write().unwrap_or_else(|e| e.into_inner()) = Some(entries);
}

/// An entry file's bytes: ours when held, else the file's.
pub(super) fn read(path: &Path) -> std::io::Result<Vec<u8>> {
    if let Some(bytes) = HELD.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|held| held.get(path)) {
        return Ok(bytes.to_vec());
    }
    std::fs::read(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_size_in_range_turns_it_on() {
        assert_eq!(parse("256"), 256 << 20);
        for off in ["", "0", "1025", "-1", "x"] {
            assert_eq!(parse(off), 0, "{off}");
        }
    }

    #[test]
    fn a_held_entry_is_served_without_its_file_and_others_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let (held, plain, gone) = (dir.path().join("held"), dir.path().join("plain"), dir.path().join("gone"));
        std::fs::write(&plain, [2; 3]).unwrap();
        keep(HashMap::from([(held.clone(), vec![1; 4].into_boxed_slice())]));
        assert_eq!(read(&held).unwrap(), [1; 4]);
        assert_eq!(read(&plain).unwrap(), [2; 3]);
        assert_eq!(read(&gone).unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }
}
