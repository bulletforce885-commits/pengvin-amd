use std::sync::{LazyLock, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence};

use pengvin_linux::sys::process_barrier;
use pengvin_probe::{Mutex, MutexGuard};

struct Site {
    at: usize,
    store: usize,
    bytes: &'static [u8],
    base: u8,
    index: u8,
    source: u8,
}

const RAX: u8 = 0;
const RCX: u8 = 1;
const RSP: u8 = 4;
const RSI: u8 = 6;
const RDI: u8 = 7;
const R8: u8 = 8;
const R9: u8 = 9;
const R10: u8 = 10;

const SITES: [Site; 6] = [
    Site {
        at: 0x4d9f055,
        store: 4,
        bytes: &[
            0xc5, 0xfc, 0x10, 0x00, 0xc5, 0xfc, 0x11, 0x04, 0x31, 0x0f, 0xb6, 0x47, 0x0b, 0x39,
            0xc5,
        ],
        base: RCX,
        index: RSI,
        source: RAX,
    },
    Site {
        at: 0x4d9f113,
        store: 4,
        bytes: &[
            0xc5, 0xfc, 0x10, 0x00, 0xc5, 0xfc, 0x11, 0x04, 0x31, 0x0f, 0xb6, 0x47, 0x0f, 0x41,
            0x39, 0xc5,
        ],
        base: RCX,
        index: RSI,
        source: RAX,
    },
    Site {
        at: 0x4d9f1a3,
        store: 5,
        bytes: &[
            0xc4, 0xc1, 0x7c, 0x10, 0x02, 0xc4, 0xc1, 0x7c, 0x11, 0x04, 0x31, 0x44, 0x0f, 0xb6,
            0x4f, 0x0d, 0x44, 0x39, 0xc8,
        ],
        base: R9,
        index: RSI,
        source: R10,
    },
    Site {
        at: 0x4eec964,
        store: 4,
        bytes: &[
            0xc5, 0xfc, 0x10, 0x00, 0xc4, 0x81, 0x7c, 0x11, 0x04, 0x01, 0x0f, 0xb6, 0x42, 0x0b,
            0x39, 0xc5,
        ],
        base: R9,
        index: R8,
        source: RAX,
    },
    Site {
        at: 0x4eeca0e,
        store: 4,
        bytes: &[
            0xc5, 0xfc, 0x10, 0x06, 0xc4, 0xa1, 0x7c, 0x11, 0x04, 0x07, 0x0f, 0xb6, 0x72, 0x0d,
            0x39, 0xf0,
        ],
        base: RDI,
        index: R8,
        source: RSI,
    },
    Site {
        at: 0x4eeca89,
        store: 4,
        bytes: &[
            0xc5, 0xfc, 0x10, 0x00, 0xc4, 0x81, 0x7c, 0x11, 0x04, 0x02, 0x0f, 0xb6, 0x42, 0x0f,
            0x41, 0x39, 0xc6,
        ],
        base: R10,
        index: R8,
        source: RAX,
    },
];

const LANE_RECORDS: usize = 1 << 16;
const MIN_RING_WORDS: usize = 1 << 13;
const MAX_RING_WORDS: usize = LANE_RECORDS;
const LANE_MASK: usize = LANE_RECORDS - 1;
const DESTINATIONS: usize = LANE_RECORDS * 2;
const DEST_MASK: usize = DESTINATIONS - 1;
const LANE_PUBLISHED: usize = 0;
const LANE_CLAIMED: usize = 8;
const LANE_OWNER: usize = 16;
const LANE_SHARED: usize = 24;
const LANE_LOCK: usize = 32;
const LANE_INDEX: usize = 40;
const LANE_SOURCE: usize = 48;
const LANE_DESTINATION: usize = 56;
const LANE_LINE: usize = 64;
const LANE_DSTS: usize = LANE_LINE;
const LANE_WORDS: usize = LANE_DSTS + 8 * DESTINATIONS;

const fn lane_bytes_for(words: usize) -> usize {
    (LANE_WORDS + 32 * words).next_multiple_of(4096)
}

const LANE_BYTES: usize = lane_bytes_for(LANE_RECORDS);
const MAX_LANES: usize = 1024;
const SHARED_LANE: usize = 0;
const BATCHED: u64 = 1;
const BATCH_SPINS: u32 = 1 << 14;
pub(crate) const TEB_LANE: usize = 0x1ff8;
const DRAIN_CHUNK: u64 = 1024;
const INITIAL_CAP: usize = 16_384;

const _: () = assert!(LANE_WORDS.is_multiple_of(32) && 4096usize.is_multiple_of(LANE_LINE));
const _: () = assert!(4096 - LANE_LINE + LANE_WORDS + 32 * LANE_RECORDS <= LANE_BYTES);
const _: () = assert!(4096 - LANE_LINE + LANE_WORDS + 32 * MIN_RING_WORDS <= lane_bytes_for(MIN_RING_WORDS));
const _: () = assert!(TEB_LANE + 8 <= 0x2000 && LANE_DESTINATION + 8 <= LANE_DSTS);

/// `PENGVIN_RING_WORDS=<n>` (power of 2 in `8192..=65536`; default `65536`): shrinks only the
/// 32-byte word ring per lane while keeping `DESTINATIONS` at 128 Ki so `recover` still works.
fn parse_ring_words(raw: Option<&str>) -> usize {
    raw.and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| (MIN_RING_WORDS..=MAX_RING_WORDS).contains(&n) && n.is_power_of_two())
        .unwrap_or(LANE_RECORDS)
}

static RING_WORDS: LazyLock<usize> = LazyLock::new(|| {
    let raw = std::env::var("PENGVIN_RING_WORDS").ok();
    parse_ring_words(raw.as_deref())
});

#[inline(always)]
fn ring_words() -> usize {
    *RING_WORDS
}

fn store_len(site: &Site) -> usize {
    if site.bytes[site.store] == 0xc5 { 5 } else { 6 }
}

fn lea_rcx(base: u8, index: u8) -> Option<[u8; 4]> {
    if base & 7 == 5 || base == RSP || index == RSP {
        return None;
    }
    let rex = 0x48 | (index >> 3) << 1 | base >> 3;
    Some([rex, 0x8d, 0x0c, (index & 7) << 3 | (base & 7)])
}

#[derive(Clone, Copy)]
enum Label {
    Publish,
    Fence,
    Check,
    Claim,
    Done,
    Unlock,
    Shared,
    Spin,
    Pause,
    GateSpin,
}

const SLOT_LAST: u8 = 31;
const PAGE_MASK: u64 = pengvin_linux::mem::PAGE as u64 - 1;

#[repr(align(64))]
struct CopyGate {
    fenced: AtomicBool,
    slot: AtomicU64,
}

static COPY_GATE: CopyGate = CopyGate { fenced: AtomicBool::new(false), slot: AtomicU64::new(0) };
static ASYMMETRIC: LazyLock<bool> = LazyLock::new(process_barrier);
static REWRITE_BATCHES: Mutex<usize> = Mutex::new(0);

const JZ: &[u8] = &[0x0f, 0x84];
const JNE: &[u8] = &[0x0f, 0x85];
const JMP: &[u8] = &[0xe9];

#[derive(Default)]
struct Code {
    bytes: Vec<u8>,
    labels: [Option<usize>; 10],
    jumps: Vec<(usize, Label)>,
}

