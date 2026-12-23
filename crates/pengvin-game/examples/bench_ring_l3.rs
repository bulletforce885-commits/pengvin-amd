//! Standalone L3-pressure microbenchmark for `table_copies` ring sizing (`P328`).
//!
//! Simulates:
//! - `W` writer threads writing 40-byte descriptor copy records (8 B dst + 32 B words, matching
//!   `table_copies.rs` layout: `2 * R` dst slots + `R` 32-byte word slots = `48 * R` bytes/lane)
//!   at a configurable total rate;
//! - 1 drainer thread waking every `drain_us` (default 500 us; range 250..1000 us) to drain all
//!   lanes sequentially;
//! - 1 "game" pointer-chasing thread traversing a randomized single-cycle 12 MiB array of 64-byte
//!   nodes (defeating the hardware prefetcher), measuring ns/hop for ring sizes of 64 Ki, 16 Ki,
//!   and 8 Ki records (plus an idle baseline with no ring traffic).
//!
//! Run:
//!   cargo run --release -p pengvin-game --example bench_ring_l3 -- \
//!     --writers 4 --rate-kps 2000 --drain-us 500 --hops 4000000 --runs 3

use std::hint::black_box;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

const CHASE_BYTES: usize = 12 << 20; // 12 MiB (fits inside 16 MiB L3 alone, evicted under contention)
const NODE_BYTES: usize = 64;
const CHASE_NODES: usize = CHASE_BYTES / NODE_BYTES;

#[repr(C, align(64))]
struct Node {
    next: usize,
    _pad: [u64; 7],
}

const _: () = assert!(std::mem::size_of::<Node>() == NODE_BYTES);

struct Lane {
    cap: usize,
    mask: usize,
    dst_mask: usize,
    published: AtomicU64,
    drained: AtomicU64,
    dsts: Vec<u64>,
    words: Vec<[u32; 8]>,
}

// SAFETY: Writers only write slots >= drained and publish via Release; the single drainer reads
// slots in [drained, published) after Acquire. For the microbenchmark's L3 traffic simulation, we
// use raw pointers into the owned Vecs without reallocating them.
unsafe impl Sync for Lane {}

impl Lane {
    fn new(records: usize) -> Self {
        assert!(records.is_power_of_two());
        Self {
            cap: records,
            mask: records - 1,
            dst_mask: (records * 2) - 1,
            published: AtomicU64::new(0),
            drained: AtomicU64::new(0),
            dsts: vec![0u64; records * 2],
            words: vec![[0u32; 8]; records],
        }
    }

    fn bytes(&self) -> usize {
        self.dsts.len() * std::mem::size_of::<u64>()
            + self.words.len() * std::mem::size_of::<[u32; 8]>()
    }

    fn write_one(&self, seq: u64, seed: u32) {
        let d_idx = (seq as usize) & self.dst_mask;
        let w_idx = (seq as usize) & self.mask;
        // SAFETY: `self.dsts` and `self.words` are fixed-size allocations for the lifetime of `Lane`.
        unsafe {
            let dp = self.dsts.as_ptr().cast_mut().add(d_idx);
            dp.write(seq.wrapping_mul(32));
            let wp = self.words.as_ptr().cast_mut().add(w_idx);
            wp.write([
                seed,
                seed.wrapping_add(1),
                seed.wrapping_add(2),
                seed.wrapping_add(3),
                seed.wrapping_add(4),
                seed.wrapping_add(5),
                seed.wrapping_add(6),
                seed.wrapping_add(7),
            ]);
        }
    }

    fn drain(&self) -> (u64, u64) {
        let pub_seq = self.published.load(Ordering::Acquire);
        let mut next = self.drained.load(Ordering::Relaxed);
        let mut lapped = 0u64;
        if pub_seq.saturating_sub(next) > self.cap as u64 {
            lapped = pub_seq - next - self.cap as u64;
            next = pub_seq - self.cap as u64;
        }
        let mut sum = 0u64;
        let count = pub_seq.saturating_sub(next);
        let mut cur = next;
        while cur < pub_seq {
            let d_idx = (cur as usize) & self.dst_mask;
            let w_idx = (cur as usize) & self.mask;
            // SAFETY: within fixed bounds of `dsts` and `words`.
            unsafe {
                let d = self.dsts.as_ptr().add(d_idx).read();
                let w = self.words.as_ptr().add(w_idx).read();
                sum = sum.wrapping_add(d ^ u64::from(w[0]) ^ u64::from(w[7]));
            }
            cur += 1;
        }
        black_box(sum);
        self.drained.store(pub_seq, Ordering::Release);
        (count, lapped)
    }
}

