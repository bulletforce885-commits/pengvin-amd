//! The switches PengVIn AMD turns on by itself. Each stays an environment variable, so one can be turned off for a run
//! (`PENGVIN_PREGROW_RAM=0`) or all of them at once (`PENGVIN_AMD_DEFAULTS=0`).

/// Measured together on an RX 7600 with a Ryzen 5 5500 and 16 GB of RAM. They belong together: `STOCK_WHOLE` needs
/// `STOCK_CALM` and `STOCK_GATHER`, and `FENCE_OPEN` guards the memory the pager reuses.
const SWITCHES: [(&str, &str); 20] = [
    ("PENGVIN_STOCK_CALM", "256"),
    ("PENGVIN_STOCK_GATHER", "8"),
    ("PENGVIN_STOCK_WHOLE", "2"),
    ("PENGVIN_STOCK_COLLAPSE", "1"),
    ("PENGVIN_PREGROW_RAM", "1"),
    ("PENGVIN_DRAIN_LATE", "256"),
    ("PENGVIN_REREAD_SPARSE", "1"),
    ("PENGVIN_ONE_KEEP", "1"),
    ("PENGVIN_FENCE_OPEN", "1"),
    ("PENGVIN_TABLE_LANES", "1"),
    ("PENGVIN_VIEW_GENS", "1"),
    ("PENGVIN_NATIVE_MIXER", "1"),
    ("PENGVIN_OPUS_C", "1"),
    ("PENGVIN_FWPOOL_PEEK", "1"),
    ("PENGVIN_AHEAD", "1"),
    ("PENGVIN_SLOTMAP_PREFETCH", "1"),
    ("PENGVIN_QUEUE_SCRATCH", "1"),
    ("PENGVIN_STAGING_CARD", "1"),
    ("PENGVIN_NATIVE_TABLES", "1"),
    ("PENGVIN_FULL_REFLECTIONS", "1"),
];

/// The limit on woken simulation workers, for a CPU with fewer threads than the console's 14 (measured with 12).
const JOB_WAKE_MAX: (&str, &str) = ("PENGVIN_JOB_WAKE_MAX", "7");
const CONSOLE_THREADS: usize = 14;

/// The switches that hold more RAM ready. Below this much they are left off: a computer sold with 16 GB shows less,
/// as firmware and an integrated GPU keep some.
const HOLDS_RAM: [&str; 5] = [
    "PENGVIN_STOCK_CALM",
    "PENGVIN_STOCK_GATHER",
    "PENGVIN_STOCK_WHOLE",
    "PENGVIN_STOCK_COLLAPSE",
    "PENGVIN_PREGROW_RAM",
];
const ENOUGH_RAM_KIB: u64 = 12 << 20;

/// The computer's RAM; 0 when it cannot be read, which leaves [`HOLDS_RAM`] off.
fn ram_kib() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| mem_total(&text))
        .unwrap_or(0)
}

fn mem_total(meminfo: &str) -> Option<u64> {
    meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// What to set on this computer, given what the environment holds already.
fn missing(
    threads: usize,
    ram_kib: u64,
    is_set: impl Fn(&str) -> bool,
) -> Vec<(&'static str, &'static str)> {
    let wake = (threads < CONSOLE_THREADS).then_some(JOB_WAKE_MAX);
    SWITCHES
        .into_iter()
        .filter(|(name, _)| ram_kib >= ENOUGH_RAM_KIB || !HOLDS_RAM.contains(name))
        .chain(wake)
        .filter(|(name, _)| !is_set(name))
        .collect()
}

/// Sets every switch the environment leaves out.
///
/// # Safety
/// No other thread may be running.
pub unsafe fn apply() {
    if std::env::var_os("PENGVIN_AMD_DEFAULTS").is_some_and(|value| value == "0") {
        return;
    }
    let threads = std::thread::available_parallelism().map_or(CONSOLE_THREADS, usize::from);
    for (name, value) in missing(threads, ram_kib(), |name| std::env::var_os(name).is_some()) {
        // SAFETY: the caller runs no other thread.
        unsafe { std::env::set_var(name, value) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_switch_set_by_hand_is_kept() {
        let set = missing(16, 16 << 20, |name| name == "PENGVIN_PREGROW_RAM");
        assert_eq!(set.len(), SWITCHES.len() - 1);
        assert!(set.iter().all(|(name, _)| *name != "PENGVIN_PREGROW_RAM"));
    }

    #[test]
    fn only_a_cpu_with_fewer_threads_than_the_console_gets_the_worker_limit() {
        assert!(missing(12, 16 << 20, |_| false).contains(&JOB_WAKE_MAX));
        assert!(!missing(16, 16 << 20, |_| false).contains(&JOB_WAKE_MAX));
    }

    #[test]
    fn a_computer_with_little_ram_gets_no_reserve() {
        let total = mem_total("MemTotal:        8011234 kB\nMemFree:  1 kB\n").unwrap();
        let set = missing(16, total, |_| false);
        assert_eq!(set.len(), SWITCHES.len() - HOLDS_RAM.len());
        assert!(set.iter().all(|(name, _)| !HOLDS_RAM.contains(name)));
    }
}
