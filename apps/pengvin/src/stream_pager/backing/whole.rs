//! `PENGVIN_STOCK_WHOLE=<pages>` (off by default): a block is made in a calm moment only while the
//! host has at least this many free 2 MiB pages in one piece.
//!
//! What [`super::gather`] puts together can be gone, or split, before the driver asks for it. The
//! driver then compacts memory itself, under what the title's submissions bind: 72 and 76 ms for one
//! block, a frame of 95 and of 98 ms. A stock that is not low can wait for the next calm moment.

/// The order of a 2 MiB page in 4 KiB ones.
const ORDER: usize = 9;

pub(super) fn from_env() -> usize {
    std::env::var("PENGVIN_STOCK_WHOLE").ok().and_then(|v| v.parse().ok()).filter(|n| (1..=64).contains(n)).unwrap_or(0)
}

/// How many 2 MiB pages the free pieces of `/proc/buddyinfo` hold, of the zones the driver is served from.
pub(super) fn pages(buddyinfo: &str) -> usize {
    buddyinfo
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace().skip_while(|field| *field != "zone").skip(1);
            matches!(fields.next()?, "Normal" | "DMA32").then_some(fields)
        })
        .map(|fields| {
            fields.enumerate().skip(ORDER).map(|(order, n)| n.parse::<usize>().unwrap_or(0) << (order - ORDER)).sum::<usize>()
        })
        .sum()
}

/// Whether at least `least` are free; true where the kernel does not tell.
pub(super) fn ready(least: usize) -> bool {
    std::fs::read_to_string("/proc/buddyinfo").map_or(true, |text| pages(&text) >= least)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_pieces_of_the_drivers_zones_count() {
        let text = "Node 0, zone      DMA      0      1      0      0      0      0      0      0      1      2      2 \n\
                    Node 0, zone    DMA32    203    171    109    174    174    269    354    251    139      1      0 \n\
                    Node 0, zone   Normal  31860  10108   3744   1864    617    244     19      2      9      3      2 \n";
        assert_eq!(pages(text), 1 + 3 + 2 * 2);
        assert_eq!(pages(""), 0);
    }
}
