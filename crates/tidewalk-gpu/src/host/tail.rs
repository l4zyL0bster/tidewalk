//! `TIDEWALK_REFRESH_TAIL=1` (off by default; with [`super::refresh_front`]):
//! while the card runs the end of a frame, the copies that the frame's first
//! submission refreshed in front of its steps are refreshed again, on a
//! thread of ours and the refresh helpers, so that the next frame's first
//! submission finds most of them current and copies only what was written
//! since.
//!
//! Why: the title begins a frame only when the card has run the one before,
//! and the card waits for that frame's first submission; on the submitting
//! thread that submission's refreshes, its asking and the guards' lock took
//! some 6 ms of that wait (research walk-bound-2026-11-29, section 3). From
//! the present to the next frame's start the title writes nearly nothing and
//! the helpers are idle, and the first submission refreshes the same copies
//! every frame.
//!
//! What keeps it sound:
//! - A refresh ahead is an ordinary refresh, made earlier: under the
//!   submission lock, as a submission makes it (its one asking, the copies'
//!   own `update`, the asking's end), behind what was handed over to be sent
//!   ([`super::handover::gate`]). The submission still asks and decides as
//!   before: a page the title writes after the refresh ahead is found
//!   written by its asking (the kernel's bit, the guard's fault, or the
//!   journal's note of our own write) with a number above the one the copy
//!   took it under, and is copied again.
//! - No copy that shaders of a flight may be writing is touched: its
//!   landing is still to come ([`crate::shadow::Shadow::writes_pending`],
//!   looked at under the lock, where no flight declares a range, and cleared
//!   only once the landing is in title memory and noted). A landing into
//!   memory another copy covers is noted after its bytes are in, so that
//!   copy, read before, is copied again, as behind any submission.
//! - It gives way: a submission that wants the lock is never made to wait
//!   for more than one turn of [`TURN`] copies, and the next frame's first
//!   submission ends the round.
//! - Bounded: the copies of one submission, at most [`MOST`], and
//!   [`MOST_BYTES`] copied a round.

use crate::shadow::Shadow;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

/// A copy, from, to (title addresses), as [`super::Batch::refresh_front`]
/// has them.
type Span = (Arc<Shadow>, usize, usize);

/// The copies remembered, at most.
const MOST: usize = 16 << 10;
/// Copies to a turn under the submission lock.
const TURN: usize = 64;
/// Bytes copied a round, at most.
const MOST_BYTES: usize = 64 << 20;

pub(super) fn on() -> bool {
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if let Some(on) = crate::ab_on!("TIDEWALK_REFRESH_TAIL") {
        return on && super::refresh_front();
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("TIDEWALK_REFRESH_TAIL")) && super::refresh_front()
}

/// What the last frame's first submission refreshed in front.
static SPANS: Mutex<Vec<Span>> = Mutex::new(Vec::new());
/// A present went to the card since the last first submission.
static PRESENTED: AtomicBool = AtomicBool::new(false);
/// Rounds begun (one a present), for the thread that makes them.
static ROUND: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());
/// The next frame's first submission came: the round stops.
static STOP: AtomicBool = AtomicBool::new(false);
/// Submissions waiting for the submission lock.
static WANT: AtomicUsize = AtomicUsize::new(0);
/// Since the last frame line: rounds, copies refreshed ahead, bytes,
/// microseconds under the lock, microseconds from the present to the
/// round's end; of those copies, the next first submission found current,
/// and had to refresh again.
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
/// The copies (by address) of the last round.
#[cfg(feature = "diagnostics")]
static DONE: Mutex<Option<std::collections::HashSet<usize>>> = Mutex::new(None);

/// The title's present went to the card: every submission before it was
/// prepared. A round begins.
pub(crate) fn presented() {
    if !on() {
        return;
    }
    PRESENTED.store(true, Ordering::Release);
    STOP.store(false, Ordering::Release);
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("tidewalk-tail".into()).spawn(|| {
            crate::own_cpus::place_own_thread("tidewalk-tail");
            serve()
        });
    });
    *ROUND.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    ROUND.1.notify_all();
}

/// Before a submission takes the submission lock; [`got`] once it has it.
pub(super) fn wanting() {
    if counting() {
        WANT.fetch_add(1, Ordering::AcqRel);
    }
}