impl Code {
    fn put(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    fn put_u32(&mut self, value: usize) -> Option<()> {
        self.put(&u32::try_from(value).ok()?.to_le_bytes());
        Some(())
    }

    fn mark(&mut self, label: Label) {
        self.labels[label as usize] = Some(self.bytes.len());
    }

    fn jump(&mut self, op: &[u8], to: Label) {
        self.put(op);
        self.jumps.push((self.bytes.len(), to));
        self.put(&[0; 4]);
    }

    fn back_to(&mut self, stub: usize, to: usize) -> Option<()> {
        let rel = i32::try_from(to as i64 - (stub + self.bytes.len() + 5) as i64).ok()?;
        self.put(JMP);
        self.put(&rel.to_le_bytes());
        Some(())
    }

    fn finish(mut self) -> Option<Vec<u8>> {
        for (at, to) in std::mem::take(&mut self.jumps) {
            let target = self.labels[to as usize]?;
            let rel = i32::try_from(target as i64 - (at + 4) as i64).ok()?;
            self.bytes[at..at + 4].copy_from_slice(&rel.to_le_bytes());
        }
        Some(self.bytes)
    }
}

fn stub_code(site: &Site, at: usize, stub: usize, shared: usize) -> Option<Vec<u8>> {
    stub_code_with(site, at, stub, shared, ring_words())
}

fn stub_code_with(site: &Site, at: usize, stub: usize, shared: usize, words: usize) -> Option<Vec<u8>> {
    debug_assert!(words.is_power_of_two() && (MIN_RING_WORDS..=MAX_RING_WORDS).contains(&words));
    let words_mask = words - 1;
    if [site.base, site.index].contains(&RSP) || !matches!(site.source, RAX | R10 | RSI) {
        return None;
    }
    let len = site.store + store_len(site);
    let disp8 = |field: usize| u8::try_from(field).ok();
    let mut c = Code::default();
    c.put(&[0x50, 0x51, 0x52]);
    c.put(&lea_rcx(site.base, site.index)?);
    c.put(&[0x65, 0x48, 0x8b, 0x14, 0x25]);
    c.put_u32(TEB_LANE)?;
    c.put(&[0x48, 0x85, 0xd2]);
    c.jump(JZ, Label::Shared);
    c.put(&[0x64, 0x48, 0x8b, 0x04, 0x25, 0, 0, 0, 0]);
    c.put(&[0x48, 0x3b, 0x42, disp8(LANE_OWNER)?]);
    c.jump(JNE, Label::Shared);
    c.mark(Label::Publish);
    if site.source == RAX {
        c.put(&[0x48, 0x8b, 0x44, 0x24, 0x10]);
    }
    c.put(&[0x48 | ((site.source >> 3) << 2), 0x89, 0x42 | ((site.source & 7) << 3), disp8(LANE_SOURCE)?]);
    if *ASYMMETRIC {
        c.put(&[0x48, 0x89, 0x4a, disp8(LANE_DESTINATION)?]);
        c.put(&[0xa0]);
        c.put(&(&raw const COPY_GATE.fenced as u64).to_le_bytes());
        c.put(&[0x84, 0xc0]);
        c.jump(JNE, Label::Fence);
    } else {
        c.jump(JMP, Label::Fence);
    }
    c.mark(Label::Claim);
    c.put(&[0x48, 0xff, 0x42, disp8(LANE_CLAIMED)?]);
    c.put(&[0x52]);
    c.put(&[0x48, 0x8b, 0x44, 0x24, 0x18]);
    c.put(&[0x48, 0x8b, 0x4c, 0x24, 0x10]);
    c.put(&[0x48, 0x8b, 0x54, 0x24, 0x08]);
    c.put(&site.bytes[..len]);
    c.put(&[0x48, 0x8b, 0x14, 0x24]);
    c.put(&[0x48, 0x8b, 0x4a, disp8(LANE_DESTINATION)?]);
    c.put(&[0x48, 0x8b, 0x42, disp8(LANE_PUBLISHED)?]);
    c.put(&[0x25]);
    c.put_u32(DEST_MASK)?;
    c.put(&[0x48, 0x89, 0x8c, 0xc2]);
    c.put_u32(LANE_DSTS)?;
    c.put(&[0x25]);
    c.put_u32(words_mask)?;
    c.put(&[0xc1, 0xe0, 0x05]);
    c.put(&[0xc5, 0xfc, 0x11, 0x84, 0x02]);
    c.put_u32(LANE_WORDS)?;
    c.put(&[0x48, 0xff, 0x42, disp8(LANE_PUBLISHED)?]);
    c.put(&[0x48, 0xc7, 0x42, disp8(LANE_DESTINATION)?, 0, 0, 0, 0]);
    c.put(&[0x80, 0x7a, disp8(LANE_SHARED)?, 0]);
    c.jump(JNE, Label::Unlock);
    c.mark(Label::Done);
    c.put(&[0x5a, 0x5a, 0x59, 0x58]);
    c.back_to(stub, at + len)?;
    c.mark(Label::Unlock);
    c.put(&[0xc7, 0x42, disp8(LANE_LOCK)?, 0, 0, 0, 0]);
    c.jump(JMP, Label::Done);
    c.mark(Label::Shared);
    c.put(&[0x48, 0xba]);
    c.put(&(shared as u64).to_le_bytes());
    c.mark(Label::Spin);
    c.put(&[0x83, 0x7a, disp8(LANE_LOCK)?, 0]);
    c.jump(JNE, Label::Pause);
    c.put(&[0xb8, 1, 0, 0, 0]);
    c.put(&[0x87, 0x42, disp8(LANE_LOCK)?]);
    c.put(&[0x85, 0xc0]);
    c.jump(JZ, Label::Publish);
    c.mark(Label::Pause);
    c.put(&[0xf3, 0x90]);
    c.jump(JMP, Label::Spin);
    c.mark(Label::Fence);
    c.put(&[0x48, 0x87, 0x4a, disp8(LANE_DESTINATION)?]);
    c.mark(Label::Check);
    c.put(&[0x48, 0xa1]);
    c.put(&(&raw const COPY_GATE.slot as u64).to_le_bytes());
    c.put(&[0x48, 0x85, 0xc0]);
    c.jump(JZ, Label::Claim);
    c.put(&[0x48, 0x83, 0xe8, SLOT_LAST]);
    for slot in [LANE_SOURCE, LANE_DESTINATION] {
        c.put(&[0x48, 0x8b, 0x4a, disp8(slot)?]);
        c.put(&[0x48, 0x29, 0xc1, 0x81, 0xe1]);
        c.put_u32(PAGE_MASK as usize)?;
        c.put(&[0x83, 0xf9, 2 * SLOT_LAST]);
        c.jump(&[0x0f, 0x86], Label::GateSpin);
    }
    c.jump(JMP, Label::Claim);
    c.mark(Label::GateSpin);
    c.put(&[0xf3, 0x90]);
    c.jump(JMP, Label::Check);
    c.finish()
}

fn rewrite_order() -> MutexGuard<'static, usize> {
    REWRITE_BATCHES.lock().unwrap_or_else(|e| e.into_inner())
}

fn end_rewrites(batches: usize) {
    if batches == 0 && COPY_GATE.fenced.load(Ordering::Relaxed) {
        COPY_GATE.fenced.store(false, Ordering::Release);
    }
}

pub fn with_rewrite_batch(rewrite: &mut dyn FnMut()) {
    struct Batch;

    impl Drop for Batch {
        fn drop(&mut self) {
            let mut batches = rewrite_order();
            *batches -= 1;
            end_rewrites(*batches);
        }
    }

    *rewrite_order() += 1;
    let _batch = Batch;
    rewrite();
}

struct SlotGuard {
    batches: MutexGuard<'static, usize>,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        COPY_GATE.slot.store(0, Ordering::Release);
        end_rewrites(*self.batches);
    }
}

fn overlaps_page_offset(slot: u64, address: u64) -> bool {
    let first = slot.wrapping_sub(u64::from(SLOT_LAST));
    address.wrapping_sub(first) & PAGE_MASK <= u64::from(2 * SLOT_LAST)
}

fn close_in(lanes: &Lanes, at: u64) -> Option<SlotGuard> {
    if at == 0 || at & PAGE_MASK > PAGE_MASK - u64::from(SLOT_LAST) {
        return None;
    }
    let gate = SlotGuard { batches: rewrite_order() };
    if *ASYMMETRIC && !COPY_GATE.fenced.load(Ordering::Relaxed) {
        COPY_GATE.fenced.store(true, Ordering::Release);
        if !process_barrier() {
            COPY_GATE.fenced.store(false, Ordering::Release);
            return None;
        }
    }
    COPY_GATE.slot.store(at, Ordering::SeqCst);
    for l in 0..lanes.made() {
        let lane = lanes.lane(l);
        let mut dst = field(lane, LANE_DESTINATION).load(Ordering::Acquire);
        let mut spins = 0;
        while dst == BATCHED {
            spins += 1;
            if spins > BATCH_SPINS {
                return None;
            }
            std::hint::spin_loop();
            dst = field(lane, LANE_DESTINATION).load(Ordering::Acquire);
        }
        if dst != 0 && (overlaps_page_offset(at, dst) || overlaps_page_offset(at, field(lane, LANE_SOURCE).load(Ordering::Relaxed))) {
            return None;
        }
    }
    Some(gate)
}

pub fn try_rewrite(at: u64, write: &mut dyn FnMut() -> Option<bool>) -> Option<bool> {
    let _gate = close_in(&LANES, at)?;
    write()
}

pub struct OwnLane(usize);

#[allow(clippy::missing_safety_doc)]
impl OwnLane {
    #[inline]
    pub unsafe fn get() -> Option<Self> {
        let lane: usize;
        unsafe {
            std::arch::asm!("mov {}, gs:[{}]", out(reg) lane, const TEB_LANE, options(nostack, readonly, preserves_flags));
        }
        (lane != 0 && field(lane, LANE_OWNER).load(Ordering::Relaxed) == this_thread()).then_some(Self(lane))
    }

    #[cfg(test)]
    fn from_raw(lane: usize) -> Self {
        Self(lane)
    }

    #[inline]
    fn enter(&self, sources: &[usize], slots: &[usize]) {
        let batch = field(self.0, LANE_DESTINATION);
        if *ASYMMETRIC {
            batch.store(BATCHED, Ordering::Relaxed);
            std::sync::atomic::compiler_fence(Ordering::SeqCst);
            if !COPY_GATE.fenced.load(Ordering::Relaxed) {
                return;
            }
        }
        self.enter_fenced(sources.as_ptr(), slots.as_ptr(), sources.len().min(slots.len()));
    }