fn build_chase_ring() -> Vec<Node> {
    // Deterministic single-cycle Sattolo permutation over CHASE_NODES so every node is visited
    // exactly once per cycle in pseudo-random order.
    let mut perm: Vec<usize> = (0..CHASE_NODES).collect();
    let mut rng = 0x9e37_79b9_7f4a_7c15u64;
    for i in (1..CHASE_NODES).rev() {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let j = (rng as usize) % i;
        perm.swap(i, j);
    }
    let mut nodes: Vec<Node> = (0..CHASE_NODES)
        .map(|_| Node {
            next: 0,
            _pad: [0; 7],
        })
        .collect();
    for i in 0..CHASE_NODES {
        nodes[perm[i]].next = perm[(i + 1) % CHASE_NODES];
    }
    nodes
}

struct Config {
    writers: usize,
    rate_kps: u64,
    drain_us: u64,
    hops: usize,
    runs: usize,
}

fn parse_args() -> Config {
    let mut cfg = Config {
        writers: 4,
        rate_kps: 2000, // 2M records/s total (~48k records/frame at 42 FPS)
        drain_us: 500,  // 0.5 ms drain interval (middle of 0.25..1 ms)
        hops: 4_000_000,
        runs: 3,
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--writers" if i + 1 < args.len() => {
                cfg.writers = args[i + 1].parse().unwrap_or(cfg.writers);
                i += 2;
            }
            "--rate-kps" if i + 1 < args.len() => {
                cfg.rate_kps = args[i + 1].parse().unwrap_or(cfg.rate_kps);
                i += 2;
            }
            "--drain-us" if i + 1 < args.len() => {
                cfg.drain_us = args[i + 1].parse().unwrap_or(cfg.drain_us);
                i += 2;
            }
            "--hops" if i + 1 < args.len() => {
                cfg.hops = args[i + 1].parse().unwrap_or(cfg.hops);
                i += 2;
            }
            "--runs" if i + 1 < args.len() => {
                cfg.runs = args[i + 1].parse().unwrap_or(cfg.runs);
                i += 2;
            }
            _ => i += 1,
        }
    }
    cfg
}

struct Sample {
    chase_ms: f64,
    ns_per_hop: f64,
    drained: u64,
    lapped: u64,
}