pub(super) fn got() {
    if counting() {
        WANT.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Whether [`wanting`] and [`got`] count: with [`on`], and always while
/// `TIDEWALK_AB` turns it on and off (one flip between the two must not
/// leave [`WANT`] off by one).
fn counting() -> bool {
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if crate::ab_on!("TIDEWALK_REFRESH_TAIL").is_some() {
        return true;
    }
    on()
}

/// [`super::Batch::refresh_front`] of a submission, under the lock, after
/// its asking: if it is the frame's first that refreshes anything, its
/// `spans` are remembered for the next round, and the round stops.
pub(super) fn front(spans: &[Span]) {
    if !on() || spans.is_empty() || !PRESENTED.swap(false, Ordering::AcqRel) {
        return;
    }
    STOP.store(true, Ordering::Release);
    #[cfg(feature = "diagnostics")]
    if let Some(done) = DONE.lock().unwrap_or_else(|e| e.into_inner()).take() {
        // (A look of its own, in diagnostics builds only: what the
        // submission's refreshes then find, as its asking left it.)
        let (mut current, mut again) = (0, 0);
        for (shadow, from, to) in spans.iter().filter(|s| done.contains(&(Arc::as_ptr(&s.0) as usize))) {
            if shadow.nothing_new(*from, *to - *from) {
                current += 1;
            } else {
                again += 1;
            }
        }
        COUNTS[5].fetch_add(current, Ordering::Relaxed);
        COUNTS[6].fetch_add(again, Ordering::Relaxed);
    }
    let mut kept = SPANS.lock().unwrap_or_else(|e| e.into_inner());
    kept.clear();
    kept.extend(spans.iter().take(MOST).cloned());
}

/// Whether the round `round` is over.
fn stopped(round: u64) -> bool {
    STOP.load(Ordering::Acquire) || *ROUND.0.lock().unwrap_or_else(|e| e.into_inner()) != round
}

/// `tidewalk-tail`: a round for each present.
fn serve() {
    let mut seen = 0;
    loop {
        let round = {
            let mut now = ROUND.0.lock().unwrap_or_else(|e| e.into_inner());
            while *now == seen {
                now = ROUND.1.wait(now).unwrap_or_else(|e| e.into_inner());
            }
            *now
        };
        seen = round;
        let Some(host) = super::host() else {
            continue;
        };
        let began = std::time::Instant::now();
        let spans = SPANS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (mut copies, mut bytes, mut locked) = (0, 0, 0);
        #[cfg(feature = "diagnostics")]
        {
            *DONE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Default::default());
        }
        'turns: for turn in spans.chunks(TURN) {
            if bytes >= MOST_BYTES {
                break;
            }
            // The lock, when no submission wants it; given back at once if
            // one came meanwhile.
            let held = loop {
                if stopped(round) {
                    break 'turns;
                }
                if WANT.load(Ordering::Acquire) > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    continue;
                }
                let held = host.submitted.lock().unwrap_or_else(|e| e.into_inner());
                if WANT.load(Ordering::Acquire) == 0 && !stopped(round) {
                    break held;
                }
            };
            let at = std::time::Instant::now();
            let (n, b) = self::turn(turn);
            (copies, bytes) = (copies + n.len(), bytes + b);
            // (Under the lock: the first submission sees all of it.)
            #[cfg(feature = "diagnostics")]
            if let Some(done) = DONE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                done.extend(n);
            }
            drop(held);
            locked += at.elapsed().as_micros() as u64;
        }
        for (i, n) in [1, copies as u64, bytes as u64, locked, began.elapsed().as_micros() as u64].into_iter().enumerate() {
            COUNTS[i].fetch_add(n, Ordering::Relaxed);
        }
    }
}

/// One turn, under the submission lock: `spans` refreshed as a
/// submission's are, but those shaders of a flight may be writing. The
/// copies refreshed (by address), and the bytes copied.
pub(super) fn turn(spans: &[Span]) -> (Vec<usize>, usize) {
    let spans: Vec<Span> = spans.iter().filter(|s| !s.0.writes_pending()).cloned().collect();
    if spans.is_empty() {
        return (Vec::new(), 0);
    }
    // Behind what was handed over: its take of the CPU sides is done.
    if super::handover::on() {
        super::handover::gate();
    }
    let ranges: Vec<(usize, usize)> = spans.iter().filter(|s| s.0.asked_ahead()).map(|s| (s.1, s.2)).collect();
    crate::watch::ask_once(&ranges);
    let keys = spans.iter().map(|s| Arc::as_ptr(&s.0) as usize).collect();
    let bytes = Arc::new(AtomicUsize::new(0));
    let copied = bytes.clone();
    crate::shadow::wide_each(spans.len(), move |i| {
        let (shadow, from, to) = &spans[i];
        if !shadow.nothing_new(*from, *to - *from) {
            copied.fetch_add(shadow.update(*from, *to - *from), Ordering::Relaxed);
        }
    });
    crate::watch::ask_once_end();
    (keys, bytes.load(Ordering::Relaxed))
}

/// For the frame line (diagnostics), per frame.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let [rounds, copies, bytes, locked, wall, current, again] =
        std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if rounds <= 0.0 {
        return;
    }
    tracing::info!(
        "refreshed ahead in the card's tail, per frame (TIDEWALK_REFRESH_TAIL=1): {rounds:.2} rounds, {copies:.0} copies, \
         {:.2} MB copied, {:.2} ms under the submission lock, {:.2} ms from the present to the round's end; the next first \
         submission found {current:.0} of them current and {again:.0} to refresh again",
        bytes / 1e6,
        locked / 1e3,
        wall / 1e3,
    );
}