    #[cold]
    #[inline(never)]
    extern "win64" fn enter_fenced(&self, sources: *const usize, slots: *const usize, count: usize) {
        let [sources, slots] = [sources, slots].map(|at| unsafe { std::slice::from_raw_parts(at, count) });
        let batch = field(self.0, LANE_DESTINATION);
        loop {
            batch.swap(BATCHED, Ordering::SeqCst);
            let closed = COPY_GATE.slot.load(Ordering::SeqCst);
            if closed == 0 || !sources.iter().chain(slots).any(|&at| overlaps_page_offset(closed, at as u64)) {
                return;
            }
            batch.store(0, Ordering::Release);
            while COPY_GATE.slot.load(Ordering::Relaxed) == closed {
                std::hint::spin_loop();
            }
        }
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    pub unsafe fn copy(&self, sources: &[usize], slots: &[usize]) {
        use std::arch::x86_64::{__m256i, _mm256_loadu_si256, _mm256_storeu_si256};

        let count = sources.len().min(slots.len());
        let word_mask = ring_words() - 1;
        self.enter(sources, slots);
        let claimed = field(self.0, LANE_CLAIMED);
        claimed.store(claimed.load(Ordering::Relaxed) + count as u64, Ordering::Relaxed);
        std::sync::atomic::compiler_fence(Ordering::SeqCst);
        let published = field(self.0, LANE_PUBLISHED);
        let first = published.load(Ordering::Relaxed);
        for (i, (&source, &slot)) in sources.iter().zip(slots).enumerate() {
            let index = first as usize + i;
            field(self.0, LANE_DSTS + 8 * (index & DEST_MASK)).store(slot as u64, Ordering::Relaxed);
            unsafe {
                let words = _mm256_loadu_si256(source as *const __m256i);
                _mm256_storeu_si256(slot as *mut __m256i, words);
                _mm256_storeu_si256((self.0 + LANE_WORDS + 32 * (index & word_mask)) as *mut __m256i, words);
            }
        }
        published.store(first + count as u64, Ordering::Release);
        field(self.0, LANE_DESTINATION).store(0, Ordering::Release);
    }
}

pub type CompactCopy = (u64, [u32; 8]);

pub type CompactSink = fn(&[CompactCopy], &[u64], u64, u64, u64, &[u64]);

/// `PENGVIN_TABLE_LANES=1` (off by default): splits non-image descriptor copies (`words[3] >> 31 == 0`)
/// into a separate `plain` slice during drain so `slot_map` updates their bitmasks without passing them
/// through the T# resolve cache.
static TABLE_LANES: LazyLock<bool> = LazyLock::new(|| {
    let on = std::env::var_os("PENGVIN_TABLE_LANES").is_some_and(|v| v == "1");
    if on {
        tracing::info!("table copies: plain descriptors split from image copies (PENGVIN_TABLE_LANES=1)");
    }
    on
});

static PLAIN_BY_SIGN: OnceLock<fn() -> bool> = OnceLock::new();

pub fn set_plain_by_sign(sure: fn() -> bool) {
    let _ = PLAIN_BY_SIGN.set(sure);
}

fn plain_by_sign() -> bool {
    *TABLE_LANES && PLAIN_BY_SIGN.get().is_some_and(|sure| sure())
}

pub(crate) struct Lanes {
    at: [AtomicUsize; MAX_LANES],
    made: AtomicUsize,
    free: pengvin_probe::Mutex<Vec<usize>>,
    /// Explicit word-ring capacity for tests; `0` uses the process-wide `ring_words()`.
    words: usize,
}

static LANES: Lanes = Lanes::new();

#[inline]
fn field(lane: usize, at: usize) -> &'static AtomicU64 {
    unsafe { &*((lane + at) as *const AtomicU64) }
}

fn lane_offset(index: usize) -> usize {
    index * LANE_LINE % 4096
}

fn map_lane(index: usize, bytes: usize) -> Option<usize> {
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
    let at = unsafe {
        libc::mmap(std::ptr::null_mut(), bytes, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0)
    };
    (at != libc::MAP_FAILED).then(|| at as usize + lane_offset(index))
}

fn this_thread() -> u64 {
    let at: u64;
    unsafe { std::arch::asm!("mov {}, fs:[0]", out(reg) at, options(nostack, readonly, preserves_flags)) };
    at
}

impl Lanes {
    const fn new() -> Self {
        Self {
            at: [const { AtomicUsize::new(0) }; MAX_LANES],
            made: AtomicUsize::new(0),
            free: pengvin_probe::Mutex::new(Vec::new()),
            words: 0,
        }
    }

    #[cfg(test)]
    const fn with_words(words: usize) -> Self {
        Self {
            at: [const { AtomicUsize::new(0) }; MAX_LANES],
            made: AtomicUsize::new(0),
            free: pengvin_probe::Mutex::new(Vec::new()),
            words,
        }
    }

    #[inline(always)]
    fn words(&self) -> usize {
        if self.words == 0 { ring_words() } else { self.words }
    }

    #[inline]
    fn made(&self) -> usize {
        self.made.load(Ordering::Acquire)
    }

    #[inline]
    fn lane(&self, index: usize) -> usize {
        self.at[index].load(Ordering::Acquire)
    }

    fn make(&self, index: usize) -> Option<usize> {
        let lane = map_lane(index, lane_bytes_for(self.words()))?;
        field(lane, LANE_INDEX).store(index as u64, Ordering::Relaxed);
        if index == SHARED_LANE {
            field(lane, LANE_SHARED).store(1, Ordering::Relaxed);
        }
        self.at[index].store(lane, Ordering::Release);
        self.made.store(index + 1, Ordering::Release);
        Some(lane)
    }

    fn shared_in(&self, _free: &mut Vec<usize>) -> Option<usize> {
        if self.made() == 0 {
            return self.make(SHARED_LANE);
        }
        Some(self.lane(SHARED_LANE))
    }

    fn shared(&self) -> Option<usize> {
        self.shared_in(&mut self.free.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn take(&self, teb: usize, owner: u64) {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        if self.shared_in(&mut free).is_none() {
            return;
        }
        let lane = match free.pop() {
            Some(index) => self.lane(index),
            None => {
                let made = self.made();
                let Some(lane) = (made < MAX_LANES).then(|| self.make(made)).flatten() else {
                    static TOLD: std::sync::Once = std::sync::Once::new();
                    TOLD.call_once(|| {
                        tracing::warn!(lanes = made, "table copies: no lane left for a thread; its copies take the shared one")
                    });
                    return;
                };
                lane
            }
        };
        field(lane, LANE_OWNER).store(owner, Ordering::Release);
        unsafe { ((teb + TEB_LANE) as *mut usize).write(lane) };
    }

    fn give(&self, teb: usize) {
        let lane = unsafe { ((teb + TEB_LANE) as *mut usize).replace(0) };
        if lane == 0 {
            return;
        }
        field(lane, LANE_OWNER).store(0, Ordering::Release);
        let index = field(lane, LANE_INDEX).load(Ordering::Relaxed) as usize;
        self.free.lock().unwrap_or_else(|e| e.into_inner()).push(index);
    }

    fn issued(&self) -> u64 {
        (0..self.made())
            .map(|l| field(self.lane(l), LANE_CLAIMED).load(Ordering::SeqCst))
            .sum()
    }
}

impl Drop for Lanes {
    fn drop(&mut self) {
        let bytes = lane_bytes_for(self.words());
        for l in 0..self.made() {
            let base = self.lane(l) - lane_offset(l);
            unsafe { libc::munmap(base as *mut libc::c_void, bytes) };
        }
    }
}

pub fn lane_taken(teb: usize) {
    LANES.take(teb, this_thread());
}

pub fn lane_given(teb: usize) {
    LANES.give(teb);
}

pub fn issued() -> u64 {
    LANES.issued()
}

/// # Safety
/// `base..base+size` is the title's image, which stays mapped, and no title code runs while its
/// stores are rewritten.
pub unsafe fn watch(
    base: usize,
    size: usize,
    sink: CompactSink,
    begin_epoch: fn() -> u64,
) -> Result<bool, &'static str> {
    use crate::frame_rate::Patched;

    // Fix `PENGVIN_RING_WORDS` once before any lane is mapped or stub emitted.
    let words = ring_words();
    let Some(shared) = LANES.shared() else {
        return Err("Not enough memory to track texture changes.");
    };
    let mut hooked = 0;
    for site in &SITES {
        let compared = crate::resolution::Site {
            at: site.at,
            what: "a table writer",
            bytes: site.bytes,
        };
        let found = unsafe { crate::resolution::matches(base, size, &compared) };
        let at = base + site.at;
        let done = if found != Patched::Done {
            found
        } else {
            match unsafe {
                pengvin_loader::near::emit_near_stub("a table write noted", at, |stub| {
                    stub_code_with(site, at, stub, shared, words)
                })
            } {
                None => Patched::Failed("no stub within reach"),
                Some(jump) => {
                    let mut code = jump.to_vec();
                    let len = site.store + store_len(site);
                    code.resize(len, 0x90);
                    let store = crate::resolution::Site {
                        at: site.at,
                        what: "a table copy",
                        bytes: &site.bytes[..len],
                    };
                    unsafe { crate::resolution::write(base, size, &store, &code) }
                }
            }
        };
        if done == Patched::Done {
            hooked += 1;
        } else {
            tracing::warn!(
                site = format_args!("{:#x}", site.at + site.store),
                ?done,
                "table copies: a table writer is left alone"
            );
        }
    }
    tracing::info!(
        hooked,
        of = SITES.len(),
        ring_words = words,
        "table copies: the title's table writers hand what they copy to the slot map"
    );
    if hooked != SITES.len() {
        return Err("Could not track texture changes in this build of the title.");
    }
    *DRAIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(CompactDrain::new(&LANES, sink, begin_epoch)));
    let worker =
        pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Io, "table copies", 0, || {
            pin_worker();
            let mut pace = DrainPace::Idle;
            loop {
                match pace {
                    DrainPace::Immediate => std::thread::yield_now(),
                    DrainPace::Short => {
                        std::thread::park_timeout(std::time::Duration::from_micros(250));
                    }
                    DrainPace::Idle => {
                        std::thread::park_timeout(std::time::Duration::from_millis(1));
                    }
                }
                pace = drain_background_paced();
            }
        });
    if let Err(why) = worker {
        tracing::warn!(%why, "no table copy reader");
        return Ok(false);
    }
    Ok(true)
}

static WORKER_PIN: AtomicUsize = AtomicUsize::new(0);
static FRAMES_BEGUN: AtomicUsize = AtomicUsize::new(0);
static QUEUE_STATS: LazyLock<bool> =
    LazyLock::new(|| std::env::var_os("PENGVIN_QUEUE_STATS").is_some_and(|v| v == "1"));

pub fn set_worker_pin(pin: fn()) {
    WORKER_PIN.store(pin as usize, Ordering::Relaxed);
}

pub fn set_frames_begun(f: fn() -> u64) {
    FRAMES_BEGUN.store(f as usize, Ordering::Relaxed);
}

fn frames_begun() -> u64 {
    let f = FRAMES_BEGUN.load(Ordering::Relaxed);
    if f != 0 {
        // SAFETY: only `set_frames_begun` stores here, and only a `fn() -> u64`.
        let f = unsafe { std::mem::transmute::<usize, fn() -> u64>(f) };
        f()
    } else {
        0
    }
}

struct SlackWindow {
    since: std::time::Instant,
    frames_start: u64,
    records_total: u64,
    max_lag: u64,
    max_lag_lane: usize,
    lane_max_lag: Box<[u64; MAX_LANES]>,
    over_8k: u64,
    over_16k: u64,
    drains: u64,
}

