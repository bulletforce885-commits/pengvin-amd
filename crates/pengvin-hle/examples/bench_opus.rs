//! Standalone Opus decode benchmark: `kodecs-opus` (Rust) vs system `libopus.so.0` (C).
//!
//! Run on Linux:
//!   cargo run --release -p pengvin-hle --example bench_opus

use kodecs_opus::{Application, Decoder as RustDecoder, Encoder, Mapping};
use std::ffi::{c_int, c_void};
use std::hint::black_box;
use std::ptr;
use std::time::Instant;

const SAMPLE_RATE: u32 = 48_000;
const FRAME_SAMPLES: usize = 960; // 20 ms at 48 kHz
const STREAM_PACKETS: usize = 250; // 5 s unique encoded audio
const REPEATS: usize = 40; // 10,000 packets total = 200 s decoded per channel mode

type CreateFn = unsafe extern "C" fn(fs: c_int, channels: c_int, error: *mut c_int) -> *mut c_void;
type DecodeFloatFn = unsafe extern "C" fn(
    st: *mut c_void,
    data: *const u8,
    len: c_int,
    pcm: *mut f32,
    frame_size: c_int,
    decode_fec: c_int,
) -> c_int;
type DestroyFn = unsafe extern "C" fn(st: *mut c_void);

struct LibOpus {
    handle: *mut c_void,
    create: CreateFn,
    decode_float: DecodeFloatFn,
    destroy: DestroyFn,
}

impl LibOpus {
    fn load() -> Option<Self> {
        // SAFETY: static NUL-terminated library and symbol names for standard libopus.
        unsafe {
            let handle = libc::dlopen(c"libopus.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if handle.is_null() {
                return None;
            }
            let create = libc::dlsym(handle, c"opus_decoder_create".as_ptr());
            let decode_float = libc::dlsym(handle, c"opus_decode_float".as_ptr());
            let destroy = libc::dlsym(handle, c"opus_decoder_destroy".as_ptr());
            if create.is_null() || decode_float.is_null() || destroy.is_null() {
                libc::dlclose(handle);
                return None;
            }
            Some(Self {
                handle,
                create: std::mem::transmute::<*mut c_void, CreateFn>(create),
                decode_float: std::mem::transmute::<*mut c_void, DecodeFloatFn>(decode_float),
                destroy: std::mem::transmute::<*mut c_void, DestroyFn>(destroy),
            })
        }
    }
}

impl Drop for LibOpus {
    fn drop(&mut self) {
        // SAFETY: `self.handle` came from `dlopen` and all decoders are destroyed before `LibOpus`.
        unsafe { libc::dlclose(self.handle) };
    }
}

fn encode_stream(channels: u8) -> Vec<Vec<u8>> {
    let ch = usize::from(channels);
    let mut encoder = Encoder::new(SAMPLE_RATE, channels, Application::Audio)
        .expect("kodecs_opus Encoder::new failed");
    let mut state = 0x1234_5678_9abc_def0u64;
    let mut next_noise = || -> f32 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((state >> 40) as i32 as f32) / ((1u32 << 24) as f32) - 0.5
    };

    let mut packets = Vec::with_capacity(STREAM_PACKETS);
    let mut pcm = vec![0.0f32; FRAME_SAMPLES * ch];
    let mut buf = [0u8; 1500];
    for p in 0..STREAM_PACKETS {
        for f in 0..FRAME_SAMPLES {
            let t = ((p * FRAME_SAMPLES + f) as f32) / (SAMPLE_RATE as f32);
            let tone = 0.25 * (2.0 * std::f32::consts::PI * 220.0 * t).sin()
                + 0.15 * (2.0 * std::f32::consts::PI * 880.0 * t).sin()
                + 0.10 * next_noise();
            for c in 0..ch {
                pcm[f * ch + c] = if c == 0 { tone } else { tone * 0.8 };
            }
        }
        let n = encoder.encode_float(&pcm, &mut buf).expect("encode_float failed");
        packets.push(buf[..n].to_vec());
    }
    packets
}

