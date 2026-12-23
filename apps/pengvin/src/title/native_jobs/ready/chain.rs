//! `PENGVIN_CHAIN_STATS=1` (off by default): lightweight DAG critical-path tracker for
//! `native_jobs/ready/worker.rs`. Tracks the longest parent->child chain in microseconds
//! using a fixed lock-free table (zero cost when disabled), batches per-thread job counts
//! every 256 jobs to avoid global cache-line contention, records thread CPU time
//! (`CLOCK_THREAD_CPUTIME_ID`) alongside wall time, and logs a 5 s summary.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

static ENABLED: LazyLock<bool> =
    LazyLock::new(|| std::env::var_os("PENGVIN_CHAIN_STATS").is_some_and(|v| v == "1"));

#[inline(always)]
pub(super) fn enabled() -> bool {
    *ENABLED
}

const SLOTS: usize = 4096;
const MASK: usize = SLOTS - 1;
const LOCAL_FLUSH: u32 = 256;
const LOG_EVERY: Duration = Duration::from_secs(5);

struct ChainTable([AtomicU64; SLOTS]);

impl ChainTable {
    const fn new() -> Self {
        Self([const { AtomicU64::new(0) }; SLOTS])
    }

    #[inline(always)]
    fn slot(addr: usize) -> (usize, u32) {
        let h = ((addr >> 4) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        (((h >> 52) as usize) & MASK, ((addr >> 4) as u32) | 1)
    }

    #[inline(always)]
    fn take(&self, addr: usize) -> u32 {
        let (idx, tag) = Self::slot(addr);
        let cur = self.0[idx].load(Ordering::Acquire);
        if (cur >> 32) as u32 == tag {
            let _ = self.0[idx].compare_exchange(cur, 0, Ordering::Relaxed, Ordering::Relaxed);
            cur as u32
        } else {
            0
        }
    }

    #[inline(always)]
    fn propagate(&self, child_addr: usize, parent_chain_us: u32) {
        let (idx, tag) = Self::slot(child_addr);
        let cell = &self.0[idx];
        let mut cur = cell.load(Ordering::Relaxed);
        loop {
            let cur_tag = (cur >> 32) as u32;
            let best = if cur_tag == tag {
                (cur as u32).max(parent_chain_us)
            } else {
                parent_chain_us
            };
            let next = (u64::from(tag) << 32) | u64::from(best);
            if next == cur {
                return;
            }
            match cell.compare_exchange_weak(cur, next, Ordering::Release, Ordering::Relaxed) {
                Ok(_) => return,
                Err(seen) => cur = seen,
            }
        }
    }
}

static TABLE: ChainTable = ChainTable::new();
static MAX_CHAIN_US: AtomicU64 = AtomicU64::new(0);

#[derive(Default, Clone, Copy)]
struct FamilyStat {
    total_us: u64,
    total_cpu_us: u64,
    max_us: u32,
    max_cpu_us: u32,
    calls: u32,
    queue: u8,
}

struct Window {
    since: Instant,
    frames_start: u64,
    longest_chain_us: u32,
    longest_end_rva: usize,
    longest_self_us: u32,
    longest_self_cpu_us: u32,
    longest_queue: u8,
    heavy: HashMap<usize, FamilyStat>,
}

impl Window {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            frames_start: pengvin_gpu::frames_begun(),
            longest_chain_us: 0,
            longest_end_rva: 0,
            longest_self_us: 0,
            longest_self_cpu_us: 0,
            longest_queue: 0,
            heavy: HashMap::new(),
        }
    }
}

static WINDOW: LazyLock<Mutex<Window>> = LazyLock::new(|| Mutex::new(Window::new()));
static JOBS_SEEN: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static LOCAL_JOBS: Cell<u32> = const { Cell::new(0) };
}

#[inline(always)]
fn bump_local_batch(local: &Cell<u32>, global: &AtomicU64) -> bool {
    let next = local.get().wrapping_add(1);
    if next >= LOCAL_FLUSH {
        local.set(0);
        let total = global.fetch_add(u64::from(next), Ordering::Relaxed) + u64::from(next);
        (total & 4095) < u64::from(LOCAL_FLUSH)
    } else {
        local.set(next);
        false
    }
}

#[inline(always)]
pub(super) fn thread_cpu_us() -> u64 {
    #[cfg(target_os = "linux")]
    {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `ts` is a valid writable `libc::timespec` for `clock_gettime`.
        if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) } == 0 {
            return (ts.tv_sec as u64)
                .saturating_mul(1_000_000)
                .saturating_add((ts.tv_nsec as u64) / 1_000);
        }
    }
    0
}

#[inline(always)]
pub(super) fn take_parent_us(job_addr: usize) -> u32 {
    TABLE.take(job_addr)
}

#[inline(always)]
pub(super) fn propagate(child_addr: usize, chain_us: u32) {
    TABLE.propagate(child_addr, chain_us);
}