impl SlackWindow {
    fn new(now: std::time::Instant, frames_start: u64) -> Self {
        Self {
            since: now,
            frames_start,
            records_total: 0,
            max_lag: 0,
            max_lag_lane: 0,
            lane_max_lag: Box::new([0; MAX_LANES]),
            over_8k: 0,
            over_16k: 0,
            drains: 0,
        }
    }

    fn note_lane(&mut self, lane: usize, lag: u64) {
        self.records_total += lag;
        if lag > self.lane_max_lag[lane] {
            self.lane_max_lag[lane] = lag;
        }
        if lag > self.max_lag {
            self.max_lag = lag;
            self.max_lag_lane = lane;
        }
        if lag > 8_192 {
            self.over_8k += 1;
        }
        if lag > 16_384 {
            self.over_16k += 1;
        }
    }

    fn maybe_log(&mut self, now: std::time::Instant, now_frames: u64, made: usize, ring_words: usize) {
        self.drains += 1;
        if now.duration_since(self.since) < std::time::Duration::from_secs(5) {
            return;
        }
        let frames = now_frames.saturating_sub(self.frames_start).max(1);
        let mut lanes: Vec<(usize, u64)> = self.lane_max_lag[..made]
            .iter()
            .enumerate()
            .filter_map(|(l, &m)| (m > 0).then_some((l, m)))
            .collect();
        lanes.sort_unstable_by(|a, b| b.1.cmp(&a.1));
        lanes.truncate(5);
        let top_lanes = lanes
            .iter()
            .map(|(l, m)| format!("L{l}={m}"))
            .collect::<Vec<_>>()
            .join(" ");
        tracing::info!(
            frames,
            ring_words,
            records = self.records_total,
            records_per_frame = format_args!("{:.1}", self.records_total as f64 / frames as f64),
            max_lag = self.max_lag,
            max_lag_lane = self.max_lag_lane,
            over_8k = self.over_8k,
            over_16k = self.over_16k,
            top_lanes = %top_lanes,
            drains = self.drains,
            "table copies: queue_stats"
        );
        self.since = now;
        self.frames_start = now_frames;
        self.records_total = 0;
        self.max_lag = 0;
        self.max_lag_lane = 0;
        self.lane_max_lag[..made].fill(0);
        self.over_8k = 0;
        self.over_16k = 0;
        self.drains = 0;
    }
}

fn pin_worker() {
    let pin = WORKER_PIN.load(Ordering::Relaxed);
    if pin != 0 {
        // SAFETY: only `set_worker_pin` stores here, and only a `fn()`.
        let pin = unsafe { std::mem::transmute::<usize, fn()>(pin) };
        pin();
    }
}

/// How often one drain reads the lanes again at most.
const LATE_TRIES: u32 = 3;

/// `PENGVIN_DRAIN_LATE=<records>` (off by default): a drain that finds more than this many records
/// claimed since it read what was published reads both again, rather than leave them to the next
/// drain as stragglers, each read back from the title's slow table memory.
fn most_late() -> u64 {
    std::env::var("PENGVIN_DRAIN_LATE").ok().and_then(|v| v.parse().ok()).filter(|n| *n != 0).unwrap_or(u64::MAX)
}

struct CompactDrain<'a> {
    lanes: &'a Lanes,
    advanced: Box<[(usize, u64); MAX_LANES]>,
    /// Each lane's `claimed` as the previous drain read it once it had read every lane's
    /// `published`: a record below it was claimed before then, and is a straggler when it comes
    /// only now.
    prev_claimed: Box<[u64; MAX_LANES]>,
    claimed: Box<[u64; MAX_LANES]>,
    taken: Box<[u64; MAX_LANES]>,
    /// Each lane's `published` as this drain read it.
    seen: Box<[u64; MAX_LANES]>,
    /// More records than this claimed between the two readings are read for again ([`most_late`]).
    most_late: u64,
    sink: CompactSink,
    begin_epoch: fn() -> u64,
    records: Vec<CompactCopy>,
    plain: Vec<u64>,
    stragglers: Vec<u64>,
    prev_epoch: u64,
    split_plain: Option<bool>,
    slack: Option<SlackWindow>,
}

struct Drained {
    lost: u64,
    unmapped: u64,
    next: u64,
    pending: bool,
    epoch: u64,
}

static DRAIN: pengvin_probe::Mutex<Option<Box<CompactDrain<'static>>>> = pengvin_probe::Mutex::new(None);
static POOL_SCAN_LOCK: pengvin_probe::Mutex<()> = pengvin_probe::Mutex::new(());
static POOL_SCAN: [AtomicU64; MAX_LANES] = [const { AtomicU64::new(0) }; MAX_LANES];

pub fn scan_pool_writes(
    pool_start: u64,
    pool_bytes: u64,
    mark_slot: fn(u64),
    mark_all: fn(),
) {
    if pool_start == 0 || pool_bytes == 0 {
        return;
    }
    let made = LANES.made();
    let any_new = (0..made).any(|l| {
        field(LANES.lane(l), LANE_PUBLISHED).load(Ordering::Acquire) != POOL_SCAN[l].load(Ordering::Acquire)
    });
    if !any_new {
        return;
    }
    let _guard = POOL_SCAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    scan_lanes_for_pool(&LANES, &POOL_SCAN, pool_start, pool_bytes, mark_slot, mark_all);
}

#[inline]
fn record_dst(lane: usize, index: u64) -> u64 {
    field(lane, LANE_DSTS + 8 * (index as usize & DEST_MASK)).load(Ordering::Relaxed)
}

#[inline]
fn record_words(lane: usize, index: u64, mask: usize) -> [u32; 8] {
    let k = index as usize & mask;
    unsafe { ((lane + LANE_WORDS + 32 * k) as *const [u32; 8]).read_volatile() }
}

#[inline]
fn first_whole(lane: usize, from: u64, capacity: usize) -> u64 {
    fence(Ordering::Acquire);
    let claimed = field(lane, LANE_CLAIMED).load(Ordering::Relaxed);
    from.max(claimed.saturating_sub(capacity as u64))
}

fn scan_lanes_for_pool(
    lanes: &Lanes,
    cursors: &[AtomicU64; MAX_LANES],
    pool_start: u64,
    pool_bytes: u64,
    mark_slot: fn(u64),
    mark_all: fn(),
) {
    let mut dsts = [0u64; DRAIN_CHUNK as usize];
    for (l, cursor) in cursors.iter().enumerate().take(lanes.made()) {
        let lane = lanes.lane(l);
        let published = field(lane, LANE_PUBLISHED).load(Ordering::Acquire);
        let mut next = cursor.load(Ordering::Relaxed);
        if published == next {
            continue;
        }
        let mut lost = published - next > DESTINATIONS as u64;
        next = next.max(published.saturating_sub(DESTINATIONS as u64));
        let mut marked = u64::MAX;
        while next < published {
            let end = published.min(next + DRAIN_CHUNK);
            for i in next..end {
                dsts[(i - next) as usize] = record_dst(lane, i);
            }
            let whole = first_whole(lane, next, DESTINATIONS);
            lost |= whole > next;
            for i in whole..end {
                let dst = dsts[(i - next) as usize];
                let off = dst.wrapping_sub(pool_start);
                if off < pool_bytes && (off >> 11 != marked || off & 31 != 0) {
                    mark_slot(dst);
                    marked = off >> 11;
                }
            }
            next = end;
        }
        if lost {
            mark_all();
        }
        // Release store after all `mark_slot` / `mark_all` calls so the lock-free fast path never
        // returns before every scanned record's dirty bit is visible.
        cursor.store(next, Ordering::Release);
    }
}

fn recover(lane: usize, from: u64, to: u64, reread: &mut Vec<u64>) -> u64 {
    if to - from <= DESTINATIONS as u64 {
        let start = reread.len();
        reread.extend((from..to).map(|i| record_dst(lane, i)));
        if first_whole(lane, from, DESTINATIONS) == from {
            return 0;
        }
        reread.truncate(start);
    }
    to - from
}

impl<'a> CompactDrain<'a> {
    fn new(lanes: &'a Lanes, sink: CompactSink, begin_epoch: fn() -> u64) -> Self {
        Self {
            lanes,
            advanced: Box::new([(0, 0); MAX_LANES]),
            prev_claimed: Box::new([0; MAX_LANES]),
            claimed: Box::new([0; MAX_LANES]),
            taken: Box::new([0; MAX_LANES]),
            seen: Box::new([0; MAX_LANES]),
            most_late: most_late(),
            sink,
            begin_epoch,
            records: Vec::with_capacity(INITIAL_CAP),
            plain: Vec::with_capacity(INITIAL_CAP),
            stragglers: Vec::new(),
            prev_epoch: 0,
            split_plain: None,
            slack: (*QUEUE_STATS).then(|| SlackWindow::new(std::time::Instant::now(), frames_begun())),
        }
    }

    fn part(&mut self, start: usize, bare: usize) {
        let taken = self.records.len() - start;
        self.plain.resize(bare + taken, 0);
        let (records, plain) = (&mut self.records[start..], &mut self.plain[bare..]);
        let (mut images, mut others) = (0, 0);
        for i in 0..taken {
            let record = records[i];
            let image = (record.1[3] >> 31) as usize;
            plain[others] = record.0;
            records[images] = record;
            others += 1 - image;
            images += image;
        }
        self.records.truncate(start + images);
        self.plain.truncate(bare + others);
    }

    fn drain_batch(&mut self) -> Drained {
        self.drain_batch_observed(|_| {})
    }

