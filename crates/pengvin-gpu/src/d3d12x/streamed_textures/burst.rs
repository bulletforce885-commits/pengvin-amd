//! Spreads a burst of streamed textures over several frames.
//!
//! Hundreds of textures landing at once were all recorded by the title's submitting thread in one frame, a hitch of tens
//! of milliseconds. A handle that already shows some levels can go on showing them a few frames more, so its
//! exchange may wait; a handle that shows nothing yet never waits.

use std::cell::Cell;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Op;

/// A frame's worth of time: the uploads that can wait share one allowance in it.
const WINDOW: Duration = Duration::from_millis(20);

/// `PENGVIN_TEXTURE_BURST`: the most uploads that can wait recorded in one [`WINDOW`]. Unset or 0: all at once.
fn limit() -> Option<usize> {
    static LIMIT: OnceLock<Option<usize>> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        let n = std::env::var("PENGVIN_TEXTURE_BURST").ok()?.trim().parse().ok().filter(|&n| n > 0);
        if let Some(n) = n {
            tracing::info!(uploads = n, "streamed textures: a burst is spread over frames");
        }
        n
    })
}

struct Window {
    since: Option<Instant>,
    left: usize,
}

static WINDOW_NOW: Mutex<Window> = Mutex::new(Window { since: None, left: 0 });

thread_local! {
    static WHOLE: Cell<bool> = const { Cell::new(false) };
}

/// While it lives, this thread takes the queue whole.
#[must_use]
pub struct Whole(());

pub fn whole() -> Whole {
    WHOLE.set(true);
    Whole(())
}

impl Drop for Whole {
    fn drop(&mut self) {
        WHOLE.set(false);
    }
}

/// The uploads that can wait which may be recorded now; `None` when bursts are not spread.
pub fn allowance() -> Option<usize> {
    let limit = limit()?;
    if WHOLE.get() {
        return None;
    }
    let mut w = WINDOW_NOW.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if w.since.is_none_or(|since| now.duration_since(since) >= WINDOW) {
        *w = Window { since: Some(now), left: limit };
    }
    Some(w.left)
}

pub fn spent(uploads: usize) {
    let mut w = WINDOW_NOW.lock().unwrap_or_else(|e| e.into_inner());
    w.left = w.left.saturating_sub(uploads);
}

/// The ops to record now and those left, both in queued order. Now: every op a handle that shows nothing yet depends
/// on, and of the others a leading run with at most `uploads` uploads.
pub(super) fn split<T, U>(
    ops: Vec<Op<T, U>>,
    uploads: usize,
    showing: impl Fn(u64) -> bool,
) -> (Vec<Op<T, U>>, Vec<Op<T, U>>) {
    if ops.iter().filter(|op| matches!(op, Op::Upload { .. })).count() <= uploads {
        return (ops, Vec::new());
    }
    // From the last op back: what an op that cannot wait reads or shows cannot wait either.
    let (mut textures, mut handles) = (HashSet::new(), HashSet::new());
    let mut must = vec![false; ops.len()];
    for (i, op) in ops.iter().enumerate().rev() {
        must[i] = match op {
            Op::Shows { handle, texture, .. } => {
                let now = handles.contains(handle) || textures.contains(&Arc::as_ptr(texture)) || !showing(*handle);
                if now {
                    handles.insert(*handle);
                    textures.insert(Arc::as_ptr(texture));
                }
                now
            }
            Op::Copy { from, into, .. } => {
                let now = textures.contains(&Arc::as_ptr(into));
                if now {
                    textures.insert(Arc::as_ptr(from));
                }
                now
            }
            Op::Upload { into, .. } => textures.contains(&Arc::as_ptr(into)),
        };
    }
    let (mut now, mut later) = (Vec::with_capacity(ops.len()), Vec::new());
    let mut left = uploads;
    for (op, must) in ops.into_iter().zip(must) {
        let upload = matches!(op, Op::Upload { .. });
        if must {
            now.push(op);
        } else if later.is_empty() && (!upload || left > 0) {
            left -= usize::from(upload);
            now.push(op);
        } else {
            later.push(op);
        }
    }
    (now, later)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::d3d12x::streamed_textures::CopyRange;

    type T = Arc<u32>;

    fn up(into: &T) -> Op<u32, ()> {
        Op::Upload { into: into.clone(), upload: () }
    }

    fn shows(handle: u64, texture: &T) -> Op<u32, ()> {
        Op::Shows { handle, first: 0, texture: texture.clone() }
    }

    fn copy(from: &T, into: &T) -> Op<u32, ()> {
        Op::Copy { from: from.clone(), into: into.clone(), range: CopyRange { levels: 0..1, slices: 1 } }
    }

    fn names(ops: &[Op<u32, ()>]) -> Vec<String> {
        ops.iter()
            .map(|op| match op {
                Op::Upload { into, .. } => format!("u{into}"),
                Op::Copy { from, into, .. } => format!("c{from}>{into}"),
                Op::Shows { handle, texture, .. } => format!("s{handle}={texture}"),
            })
            .collect()
    }

    #[test]
    fn a_small_queue_goes_whole() {
        let a = Arc::new(1);
        let (now, later) = split(vec![up(&a), shows(1, &a)], 1, |_| true);
        assert_eq!((names(&now), later.len()), (vec!["u1".into(), "s1=1".into()], 0));
    }

    #[test]
    fn the_rest_of_a_burst_waits_in_order() {
        let t: Vec<T> = (0..4).map(Arc::new).collect();
        let ops = t.iter().enumerate().flat_map(|(i, t)| [up(t), shows(i as u64, t)]).collect();
        let (now, later) = split(ops, 2, |_| true);
        assert_eq!(names(&now), ["u0", "s0=0", "u1", "s1=1"]);
        assert_eq!(names(&later), ["u2", "s2=2", "u3", "s3=3"]);
    }

    #[test]
    fn a_handle_that_shows_nothing_never_waits_nor_does_what_it_reads() {
        let t: Vec<T> = (0..4).map(Arc::new).collect();
        // Handle 9 shows nothing yet; its texture 3 is copied from texture 2, which handle 2 still has to upload.
        let ops = vec![up(&t[0]), shows(0, &t[0]), up(&t[1]), shows(1, &t[1]), up(&t[2]), shows(2, &t[2]), copy(&t[2], &t[3]), shows(9, &t[3])];
        let (now, later) = split(ops, 0, |h| h != 9);
        assert_eq!(names(&now), ["u2", "s2=2", "c2>3", "s9=3"]);
        assert_eq!(names(&later), ["u0", "s0=0", "u1", "s1=1"]);
    }

    #[test]
    fn a_handles_shows_keep_their_order() {
        let t: Vec<T> = (0..3).map(Arc::new).collect();
        // Handle 5's first exchange is what handle 7, which shows nothing, reads through texture 1.
        let ops = vec![up(&t[0]), shows(5, &t[0]), up(&t[1]), shows(5, &t[1]), shows(7, &t[1]), up(&t[2]), shows(5, &t[2])];
        let (now, later) = split(ops, 0, |h| h != 7);
        assert_eq!(names(&now), ["u0", "s5=0", "u1", "s5=1", "s7=1"]);
        assert_eq!(names(&later), ["u2", "s5=2"]);
    }
}