fn run_case(nodes: &[Node], records: Option<usize>, cfg: &Config) -> Sample {
    let Some(records) = records else {
        // Idle baseline: no writers, no drainer.
        let mut idx = 0usize;
        let t0 = Instant::now();
        for _ in 0..cfg.hops {
            idx = nodes[idx].next;
        }
        black_box(idx);
        let dt = t0.elapsed();
        return Sample {
            chase_ms: dt.as_secs_f64() * 1000.0,
            ns_per_hop: dt.as_secs_f64() * 1e9 / (cfg.hops as f64),
            drained: 0,
            lapped: 0,
        };
    };

    let lanes: Arc<Vec<Lane>> = Arc::new((0..cfg.writers).map(|_| Lane::new(records)).collect());
    let stop = Arc::new(AtomicBool::new(false));
    let start_barrier = Arc::new(Barrier::new(cfg.writers + 2));

    let per_writer_rps = (cfg.rate_kps * 1000 / (cfg.writers.max(1) as u64)).max(1);
    let mut handles = Vec::with_capacity(cfg.writers + 1);

    for w in 0..cfg.writers {
        let lanes = Arc::clone(&lanes);
        let stop = Arc::clone(&stop);
        let barrier = Arc::clone(&start_barrier);
        handles.push(thread::spawn(move || {
            let lane = &lanes[w];
            // Pre-touch the ring so page faults don't skew the run.
            for k in 0..lane.cap {
                lane.write_one(k as u64, k as u32);
            }
            barrier.wait();
            let t0 = Instant::now();
            let mut seq = 0u64;
            let batch = 64u64;
            while !stop.load(Ordering::Relaxed) {
                let target = (t0.elapsed().as_secs_f64() * per_writer_rps as f64) as u64;
                if seq < target {
                    let end = (seq + batch).min(target);
                    while seq < end {
                        lane.write_one(seq, seq as u32);
                        seq += 1;
                    }
                    lane.published.store(seq, Ordering::Release);
                } else {
                    std::hint::spin_loop();
                }
            }
            (0u64, 0u64)
        }));
    }

    {
        let lanes = Arc::clone(&lanes);
        let stop = Arc::clone(&stop);
        let barrier = Arc::clone(&start_barrier);
        let drain_dur = Duration::from_micros(cfg.drain_us);
        handles.push(thread::spawn(move || {
            barrier.wait();
            let mut total_drained = 0u64;
            let mut total_lapped = 0u64;
            while !stop.load(Ordering::Relaxed) {
                for lane in lanes.iter() {
                    let (d, l) = lane.drain();
                    total_drained += d;
                    total_lapped += l;
                }
                thread::sleep(drain_dur);
            }
            (total_drained, total_lapped)
        }));
    }

    start_barrier.wait();
    // Warm up the ring writers for 20 ms before timing the pointer chase.
    thread::sleep(Duration::from_millis(20));

    let mut idx = 0usize;
    let t0 = Instant::now();
    for _ in 0..cfg.hops {
        idx = nodes[idx].next;
    }
    black_box(idx);
    let dt = t0.elapsed();

    stop.store(true, Ordering::Relaxed);
    let mut drained = 0u64;
    let mut lapped = 0u64;
    for h in handles {
        let (d, l) = h.join().unwrap();
        drained += d;
        lapped += l;
    }

    Sample {
        chase_ms: dt.as_secs_f64() * 1000.0,
        ns_per_hop: dt.as_secs_f64() * 1e9 / (cfg.hops as f64),
        drained,
        lapped,
    }
}

fn main() {
    let cfg = parse_args();
    println!(
        "bench_ring_l3: chase={} MiB ({} nodes), writers={}, rate={} krec/s, drain={} us, hops={}, runs={}",
        CHASE_BYTES >> 20,
        CHASE_NODES,
        cfg.writers,
        cfg.rate_kps,
        cfg.drain_us,
        cfg.hops,
        cfg.runs
    );

    let nodes = build_chase_ring();
    let cases: [(&str, Option<usize>); 4] = [
        ("idle (0)", None),
        ("64 Ki (3.0 MiB/lane)", Some(65_536)),
        ("16 Ki (0.75 MiB/lane)", Some(16_384)),
        ("8 Ki  (0.38 MiB/lane)", Some(8_192)),
    ];

    let mut totals = [0.0f64; 4];
    let mut ms_totals = [0.0f64; 4];
    let mut lapped_totals = [0u64; 4];
    let mut drained_totals = [0u64; 4];

    for r in 0..cfg.runs {
        println!("\n--- Run {}/{} ---", r + 1, cfg.runs);
        for (ci, (label, rec)) in cases.iter().enumerate() {
            let s = run_case(&nodes, *rec, &cfg);
            totals[ci] += s.ns_per_hop;
            ms_totals[ci] += s.chase_ms;
            lapped_totals[ci] += s.lapped;
            drained_totals[ci] += s.drained;
            let total_mib = rec.map_or(0.0, |n| {
                (Lane::new(n).bytes() * cfg.writers) as f64 / (1024.0 * 1024.0)
            });
            println!(
                "  {:<22} | rings={:>5.2} MiB | {:>6.2} ms | {:>5.2} ns/hop | drained={:<9} lapped={}",
                label, total_mib, s.chase_ms, s.ns_per_hop, s.drained, s.lapped
            );
        }
    }

    let base_64k = totals[1] / cfg.runs as f64;
    println!("\n=== Summary (mean over {} runs) ===", cfg.runs);
    for (ci, (label, _)) in cases.iter().enumerate() {
        let avg_ns = totals[ci] / cfg.runs as f64;
        let avg_ms = ms_totals[ci] / cfg.runs as f64;
        let delta_pct = (avg_ns - base_64k) / base_64k * 100.0;
        println!(
            "  {:<22} | {:>6.2} ms | {:>5.2} ns/hop | vs 64Ki: {:>+6.2}% | drained={} lapped={}",
            label, avg_ms, avg_ns, delta_pct, drained_totals[ci], lapped_totals[ci]
        );
    }
}