    // `before_count` runs before each lane's counter is read, so a test can place a writer between two reads.
    fn drain_batch_observed(&mut self, mut before_count: impl FnMut(usize)) -> Drained {
        let mut tries = 0;
        let (epoch, pending, made) = loop {
            let epoch = (self.begin_epoch)();
            let made = self.lanes.made();
            for l in 0..made {
                before_count(l);
                self.seen[l] = field(self.lanes.lane(l), LANE_PUBLISHED).load(Ordering::SeqCst);
            }
            // Claims read once all lanes were: a record claimed below this second reading may predate one this drain takes, so the next drain hands it over as a straggler.
            let read = made;
            let made = self.lanes.made();
            let mut pending = false;
            let mut late = 0;
            for l in 0..made {
                self.claimed[l] = field(self.lanes.lane(l), LANE_CLAIMED).load(Ordering::SeqCst);
                let seen = if l < read { self.seen[l] } else { self.taken[l] };
                pending |= self.claimed[l] != seen;
                late += self.claimed[l].saturating_sub(seen);
            }
            // This thread lost its core between the two readings and the title went on copying: all
            // of it would be stragglers. Nothing is taken yet, so both are read again.
            if late > self.most_late && tries < LATE_TRIES {
                tries += 1;
                continue;
            }
            for l in read..made {
                self.seen[l] = self.taken[l];
            }
            break (epoch, pending, made);
        };
        let mut advanced = 0;
        let mut total = 0;
        for l in 0..made {
            let taken = self.seen[l].max(self.taken[l]);
            total += taken;
            if taken != self.taken[l] {
                self.advanced[advanced] = (l, self.taken[l]);
                advanced += 1;
                self.taken[l] = taken;
            }
        }
        let mut lost = 0u64;
        let mut unmapped = 0;
        let apart = self.split_plain.unwrap_or_else(plain_by_sign);
        let words = self.lanes.words();
        let words_mask = words - 1;
        for k in 0..advanced {
            let (l, mut next) = self.advanced[k];
            let taken = self.taken[l];
            let lane = self.lanes.lane(l);
            let lag = taken - next;
            if let Some(slack) = &mut self.slack {
                slack.note_lane(l, lag);
            }
            if lag > words as u64 {
                let first = taken - words as u64;
                lost += first - next;
                unmapped += recover(lane, next, first, &mut self.stragglers);
                next = first;
            }
            let late = self.prev_claimed[l];
            while next < taken {
                let end = taken.min(next + DRAIN_CHUNK);
                let start = self.records.len();
                self.records.extend(
                    (next..end).map(|i| (record_dst(lane, i), record_words(lane, i, words_mask))),
                );
                let whole = first_whole(lane, next, words);
                if whole > next {
                    let gone = (whole.min(end) - next) as usize;
                    self.records.drain(start..start + gone);
                    lost += gone as u64;
                    unmapped += recover(lane, next, whole.min(end), &mut self.stragglers);
                }
                for i in whole..late.min(end) {
                    self.stragglers.push(self.records[start + (i - whole) as usize].0);
                }
                if apart {
                    self.part(start, self.plain.len());
                }
                next = end;
            }
        }
        if let Some(slack) = &mut self.slack {
            slack.maybe_log(std::time::Instant::now(), frames_begun(), made, words);
        }
        std::mem::swap(&mut self.prev_claimed, &mut self.claimed);
        Drained { lost, unmapped, next: total, pending, epoch }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrainPace {
    /// A lane overflowed or saw a heavy burst: drain again without waiting.
    Immediate,
    /// Records came, or a claim was still in flight: re-check soon without spinning.
    Short,
    /// Normal cadence (1 ms).
    Idle,
}

fn drain_with_guard(mut guard: MutexGuard<'static, Option<Box<CompactDrain<'static>>>>) -> DrainPace {
    let Some(d) = guard.as_mut() else {
        return DrainPace::Idle;
    };
    let Drained { lost, unmapped, next, pending, epoch } = d.drain_batch();
    let count = d.records.len() + d.plain.len();
    if count != 0 || lost != 0 {
        (d.sink)(&d.records, &d.plain, unmapped, next, d.prev_epoch, &d.stragglers);
        d.records.clear();
        d.plain.clear();
        d.stragglers.clear();
    }
    d.prev_epoch = if unmapped == 0 { epoch } else { 0 };
    if lost != 0 || count >= d.lanes.words() / 4 {
        DrainPace::Immediate
    } else if count != 0 || pending {
        DrainPace::Short
    } else {
        DrainPace::Idle
    }
}

fn drain_background_paced() -> DrainPace {
    let guard = match DRAIN.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return DrainPace::Short,
    };
    drain_with_guard(guard)
}

fn drain_now_paced() -> DrainPace {
    drain_with_guard(DRAIN.lock().unwrap_or_else(|e| e.into_inner()))
}

pub fn drain_now() {
    let _ = drain_now_paced();
}

/// A stand-in for a title thread and its table writer, for tests here and in the crates that write
/// the slots the title copies into.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use super::*;

    pub(super) const TEB_WORDS: usize = 0x2000 / 8;

    pub(super) fn set_gs(base: usize) {
        const ARCH_SET_GS: libc::c_int = 0x1001;
        // SAFETY: the test thread's own `GS:`, which nothing else of it uses on Linux.
        let done = unsafe { libc::syscall(libc::SYS_arch_prctl, ARCH_SET_GS, base) };
        assert_eq!(done, 0, "{}", std::io::Error::last_os_error());
    }

    fn mov_reg_reg(code: &mut Vec<u8>, dst: u8, src: u8) {
        let rex = 0x48 | ((src >> 3) << 2) | (dst >> 3);
        let modrm = 0xc0 | ((src & 7) << 3) | (dst & 7);
        code.extend([rex, 0x89, modrm]);
    }

    pub(super) fn build_trampoline(
        site: &Site,
        stub_fn: impl FnOnce(usize, usize) -> Option<Vec<u8>>,
    ) -> extern "win64" fn(usize, usize, usize) {
        const R11: u8 = 11;
        const R12: u8 = 12;
        const R13: u8 = 13;
        let mut page = vec![0xccu8; 4096];
        let len = site.store + store_len(site);
        let stub_off = 256usize;
        let ret_off = 768usize;
        let fake_at = ret_off - len;

        let stub = stub_fn(fake_at, stub_off).expect("stub_code returned None");
        assert!(stub_off + stub.len() <= fake_at);

        let mut entry = vec![
            0x53, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57,
        ];
        mov_reg_reg(&mut entry, R11, RCX);
        mov_reg_reg(&mut entry, R12, 2);
        mov_reg_reg(&mut entry, R13, R8);
        mov_reg_reg(&mut entry, site.base, R11);
        mov_reg_reg(&mut entry, site.index, R12);
        mov_reg_reg(&mut entry, site.source, R13);
        let jmp_rel = (stub_off as i64 - (entry.len() as i64 + 5)) as i32;
        entry.push(0xe9);
        entry.extend(jmp_rel.to_le_bytes());
        assert!(entry.len() <= stub_off);

        // Return epilogue at ret_off: restore non-volatile regs and return.
        let epilogue = [
            0x41, 0x5f, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5f, 0x5e, 0x5d, 0x5b, 0xc3,
        ];

        page[..entry.len()].copy_from_slice(&entry);
        page[stub_off..stub_off + stub.len()].copy_from_slice(&stub);
        page[ret_off..ret_off + epilogue.len()].copy_from_slice(&epilogue);
        let code = pengvin_linux::mem::code(&page).unwrap().as_ptr();
        // SAFETY: the entry above is win64 code taking three registers.
        unsafe { std::mem::transmute(code) }
    }

    /// The calling thread as a title thread with a lane of its own, and the first table writer's
    /// stub as the title runs it. The lane is given back when this is dropped, on the same thread.
    pub struct TitleCopier {
        teb: Box<[u64; TEB_WORDS]>,
        call: extern "win64" fn(usize, usize, usize),
    }

    impl TitleCopier {
        pub fn enter() -> Self {
            let mut teb = Box::new([0u64; TEB_WORDS]);
            teb[0x48 / 8] = u64::from(pengvin_linux::thread::tid());
            let at = teb.as_mut_ptr() as usize;
            LANES.take(at, this_thread());
            set_gs(at);
            let shared = LANES.shared().expect("a shared lane");
            let site = &SITES[0];
            let call = build_trampoline(site, |at, stub| stub_code(site, at, stub, shared));
            Self { teb, call }
        }

        /// Copies the eight words at `src` to `dst` as the title's table writer does.
        ///
        /// # Safety
        /// `src` is readable and `dst` writable for 32 bytes.
        pub unsafe fn copy(&self, dst: *mut [u32; 8], src: *const [u32; 8]) {
            (self.call)(dst as usize, 0, src as usize);
        }
    }

    impl Drop for TitleCopier {
        fn drop(&mut self) {
            set_gs(0);
            LANES.give(self.teb.as_mut_ptr() as usize);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{TEB_WORDS, build_trampoline, set_gs};
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    struct TitleThread<'a> {
        teb: Box<[u64; TEB_WORDS]>,
        lanes: &'a Lanes,
    }

    impl<'a> TitleThread<'a> {
        fn enter(lanes: &'a Lanes) -> Self {
            let mut teb = Box::new([0u64; TEB_WORDS]);
            teb[0x48 / 8] = u64::from(pengvin_linux::thread::tid());
            lanes.take(teb.as_ptr() as usize, this_thread());
            set_gs(teb.as_ptr() as usize);
            Self { teb, lanes }
        }

        fn at(&self) -> usize {
            self.teb.as_ptr() as usize
        }

        fn lane(&self) -> usize {
            self.teb[TEB_LANE / 8] as usize
        }

        fn current(&self) {
            set_gs(self.at());
        }
    }

    impl Drop for TitleThread<'_> {
        fn drop(&mut self) {
            set_gs(0);
            self.lanes.give(self.at());
        }
    }

    fn copier(lanes: &Lanes, site: &Site) -> extern "win64" fn(usize, usize, usize) {
        let shared = lanes.shared().expect("a shared lane");
        let words = lanes.words();
        build_trampoline(site, |at, stub| stub_code_with(site, at, stub, shared, words))
    }