pub(super) fn finish(rva: usize, queue: u8, self_us: u32, cpu_us: u32, chain_us: u32) {
    let check_log = LOCAL_JOBS.with(|c| bump_local_batch(c, &JOBS_SEEN));
    let is_new_max = u64::from(chain_us) > MAX_CHAIN_US.load(Ordering::Relaxed);
    let is_heavy = self_us >= 250;
    if !is_new_max && !is_heavy && !check_log {
        return;
    }
    let Ok(mut w) = WINDOW.try_lock() else {
        return;
    };
    if chain_us > w.longest_chain_us {
        w.longest_chain_us = chain_us;
        w.longest_end_rva = rva;
        w.longest_self_us = self_us;
        w.longest_self_cpu_us = cpu_us;
        w.longest_queue = queue;
        MAX_CHAIN_US.store(u64::from(chain_us), Ordering::Relaxed);
    }
    if is_heavy {
        let e = w.heavy.entry(rva).or_insert(FamilyStat {
            total_us: 0,
            total_cpu_us: 0,
            max_us: 0,
            max_cpu_us: 0,
            calls: 0,
            queue,
        });
        e.total_us += u64::from(self_us);
        e.total_cpu_us += u64::from(cpu_us);
        if self_us >= e.max_us {
            e.max_us = self_us;
            e.max_cpu_us = cpu_us;
        }
        e.calls += 1;
    }
    if w.since.elapsed() >= LOG_EVERY {
        let now_frames = pengvin_gpu::frames_begun();
        let frames = now_frames.saturating_sub(w.frames_start).max(1);
        let jobs = JOBS_SEEN.swap(0, Ordering::Relaxed);
        let mut top: Vec<(usize, FamilyStat)> = w.heavy.drain().collect();
        top.sort_unstable_by(|a, b| b.1.max_us.cmp(&a.1.max_us));
        top.truncate(5);
        let top_str = top
            .iter()
            .map(|(rva, s)| {
                format!(
                    "{rva:#x}(q{},max={:.2}ms,cpu={:.2}ms,sum={:.2}ms/f,csum={:.2}ms/f,n={})",
                    s.queue,
                    s.max_us as f64 / 1000.0,
                    s.max_cpu_us as f64 / 1000.0,
                    s.total_us as f64 / (frames as f64 * 1000.0),
                    s.total_cpu_us as f64 / (frames as f64 * 1000.0),
                    s.calls
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        let end_wait_us = w.longest_self_us.saturating_sub(w.longest_self_cpu_us);
        tracing::info!(
            frames,
            jobs,
            longest_chain_ms = format_args!("{:.2}", w.longest_chain_us as f64 / 1000.0),
            end_rva = format_args!("{:#x}", w.longest_end_rva),
            end_self_ms = format_args!("{:.2}", w.longest_self_us as f64 / 1000.0),
            end_cpu_ms = format_args!("{:.2}", w.longest_self_cpu_us as f64 / 1000.0),
            end_wait_ms = format_args!("{:.2}", end_wait_us as f64 / 1000.0),
            end_queue = w.longest_queue,
            top_heavy = %top_str,
            "native_jobs: chain stats"
        );
        w.since = Instant::now();
        w.frames_start = now_frames;
        w.longest_chain_us = 0;
        w.longest_end_rva = 0;
        w.longest_self_us = 0;
        w.longest_self_cpu_us = 0;
        w.longest_queue = 0;
        MAX_CHAIN_US.store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chain_table_tracks_longest_diamond_dag_critical_path() {
        let t = ChainTable::new();
        let (a, b, c, d) = (0x1000usize, 0x2000usize, 0x3000usize, 0x4000usize);

        // Root A takes 100 us -> propagates to B and C.
        let a_chain = t.take(a) + 100;
        assert_eq!(a_chain, 100);
        t.propagate(b, a_chain);
        t.propagate(c, a_chain);

        // Branch B takes 400 us -> chain 500 us -> propagates to D.
        let b_chain = t.take(b) + 400;
        assert_eq!(b_chain, 500);
        t.propagate(d, b_chain);

        // Shorter branch C takes 150 us -> chain 250 us -> propagates to D (must not overwrite 500).
        let c_chain = t.take(c) + 150;
        assert_eq!(c_chain, 250);
        t.propagate(d, c_chain);

        // Join D takes 200 us -> critical path must be 500 + 200 = 700 us.
        let d_chain = t.take(d) + 200;
        assert_eq!(d_chain, 700);
    }

    #[test]
    fn local_batch_flushes_every_256_and_thread_cpu_us_advances() {
        let local = Cell::new(0u32);
        let global = AtomicU64::new(0);
        for _ in 0..255 {
            assert!(!bump_local_batch(&local, &global));
            assert_eq!(global.load(Ordering::Relaxed), 0);
        }
        let _ = bump_local_batch(&local, &global);
        assert_eq!(global.load(Ordering::Relaxed), 256);
        assert_eq!(local.get(), 0);

        for _ in 0..256 {
            let _ = bump_local_batch(&local, &global);
        }
        assert_eq!(global.load(Ordering::Relaxed), 512);

        #[cfg(target_os = "linux")]
        {
            let start = thread_cpu_us();
            let mut acc = 0u64;
            for i in 0..200_000u64 {
                acc = acc.wrapping_add(std::hint::black_box(i).wrapping_mul(3));
            }
            std::hint::black_box(acc);
            let end = thread_cpu_us();
            assert!(end >= start, "thread_cpu_us must be monotonic");
            assert!(end > start, "busy loop should advance CLOCK_THREAD_CPUTIME_ID");
        }
    }
}
