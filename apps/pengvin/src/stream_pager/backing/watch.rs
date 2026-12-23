//! `PENGVIN_STALL_WATCH=<ms>` (off by default): a stock block that takes this long to make is
//! reported with what the host's memory did meanwhile.
//!
//! Compactions and direct reclaims in that time point at memory; none of them, with whole pages
//! free before, point at the driver waiting for something else. The counts are the whole host's.

use std::time::Duration;

const COUNTS: [&str; 5] = [
    "compact_stall",
    "compact_fail",
    "allocstall_normal",
    "allocstall_movable",
    "pgsteal_direct",
];
/// What the gathering before a block got: huge pages, or small ones in their place.
const GATHERED: [&str; 2] = ["thp_fault_alloc", "thp_fault_fallback"];

pub(super) struct Watch {
    least: Option<Duration>,
    gathered: [u64; GATHERED.len()],
}

pub(super) struct Before {
    counts: [u64; COUNTS.len()],
    huge: [u64; GATHERED.len()],
    whole: usize,
}

fn counts<const N: usize>(names: [&str; N], vmstat: &str) -> [u64; N] {
    let mut out = [0; N];
    for (name, n) in vmstat.lines().filter_map(|line| line.split_once(' ')) {
        if let Some(i) = names.iter().position(|count| *count == name) {
            out[i] = n.trim().parse().unwrap_or(0);
        }
    }
    out
}

fn now() -> Option<Before> {
    let vmstat = std::fs::read_to_string("/proc/vmstat").ok()?;
    Some(Before {
        counts: counts(COUNTS, &vmstat),
        huge: counts(GATHERED, &vmstat),
        whole: super::whole::pages(&std::fs::read_to_string("/proc/buddyinfo").ok()?),
    })
}

pub(crate) fn least() -> Option<Duration> {
    let ms = std::env::var("PENGVIN_STALL_WATCH").ok()?.parse().ok()?;
    (ms != 0).then(|| Duration::from_millis(ms))
}

impl Watch {
    pub(super) fn from_env() -> Self {
        Self { least: least(), gathered: [0; 2] }
    }

    pub(super) fn before(&self) -> Option<Before> {
        self.least.and_then(|_| now())
    }

    /// Keeps what a gathering that began at `before` got, for the blocks made after it.
    pub(super) fn gathered(&mut self, before: Option<Before>) {
        if let Some((before, after)) = before.zip(now()) {
            self.gathered = std::array::from_fn(|i| after.huge[i].saturating_sub(before.huge[i]));
        }
    }

    pub(super) fn after(&self, before: &Before, took: Duration, stock: usize) {
        if self.least.is_none_or(|least| took < least) {
            return;
        }
        let Some(after) = now() else { return };
        let [compact_stall, compact_fail, allocstall_normal, allocstall_movable, pgsteal_direct] =
            std::array::from_fn(|i| after.counts[i].saturating_sub(before.counts[i]));
        tracing::info!(
            us = took.as_micros() as u64,
            stock,
            whole_before = before.whole,
            whole_after = after.whole,
            compact_stall,
            compact_fail,
            allocstall_normal,
            allocstall_movable,
            pgsteal_direct,
            gathered_huge = self.gathered[0],
            gathered_small = self.gathered[1],
            "NV05: a slow stock block"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_counts_are_found_by_their_whole_name() {
        let text = "allocstall_normal 7\ncompact_stall 3\nthp_fault_fallback 5\nthp_fault_fallback_charge 9\n";
        assert_eq!(counts(COUNTS, text), [3, 0, 7, 0, 0]);
        assert_eq!(counts(GATHERED, text), [0, 5]);
    }
}