    fn noop_compact_sink(_: &[CompactCopy], _: &[u64], _: u64, _: u64, _: u64, _: &[u64]) {}

    fn noop_begin_epoch() -> u64 {
        1
    }

    fn published(lane: usize) -> u64 {
        field(lane, LANE_PUBLISHED).load(Ordering::SeqCst)
    }

    fn claimed(lane: usize) -> &'static AtomicU64 {
        field(lane, LANE_CLAIMED)
    }

    fn put_record(lane: usize, index: u64, dst: u64, words: [u32; 8]) {
        let k = index as usize & LANE_MASK;
        unsafe {
            ((lane + LANE_DSTS + 8 * (index as usize & DEST_MASK)) as *mut u64).write_volatile(dst);
            ((lane + LANE_WORDS + 32 * k) as *mut [u32; 8]).write_volatile(words);
        }
    }

    #[test]
    fn slack_window_counts_records_max_lag_and_8k_16k_thresholds() {
        let mut s = SlackWindow::new(std::time::Instant::now(), 10);
        s.note_lane(1, 500);
        s.note_lane(2, 9_000);
        s.note_lane(1, 20_000);
        s.note_lane(3, 8_192); // exact boundary: not > 8_192

        assert_eq!(s.records_total, 500 + 9_000 + 20_000 + 8_192);
        assert_eq!(s.max_lag, 20_000);
        assert_eq!(s.max_lag_lane, 1);
        assert_eq!(s.lane_max_lag[1], 20_000);
        assert_eq!(s.lane_max_lag[2], 9_000);
        assert_eq!(s.lane_max_lag[3], 8_192);
        assert_eq!(s.over_8k, 2);
        assert_eq!(s.over_16k, 1);
    }

    #[test]
    fn ring_words_overflow_recovers_all_destinations_without_unmapped() {
        const SMALL: usize = 16_384;
        const TOTAL: usize = 40_000;
        let lanes = Box::new(Lanes::with_words(SMALL));
        let _thread = TitleThread::enter(&lanes);
        let call = copier(&lanes, &SITES[0]);
        let src = [0xA5A5_0001u32; 8];
        let mut dsts = vec![[0u32; 8]; 64];
        let base = dsts.as_mut_ptr() as usize;
        for i in 0..TOTAL {
            call(base, (i & 63) * 32, &src as *const [u32; 8] as usize);
        }
        let mut drain = CompactDrain::new(&lanes, noop_compact_sink, noop_begin_epoch);
        let drained = drain.drain_batch();
        let expected_lost = (TOTAL - SMALL) as u64;
        assert_eq!(drained.lost, expected_lost);
        assert_eq!(drained.unmapped, 0, "128 Ki DESTINATIONS must recover every lost word record");
        assert_eq!(drain.stragglers.len(), TOTAL - SMALL);
        assert_eq!(drain.records.len(), SMALL);
        for (i, &got_dst) in drain.stragglers.iter().enumerate() {
            assert_eq!(got_dst, (base + (i & 63) * 32) as u64);
        }
    }

    #[test]
    fn default_ring_words_emits_identical_stub_bytes_and_smaller_changes_only_mask() {
        assert_eq!(parse_ring_words(None), LANE_RECORDS);
        assert_eq!(parse_ring_words(Some("65536")), 65_536);
        assert_eq!(parse_ring_words(Some("16384")), 16_384);
        assert_eq!(parse_ring_words(Some("8192")), 8_192);
        assert_eq!(parse_ring_words(Some("4096")), LANE_RECORDS);
        assert_eq!(parse_ring_words(Some("12000")), LANE_RECORDS);
        assert_eq!(parse_ring_words(Some("131072")), LANE_RECORDS);

        let at = 0x1000_0000usize;
        let stub = 0x1000_2000usize;
        let shared = 0x2000_0000usize;
        let default_mask = (LANE_MASK as u32).to_le_bytes();
        let small_mask = ((16_384usize - 1) as u32).to_le_bytes();

        for (num, site) in SITES.iter().enumerate() {
            let def = stub_code_with(site, at, stub, shared, LANE_RECORDS).unwrap();
            let cur = stub_code(site, at, stub, shared).unwrap();
            assert_eq!(def, cur, "site {num}: default stub bytes must match today's stub");

            let small = stub_code_with(site, at, stub, shared, 16_384).unwrap();
            assert_eq!(def.len(), small.len(), "site {num}: stub length must not change");
            let diffs: Vec<usize> = def
                .iter()
                .zip(small.iter())
                .enumerate()
                .filter_map(|(i, (a, b))| (a != b).then_some(i))
                .collect();
            assert!(!diffs.is_empty(), "site {num}: smaller ring must patch the words mask");
            let first = diffs[0];
            assert!(diffs.last().unwrap() - first < 4, "site {num}: only the 4-byte mask immediate may differ");
            // Find the 4-byte aligned immediate containing the diff (preceded by opcode 0x25).
            let imm_at = (first.saturating_sub(3)..=first)
                .find(|&p| p > 0 && def[p - 1] == 0x25 && def[p..p + 4] == default_mask)
                .expect("expected `and eax, LANE_MASK`");
            assert_eq!(&small[imm_at..imm_at + 4], &small_mask);
        }
    }

    #[test]
    fn compact_all_six_sites_copy_and_record_accurately() {
        let lanes = Box::new(Lanes::new());
        let thread = TitleThread::enter(&lanes);
        let mut drain = CompactDrain::new(&lanes, noop_compact_sink, noop_begin_epoch);
        let mut dsts = vec![[0u32; 8]; SITES.len()];
        let srcs: Vec<[u32; 8]> = (0..SITES.len())
            .map(|i| std::array::from_fn(|w| 0x2000_0000 + (i as u32) * 16 + w as u32))
            .collect();

        for (num, site) in SITES.iter().enumerate() {
            let call = copier(&lanes, site);
            let base = dsts.as_mut_ptr() as usize;
            let index = num * 32;
            let src = &srcs[num] as *const [u32; 8] as usize;
            call(base, index, src);
            assert_eq!(dsts[num], srcs[num], "compact site {num} payload mismatch");
        }

        let drained = drain.drain_batch();
        assert_eq!(drained.lost, 0);
        assert!(!drained.pending);
        assert_eq!(drained.next, SITES.len() as u64);
        assert_eq!(lanes.issued(), SITES.len() as u64);
        assert_eq!(published(thread.lane()), SITES.len() as u64, "the thread's own lane took every copy");
        assert_eq!(published(lanes.lane(SHARED_LANE)), 0);
        assert_eq!(drain.records.len(), SITES.len());
        for (num, &(got_dst, got_words)) in drain.records.iter().enumerate() {
            let expected_dst = (dsts.as_ptr() as usize + num * 32) as u64;
            assert_eq!(got_dst, expected_dst);
            assert_eq!(got_words, srcs[num], "compact site {num} lane words mismatch");
        }
    }

    #[test]
    fn compact_ring_concurrent_race_writes_zero_wrong_slots() {
        const THREADS: usize = 6;
        const ITERS: usize = 200_000;
        let lanes = Box::new(Lanes::new());
        let lanes: &Lanes = &lanes;
        let call = copier(lanes, &SITES[0]);
        let call_addr = call as usize;
        let done = AtomicBool::new(false);
        let ready = &std::sync::Barrier::new(THREADS + 1);
        let (final_next, records, lost) = std::thread::scope(|s| {
            let reader = s.spawn(|| {
                let mut drain = CompactDrain::new(lanes, noop_compact_sink, noop_begin_epoch);
                let (mut records, mut lost) = (0u64, 0u64);
                ready.wait();
                loop {
                    let finished = done.load(Ordering::Acquire);
                    let drained = drain.drain_batch();
                    assert!(drained.next <= lanes.issued(), "drained exceeded issued");
                    records += drain.records.len() as u64;
                    lost += drained.lost;
                    drain.records.clear();
                    drain.stragglers.clear();
                    if finished {
                        assert!(!drained.pending, "a claim is left after all writers joined");
                        return (drained.next, records, lost);
                    }
                    std::thread::yield_now();
                }
            });
            let writers: Vec<_> = (0..THREADS)
                .map(|tid| {
                    s.spawn(move || {
                        let _teb = TitleThread::enter(lanes);
                        ready.wait();
                        let f: extern "win64" fn(usize, usize, usize) =
                            unsafe { std::mem::transmute(call_addr) };
                        let src = [0xB000_0000u32 + tid as u32; 8];
                        let mut dst = vec![[0u32; 8]; 64];
                        let base = dst.as_mut_ptr() as usize;
                        let src_ptr = &src as *const [u32; 8] as usize;
                        for i in 0..ITERS {
                            f(base, (i & 63) * 32, src_ptr);
                        }
                        for (k, d) in dst.iter().enumerate() {
                            assert_eq!(*d, src, "compact thread {tid} slot {k} corrupted");
                        }
                    })
                })
                .collect();
            for w in writers {
                w.join().unwrap();
            }
            done.store(true, Ordering::Release);
            reader.join().unwrap()
        });
        assert_eq!(lanes.issued(), (THREADS * ITERS) as u64);
        assert_eq!(final_next, lanes.issued());
        assert_eq!(records + lost, final_next);
        let own = (1..lanes.made()).filter(|&l| published(lanes.lane(l)) > 0).count();
        assert_eq!(own, THREADS, "every writer had a lane of its own");
        assert_eq!(published(lanes.lane(SHARED_LANE)), 0);
    }

    #[test]
    fn compact_ring_wrap_and_behind_on_one_shard_still_drains_others() {
        let lanes = Box::new(Lanes::new());
        let first = TitleThread::enter(&lanes);
        let call = copier(&lanes, &SITES[0]);
        let src = [77u32; 8];
        let mut dst = [0u32; 8];
        let total = LANE_RECORDS + 29;
        for _ in 0..total {
            call(&mut dst as *mut [u32; 8] as usize, 0, &src as *const [u32; 8] as usize);
        }
        let mut drain = CompactDrain::new(&lanes, noop_compact_sink, noop_begin_epoch);
        let drained = drain.drain_batch();
        assert_eq!((drained.lost, drained.unmapped), (29, 0));
        assert_eq!(drain.stragglers, vec![dst.as_ptr() as u64; 29]);
        assert!(!drained.pending);
        assert_eq!(drain.records.len(), LANE_RECORDS);
        assert_eq!(drained.next, total as u64);
        drain.records.clear();

        claimed(first.lane()).fetch_add(1, Ordering::AcqRel);
        let second = TitleThread::enter(&lanes);
        let other = [0x1111_2222u32; 8];
        call(&mut dst as *mut [u32; 8] as usize, 0, &other as *const [u32; 8] as usize);
        let drained = drain.drain_batch();
        assert_eq!(drained.lost, 0);
        assert!(drained.pending, "the first lane's claim is in flight");
        assert_eq!(drained.next, total as u64 + 1);
        assert_eq!(drain.records, vec![(&dst as *const [u32; 8] as u64, other)]);
        assert!(drained.next < lanes.issued());
        drop(second);
        first.current();
    }

    #[test]
    fn a_record_a_writer_claimed_a_lap_past_is_lost() {
        let lanes = Box::new(Lanes::new());
        let thread = TitleThread::enter(&lanes);
        let call = copier(&lanes, &SITES[0]);
        let src = [0x5151_0000u32, 1, 2, 3, 4, 5, 6, 7];
        let mut dst = [[0u32; 8]; 4];
        for k in 0..4 {
            call(dst.as_mut_ptr() as usize, k * 32, &src as *const [u32; 8] as usize);
        }
        claimed(thread.lane()).fetch_add(LANE_RECORDS as u64 - 2, Ordering::AcqRel);
        let mut drain = CompactDrain::new(&lanes, noop_compact_sink, noop_begin_epoch);
        let drained = drain.drain_batch();
        assert_eq!((drained.lost, drained.next), (2, 4));
        let base = dst.as_ptr() as u64;
        assert_eq!(drain.stragglers, vec![base, base + 32]);
        assert_eq!(drain.records, vec![(base + 64, src), (base + 96, src)]);
    }

    #[test]
    fn compact_ring_backlog_of_a_stalled_shard_is_handed_over_as_stragglers() {
        let lanes = Box::new(Lanes::new());
        let thread = TitleThread::enter(&lanes);
        let call = copier(&lanes, &SITES[0]);
        let src = [0x3333_0000u32, 1, 2, 3, 4, 5, 6, 7];
        let mut dst = [[0u32; 8]; 4];
        let base = dst.as_mut_ptr() as usize;
        let copy = |slot: usize| call(base, slot * 32, &src as *const [u32; 8] as usize);
        copy(0);
        let lane = thread.lane();
        let held = claimed(lane).fetch_add(1, Ordering::AcqRel);
        let mut drain = CompactDrain::new(&lanes, noop_compact_sink, noop_begin_epoch);
        let drained = drain.drain_batch();
        assert!(drained.pending, "the drain sees the claim in flight");
        assert_eq!(drain.records, vec![(base as u64, src)]);
        assert!(drain.stragglers.is_empty());
        drain.records.clear();
        let held_dst = (base + 32) as u64;
        put_record(lane, held, held_dst, src);
        field(lane, LANE_PUBLISHED).store(held + 1, Ordering::Release);
        copy(3);
        let drained = drain.drain_batch();
        assert_eq!((drained.lost, drained.next, drained.pending), (0, 3, false));
        assert_eq!(drain.records, vec![(held_dst, src), (base as u64 + 96, src)]);
        assert_eq!(drain.stragglers, vec![held_dst]);
    }

    #[test]
    fn copies_made_while_the_drain_lost_its_core_are_taken_by_it_and_are_no_stragglers() {
        let src = [0x6666_0000u32, 1, 2, 3, 4, 5, 6, 7];
        for (most_late, taken, stragglers) in [(u64::MAX, 2, 8), (4, 10, 0)] {
            let lanes = Box::new(Lanes::new());
            let first = TitleThread::enter(&lanes);
            let second = TitleThread::enter(&lanes);
            let call = copier(&lanes, &SITES[0]);
            let mut dst = [[0u32; 8]; 10];
            let base = dst.as_mut_ptr() as usize;
            let index_of = |t: &TitleThread| field(t.lane(), LANE_INDEX).load(Ordering::Relaxed) as usize;
            let (read, reading) = (index_of(&first), index_of(&second));
            assert!(read < reading);
            let mut drain = CompactDrain::new(&lanes, noop_compact_sink, noop_begin_epoch);
            drain.most_late = most_late;
            first.current();
            for slot in 8..10 {
                call(base, slot * 32, &src as *const [u32; 8] as usize);
            }
            let mut copied = false;
            let drained = drain.drain_batch_observed(|lane| {
                if lane == reading && !std::mem::replace(&mut copied, true) {
                    first.current();
                    for slot in 0..8 {
                        call(base, slot * 32, &src as *const [u32; 8] as usize);
                    }
                }
            });
            assert_eq!((drained.lost, drain.records.len(), drain.stragglers.len()), (0, taken, 0));
            drain.records.clear();
            let drained = drain.drain_batch();
            assert_eq!((drained.lost, drained.next, drained.pending), (0, 10, false));
            assert_eq!((drain.records.len(), drain.stragglers.len()), (10 - taken, stragglers));
        }
    }

    #[test]
    fn review2_an_older_record_handed_over_after_a_newer_one_is_a_straggler() {
        let lanes = Box::new(Lanes::new());
        let older = TitleThread::enter(&lanes);
        let newer = TitleThread::enter(&lanes);
        let call = copier(&lanes, &SITES[0]);
        let src = [0x4444_0000u32, 1, 2, 3, 4, 5, 6, 7];
        let mut dst = [[0u32; 8]; 2];
        let base = dst.as_mut_ptr() as usize;
        let index_of = |t: &TitleThread| field(t.lane(), LANE_INDEX).load(Ordering::Relaxed) as usize;
        let (older_index, newer_index) = (index_of(&older), index_of(&newer));
        assert!(older_index < newer_index);
        let copy_in = |t: &TitleThread, slot: usize| {
            t.current();
            call(base, slot * 32, &src as *const [u32; 8] as usize);
        };
        let mut drain = CompactDrain::new(&lanes, noop_compact_sink, noop_begin_epoch);
        let (first, second) = (base as u64, base as u64 + 32);
        drain.drain_batch_observed(|lane| {
            if lane == newer_index {
                copy_in(&older, 0);
                copy_in(&newer, 1);
            }
        });
        assert_eq!(drain.records, vec![(second, src)], "the drain read past the older copy's lane");
        assert!(drain.stragglers.is_empty());
        drain.records.clear();
        drain.drain_batch();
        assert_eq!(drain.records, vec![(first, src)]);
        assert_eq!(
            drain.stragglers,
            vec![first],
            "an older record came after a newer one of another lane and was no straggler"
        );
        drop(newer);
        older.current();
    }

    #[test]
    fn a_copy_that_meets_the_closed_gate_stores_only_once_it_opens() {
        let lanes = Box::new(Lanes::new());
        let lanes: &Lanes = &lanes;
        lanes.shared().expect("a shared lane");
        let call = copier(lanes, &SITES[0]) as usize;
        let src = [0x6a7e_0000u32, 1, 2, 3, 4, 5, 6, 7];
        #[repr(align(32))]
        struct Slot([u32; 8]);
        let mut dest = Slot([0u32; 8]);
        let slot = &mut dest.0;
        let at = &raw mut *slot as usize;
        let (lane_of, returned) = (AtomicU64::new(0), AtomicBool::new(false));
        std::thread::scope(|s| {
            let gate = close_in(lanes, at as u64).unwrap();
            s.spawn(|| {
                let thread = TitleThread::enter(lanes);
                lane_of.store(thread.lane() as u64, Ordering::Release);
                let f: extern "win64" fn(usize, usize, usize) = unsafe { std::mem::transmute(call) };
                f(at, 0, &raw const src as usize);
                returned.store(true, Ordering::Release);
            });
            let start = std::time::Instant::now();
            loop {
                let lane = lane_of.load(Ordering::Acquire) as usize;
                if lane != 0 && field(lane, LANE_DESTINATION).load(Ordering::Acquire) == at as u64 {
                    break;
                }
                assert!(!returned.load(Ordering::Acquire) && start.elapsed().as_secs() < 5);
                std::thread::yield_now();
            }
            let lane = lane_of.load(Ordering::Acquire) as usize;
            assert!(!returned.load(Ordering::Acquire), "the copy went through the closed gate");
            // SAFETY: the test's own slot, which only the stub writes.
            assert_eq!(unsafe { (at as *const [u32; 8]).read_volatile() }, [0; 8], "stored while the gate was closed");
            assert_eq!((claimed(lane).load(Ordering::SeqCst), published(lane)), (0, 0), "a waiting copy holds no claim");
            drop(gate);
        });
        assert!(returned.load(Ordering::Acquire));
        assert_eq!(*slot, src);
        let mut drain = CompactDrain::new(lanes, noop_compact_sink, noop_begin_epoch);
        let drained = drain.drain_batch();
        assert_eq!((drained.lost, drained.next, drained.pending), (0, 1, false));
        assert_eq!(drain.records, vec![(at as u64, src)]);
    }

    #[test]
    fn an_active_copy_refuses_rewrites_of_either_page_offset() {
        let lanes = Box::new(Lanes::new());
        let thread = TitleThread::enter(&lanes);
        let lane = thread.lane();
        field(lane, LANE_SOURCE).store(0x20a0, Ordering::Relaxed);
        field(lane, LANE_DESTINATION).store(0x1000, Ordering::SeqCst);
        for at in [0x1000, 0x20a0, 0x30a0] {
            assert!(close_in(&lanes, at).is_none());
            assert!(close_in(&lanes, at + 31).is_none());
            assert!(close_in(&lanes, at - 32).is_some());
        }
        field(lane, LANE_DESTINATION).store(0, Ordering::Release);
        assert!(close_in(&lanes, 0x1000).is_some());
    }

    #[test]
    fn a_thread_on_a_teb_not_its_own_writes_the_shared_lane() {
        let lanes = Box::new(Lanes::new());
        let call = copier(&lanes, &SITES[0]);
        let src = [0x1122_3344u32; 8];
        let mut dst = [[0u32; 8]; 2];
        let base = dst.as_mut_ptr() as usize;
        let owner = TitleThread::enter(&lanes);
        let teb = owner.at();
        call(base, 0, src.as_ptr() as usize);
        std::thread::scope(|s| {
            s.spawn(|| {
                set_gs(teb);
                call(base, 32, src.as_ptr() as usize);
                set_gs(0);
            });
        });
        assert_eq!(published(owner.lane()), 1, "only the owner writes its lane");
        assert_eq!(published(lanes.lane(SHARED_LANE)), 1, "the borrower took the shared lane");
        let mut drain = CompactDrain::new(&lanes, noop_compact_sink, noop_begin_epoch);
        let drained = drain.drain_batch();
        assert_eq!((drained.lost, drained.next, drained.pending), (0, 2, false));
        let mut got = drain.records.clone();
        got.sort_unstable();
        assert_eq!(got, vec![(base as u64, src), (base as u64 + 32, src)]);
        assert_eq!(field(lanes.lane(SHARED_LANE), LANE_LOCK).load(Ordering::Relaxed), 0, "the shared lane is left unlocked");
    }

    #[test]
    fn table_lanes_plain_split_matches_unsplit_drain_byte_for_byte() {
        let samples: [[u32; 8]; 6] = [
            [0x1111_0001, 2, 3, 0x0000_0000, 5, 6, 7, 8], // plain (bit 31 = 0)
            [0x2222_0001, 2, 3, 0x8000_0000, 5, 6, 7, 8], // image T# (bit 31 = 1)
            [0x3333_0001, 2, 3, 0x7fff_ffff, 5, 6, 7, 8], // plain (bit 31 = 0)
            [0x4444_0001, 2, 3, 0x9000_0001, 5, 6, 7, 8], // image T# (bit 31 = 1)
            [0x5555_0001, 2, 3, 0x1000_0000, 5, 6, 7, 8], // plain (bit 31 = 0)
            [0x6666_0001, 2, 3, 0xffff_ffff, 5, 6, 7, 8], // image T# (bit 31 = 1)
        ];

        let run = |split_plain: bool| {
            let lanes = Box::new(Lanes::new());
            let _thread = TitleThread::enter(&lanes);
            let mut dst = [[0u32; 8]; 6];
            let base = dst.as_mut_ptr() as usize;
            let call = copier(&lanes, &SITES[0]);
            for (i, sample) in samples.iter().enumerate() {
                call(base, i * 32, sample as *const [u32; 8] as usize);
            }
            assert_eq!(dst, samples, "copied descriptor bytes must match sources");
            let mut drain = CompactDrain::new(&lanes, noop_compact_sink, noop_begin_epoch);
            drain.split_plain = Some(split_plain);
            let drained = drain.drain_batch();
            (drained.lost, drained.unmapped, drained.next, drain.records, drain.plain, drain.stragglers, base as u64)
        };

        let (lost_off, unm_off, next_off, rec_off, plain_off, str_off, base_off) = run(false);
        let (lost_on, unm_on, next_on, rec_on, plain_on, str_on, base_on) = run(true);

        assert_eq!((lost_off, unm_off, next_off), (0, 0, samples.len() as u64));
        assert_eq!((lost_on, unm_on, next_on), (0, 0, samples.len() as u64));
        assert!(plain_off.is_empty());
        assert!(str_off.is_empty() && str_on.is_empty());

        let expected_images: Vec<(u64, [u32; 8])> = rec_off
            .iter()
            .filter(|(_, w)| (w[3] >> 31) != 0)
            .map(|&(at, w)| (at - base_off, w))
            .collect();
        let expected_plain: Vec<u64> = rec_off
            .iter()
            .filter(|(_, w)| (w[3] >> 31) == 0)
            .map(|&(at, _)| at - base_off)
            .collect();

        let got_images_on: Vec<(u64, [u32; 8])> = rec_on.iter().map(|&(at, w)| (at - base_on, w)).collect();
        let got_plain_on: Vec<u64> = plain_on.iter().map(|&at| at - base_on).collect();
        assert_eq!(got_images_on, expected_images);
        assert_eq!(got_plain_on, expected_plain);
    }
}