fn bench_channel_mode(channels: u8, lib: Option<&LibOpus>) {
    let ch = usize::from(channels);
    let packets = encode_stream(channels);
    let total_packets = STREAM_PACKETS * REPEATS;
    let total_bytes: usize = packets.iter().map(Vec::len).sum();

    let layout = Mapping::family0(channels).expect("Mapping::family0");
    let mut rust_dec = RustDecoder::new(SAMPLE_RATE, &layout).expect("RustDecoder::new");
    let mut out_rust = vec![0.0f32; FRAME_SAMPLES * ch];

    // Warmup
    for pkt in &packets[..10] {
        let _ = rust_dec.decode_float(pkt, &mut out_rust).expect("rust warmup");
    }

    let t0 = Instant::now();
    for _ in 0..REPEATS {
        for pkt in &packets {
            let n = rust_dec.decode_float(pkt, &mut out_rust).expect("rust decode");
            black_box(n);
            black_box(out_rust[0]);
        }
    }
    let rust_s = t0.elapsed().as_secs_f64();

    let mut c_s = None;
    let mut max_diff = 0.0f32;
    if let Some(lib) = lib {
        let mut err: c_int = 0;
        let ptr = unsafe { (lib.create)(SAMPLE_RATE as c_int, c_int::from(channels), &mut err) };
        assert!(!ptr.is_null() && err == 0, "opus_decoder_create failed: {err}");
        let mut out_c = vec![0.0f32; FRAME_SAMPLES * ch];

        // Fresh pair for parity check on first 20 packets.
        let mut r_check = RustDecoder::new(SAMPLE_RATE, &layout).expect("rust check");
        let c_check = unsafe { (lib.create)(SAMPLE_RATE as c_int, c_int::from(channels), &mut err) };
        let mut out_rc = vec![0.0f32; FRAME_SAMPLES * ch];
        let mut out_cc = vec![0.0f32; FRAME_SAMPLES * ch];
        for pkt in &packets[..20] {
            let nr = r_check.decode_float(pkt, &mut out_rc).expect("rust parity");
            let nc = unsafe {
                (lib.decode_float)(
                    c_check,
                    if pkt.is_empty() { ptr::null() } else { pkt.as_ptr() },
                    pkt.len() as c_int,
                    out_cc.as_mut_ptr(),
                    FRAME_SAMPLES as c_int,
                    0,
                )
            };
            assert_eq!(nr as c_int, nc, "decoded sample count mismatch");
            for (a, b) in out_rc.iter().zip(&out_cc) {
                max_diff = max_diff.max((a - b).abs());
            }
        }
        unsafe { (lib.destroy)(c_check) };

        // Warmup
        for pkt in &packets[..10] {
            let rc = unsafe {
                (lib.decode_float)(ptr, pkt.as_ptr(), pkt.len() as c_int, out_c.as_mut_ptr(), FRAME_SAMPLES as c_int, 0)
            };
            assert!(rc > 0);
        }

        let t1 = Instant::now();
        for _ in 0..REPEATS {
            for pkt in &packets {
                let rc = unsafe {
                    (lib.decode_float)(ptr, pkt.as_ptr(), pkt.len() as c_int, out_c.as_mut_ptr(), FRAME_SAMPLES as c_int, 0)
                };
                black_box(rc);
                black_box(out_c[0]);
            }
        }
        c_s = Some(t1.elapsed().as_secs_f64());
        unsafe { (lib.destroy)(ptr) };
    }

    println!(
        "ch={channels} packets={total_packets} avg_pkt_bytes={:.1}",
        total_bytes as f64 / STREAM_PACKETS as f64
    );
    println!(
        "  kodecs-opus (Rust): {:8.2} ms  ({:6.2} us/pkt)",
        rust_s * 1000.0,
        rust_s * 1e6 / total_packets as f64
    );
    match c_s {
        Some(cs) => {
            println!(
                "  libopus.so.0 (C):   {:8.2} ms  ({:6.2} us/pkt)  speedup={:.2}x  max_diff={:.2e}",
                cs * 1000.0,
                cs * 1e6 / total_packets as f64,
                rust_s / cs,
                max_diff
            );
        }
        None => println!("  libopus.so.0 (C):   unavailable (dlopen failed)"),
    }
}

fn main() {
    let lib = LibOpus::load();
    bench_channel_mode(1, lib.as_ref());
    bench_channel_mode(2, lib.as_ref());
}
