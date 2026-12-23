//! `PENGVIN_STOCK_GATHER=<pages>` (off by default): free memory is put together before a block is made.
//!
//! The kernel compacts memory inside the driver's allocation of a 2 MiB page, holding what the
//! title's submissions bind under. The same compaction in an anonymous mapping of ours holds only
//! this thread: huge pages are faulted in and given back, and the driver finds them whole.

use std::time::{Duration, Instant};

const HUGE: usize = super::GRAIN;
/// At most 64 MiB at a time.
const MOST: usize = 32;

pub(super) fn from_env() -> usize {
    std::env::var("PENGVIN_STOCK_GATHER")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|n| (1..=MOST).contains(n))
        .unwrap_or(0)
}

/// `PENGVIN_STOCK_COLLAPSE=1` (off by default): each page is asked for with `MADV_COLLAPSE`, which
/// says when there is none, where a fault under `MADV_HUGEPAGE` quietly takes small pages instead.
pub(super) fn collapses() -> bool {
    std::env::var("PENGVIN_STOCK_COLLAPSE").is_ok_and(|v| v == "1")
}

/// How long nothing is gathered after a gathering that got nothing: twice as long each time.
#[derive(Default)]
pub(super) struct Rest {
    until: Option<Instant>,
    last: Duration,
}

impl Rest {
    const FIRST: Duration = Duration::from_secs(1);
    const LONGEST: Duration = Duration::from_secs(8);

    pub(super) fn over(&self, now: Instant) -> bool {
        self.until.is_none_or(|until| now >= until)
    }

    pub(super) fn after(&mut self, got: usize, now: Instant) {
        if got != 0 {
            *self = Self::default();
            return;
        }
        self.last = (self.last * 2).clamp(Self::FIRST, Self::LONGEST);
        self.until = Some(now + self.last);
    }
}

/// Puts up to `pages` huge pages together and gives them back: how many it got, or how many it asked
/// for when it does not `collapse`, as faults do not tell. Collapsing ends at the first refusal.
pub(super) fn gather(pages: usize, collapse: bool) -> usize {
    let mut got = 0;
    let len = (pages + 1) * HUGE;
    // SAFETY: a new private anonymous mapping, touched only inside its length and unmapped here.
    unsafe {
        let at = libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
            -1,
            0,
        );
        if at == libc::MAP_FAILED {
            return 0;
        }
        let first = at.cast::<u8>().add(at.cast::<u8>().align_offset(HUGE));
        if !collapse {
            libc::madvise(first.cast(), pages * HUGE, libc::MADV_HUGEPAGE);
        }
        for page in 0..pages {
            let page = first.add(page * HUGE);
            page.write_volatile(1);
            if collapse && libc::madvise(page.cast(), HUGE, libc::MADV_COLLAPSE) != 0 {
                break;
            }
            got += 1;
        }
        libc::munmap(at, len);
    }
    got
}

/// What making blocks cost since the last report: how many, how long in all and at most, and the
/// same of the gathering before them. Reported every few seconds while blocks are made.
pub(super) struct Costs {
    since: Instant,
    made: [u64; 3],
    gathered: [u64; 3],
    put_off: u64,
}

impl Costs {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            since: now,
            made: [0; 3],
            gathered: [0; 3],
            put_off: 0,
        }
    }

    pub(super) fn made(&mut self, started: Instant) {
        add(&mut self.made, started);
    }

    pub(super) fn gathered(&mut self, started: Instant) {
        add(&mut self.gathered, started);
    }

    /// A block left for later, as no free 2 MiB page was whole.
    pub(super) fn put_off(&mut self) {
        self.put_off += 1;
    }

    pub(super) fn report(&mut self, stock: usize, now: Instant) {
        if self.made[0] + self.put_off == 0 || now.duration_since(self.since).as_secs() < 5 {
            return;
        }
        let ([made, made_us, made_most_us], [gathers, gather_us, gather_most_us]) =
            (self.made, self.gathered);
        tracing::info!(
            made,
            made_us,
            made_most_us,
            gathers,
            gather_us,
            gather_most_us,
            put_off = self.put_off,
            stock,
            "NV05: what making stock blocks cost"
        );
        *self = Self::new(now);
    }
}

fn add(cost: &mut [u64; 3], started: Instant) {
    let us = started.elapsed().as_micros() as u64;
    *cost = [cost[0] + 1, cost[1] + us, cost[2].max(us)];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gathering_that_gets_nothing_rests_longer_each_time() {
        let now = Instant::now();
        let mut rest = Rest::default();
        assert!(rest.over(now));
        for secs in [1, 2, 4, 8, 8] {
            rest.after(0, now);
            assert!(!rest.over(now + Duration::from_millis(secs * 1000 - 1)));
            assert!(rest.over(now + Duration::from_secs(secs)));
        }
        rest.after(3, now);
        assert!(rest.over(now));
        rest.after(0, now);
        assert!(rest.over(now + Duration::from_secs(1)));
    }

    #[test]
    fn gathering_leaves_nothing_mapped_behind() {
        let mapped = || {
            let maps = std::fs::read_to_string("/proc/self/statm").unwrap();
            maps.split(' ').next().unwrap().parse::<usize>().unwrap() * 4096
        };
        let before = mapped();
        // A leak would be 8 GiB: far past what the other tests' threads map meanwhile.
        for _ in 0..1024 {
            assert!(gather(1, false) == 1);
            gather(1, true);
        }
        assert!(mapped() < before + 2048 * HUGE);
    }
}