#[cfg(test)]
mod pool_scan_tests {
    use super::*;
    use pengvin_probe::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_LOCK: Mutex<()> = Mutex::new(());
    static MARKED_SLOTS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    static MARK_ALL_COUNT: AtomicU64 = AtomicU64::new(0);

    fn rec_slot(slot: u64) {
        MARKED_SLOTS.lock().unwrap().push(slot);
    }

    fn rec_all() {
        MARK_ALL_COUNT.fetch_add(1, Ordering::Relaxed);
    }

    fn reset_rec() {
        MARKED_SLOTS.lock().unwrap().clear();
        MARK_ALL_COUNT.store(0, Ordering::Relaxed);
    }

    #[test]
    fn compact_pool_scan_filters_pool_and_handles_lapped_ring() {
        let _lock = TEST_LOCK.lock().unwrap();
        reset_rec();
        let lanes = Box::new(Lanes::new());
        for l in 0..4 {
            lanes.make(l).expect("a lane");
        }
        let cursors: [AtomicU64; MAX_LANES] = std::array::from_fn(|_| AtomicU64::new(0));
        let pool_start = 0x1_0000_0000u64;
        let pool_bytes = 10 << 20;

        let write_rec = |l: usize, idx: u64, dst: u64| {
            let lane = lanes.lane(l);
            let k = idx as usize & DEST_MASK;
            unsafe { ((lane + LANE_DSTS + 8 * k) as *mut u64).write_volatile(dst) };
            field(lane, LANE_CLAIMED).store(idx + 1, Ordering::Release);
            field(lane, LANE_PUBLISHED).store(idx + 1, Ordering::Release);
        };

        write_rec(0, 0, pool_start + 64);
        write_rec(0, 1, pool_start + pool_bytes);
        write_rec(0, 2, pool_start + pool_bytes - 32);
        write_rec(3, 0, pool_start - 32);
        write_rec(3, 1, pool_start + 4096);

        scan_lanes_for_pool(&lanes, &cursors, pool_start, pool_bytes, rec_slot, rec_all);
        assert_eq!(MARK_ALL_COUNT.load(Ordering::Relaxed), 0);
        assert_eq!(
            *MARKED_SLOTS.lock().unwrap(),
            vec![pool_start + 64, pool_start + pool_bytes - 32, pool_start + 4096]
        );
        assert_eq!(cursors[0].load(Ordering::Acquire), 3);
        assert_eq!(cursors[3].load(Ordering::Acquire), 2);

        reset_rec();
        scan_lanes_for_pool(&lanes, &cursors, pool_start, pool_bytes, rec_slot, rec_all);
        assert!(MARKED_SLOTS.lock().unwrap().is_empty());
        assert_eq!(MARK_ALL_COUNT.load(Ordering::Relaxed), 0);

        reset_rec();
        let lapped = DESTINATIONS as u64 + 10;
        for idx in 10..lapped {
            write_rec(1, idx, pool_start + 8192);
        }
        scan_lanes_for_pool(&lanes, &cursors, pool_start, pool_bytes, rec_slot, rec_all);
        assert_eq!(MARK_ALL_COUNT.load(Ordering::Relaxed), 1, "a lapped lane marks the whole pool");
        assert_eq!(cursors[1].load(Ordering::Acquire), lapped);
        assert!(MARKED_SLOTS.lock().unwrap().iter().all(|&s| s == pool_start + 8192));
    }

