//! `PENGVIN_STOCK_CALM=<blocks>` (off by default): the block stock holds this many from the load on
//! and is topped up in calm moments.
//!
//! Making a block asks the driver for a 2 MiB page. When the host's free memory is in pieces the
//! kernel compacts it first, about 20 ms a block, holding what the title's submissions bind under:
//! 92 blocks made while a car turned into a new avenue held one frame for 165 ms. A stock that is
//! full before the burst serves it, and is made again once nothing was taken for a while. Two
//! seconds and ten blocks a second were not calm enough: a car on a highway met the refill of the
//! corner before it (eight frames over 50 ms in twelve seconds).

use std::time::{Duration, Instant};

/// Under this many blocks the stock is topped up at once, a burst or not.
pub(super) const LOW: usize = 16;
/// Blocks made at a time while the stock is low.
const LOW_STEP: usize = 4;
/// Nothing taken for this long is a calm moment.
const QUIET: Duration = Duration::from_secs(6);
/// Between two blocks made in a calm moment.
const APART: Duration = Duration::from_millis(500);
/// What the stock may be asked to hold: 128 MiB to 1 GiB.
const BLOCKS: std::ops::RangeInclusive<usize> = 64..=512;

pub(super) struct Calm {
    pub(super) blocks: usize,
    last: usize,
    taken: Instant,
    made: Option<Instant>,
}

impl Calm {
    pub(super) fn from_env(now: Instant) -> Option<Self> {
        let blocks = std::env::var("PENGVIN_STOCK_CALM").ok()?.parse().ok()?;
        BLOCKS.contains(&blocks).then(|| Self::new(blocks, now))
    }

    fn new(blocks: usize, now: Instant) -> Self {
        Self {
            blocks,
            last: 0,
            taken: now,
            made: None,
        }
    }

    /// The stock's level when a refill ends, to tell what the title takes until the next.
    pub(super) fn left(&mut self, have: usize) {
        self.last = have;
    }

    /// How many blocks the stock is brought to now, of the `full` it holds at most.
    pub(super) fn target(&mut self, have: usize, full: usize, now: Instant) -> usize {
        if have < self.last {
            self.taken = now;
        }
        if have >= full {
            return full;
        }
        if have < LOW {
            return (have + LOW_STEP).min(full);
        }
        let quiet = now.duration_since(self.taken) >= QUIET;
        if quiet
            && self
                .made
                .is_none_or(|made| now.duration_since(made) >= APART)
        {
            self.made = Some(now);
            return have + 1;
        }
        have
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_burst_is_served_without_making_blocks() {
        let start = Instant::now();
        let mut calm = Calm::new(128, start);
        calm.left(128);
        for (i, have) in (LOW..128).rev().enumerate() {
            assert_eq!(
                calm.target(have, 128, start + ms(5000 + 20 * i as u64)),
                have
            );
            calm.left(have);
        }
    }

    #[test]
    fn a_low_stock_is_filled_during_a_burst() {
        let start = Instant::now();
        let mut calm = Calm::new(128, start);
        calm.left(LOW);
        assert_eq!(calm.target(LOW - 1, 128, start), LOW - 1 + LOW_STEP);
        assert_eq!(calm.target(0, 2, start), 2);
    }

    #[test]
    fn a_calm_moment_makes_one_block_at_a_time_until_full() {
        let start = Instant::now();
        let mut calm = Calm::new(128, start);
        calm.left(100);
        assert_eq!(calm.target(100, 128, start + ms(5999)), 100);
        assert_eq!(calm.target(100, 128, start + ms(6000)), 101);
        calm.left(101);
        assert_eq!(calm.target(101, 128, start + ms(6020)), 101);
        assert_eq!(calm.target(101, 128, start + ms(6500)), 102);
        calm.left(102);
        assert_eq!(calm.target(128, 128, start + ms(9000)), 128);
    }

    #[test]
    fn a_smaller_ceiling_never_grows_the_stock() {
        let now = Instant::now();
        assert_eq!(Calm::new(128, now).target(40, 10, now + ms(9000)), 10);
        assert_eq!(Calm::new(128, now).target(0, 0, now), 0);
    }
}