    #[test]
    fn own_lane_copy_publishes_batch_and_writes_slots() {
        if !is_x86_feature_detected!("avx2") {
            return;
        }
        let lanes = Box::new(Lanes::new());
        let lane_ptr = lanes.make(0).expect("a lane");
        let lane = OwnLane::from_raw(lane_ptr);
        let srcs: [[u32; 8]; 3] = [
            [0x1111_0001; 8],
            [0x2222_0002; 8],
            [0x3333_0003; 8],
        ];
        let mut dsts: [[u32; 8]; 3] = [[0; 8]; 3];
        let src_ptrs = [
            srcs[0].as_ptr() as usize,
            srcs[1].as_ptr() as usize,
            srcs[2].as_ptr() as usize,
        ];
        let dst_ptrs = [
            dsts[0].as_mut_ptr() as usize,
            dsts[1].as_mut_ptr() as usize,
            dsts[2].as_mut_ptr() as usize,
        ];
        unsafe { lane.copy(&src_ptrs, &dst_ptrs) };
        assert_eq!(dsts, srcs);
        assert_eq!(field(lane_ptr, LANE_CLAIMED).load(Ordering::Acquire), 3);
        assert_eq!(field(lane_ptr, LANE_PUBLISHED).load(Ordering::Acquire), 3);
        assert_eq!(field(lane_ptr, LANE_DESTINATION).load(Ordering::Acquire), 0);
        let mask = ring_words() - 1;
        for i in 0..3 {
            let recorded_dst = field(lane_ptr, LANE_DSTS + 8 * (i & DEST_MASK)).load(Ordering::Relaxed);
            assert_eq!(recorded_dst, dst_ptrs[i] as u64);
            let recorded_words = unsafe {
                ((lane_ptr + LANE_WORDS + 32 * (i & mask)) as *const [u32; 8]).read_unaligned()
            };
            assert_eq!(recorded_words, srcs[i]);
        }
    }
}
