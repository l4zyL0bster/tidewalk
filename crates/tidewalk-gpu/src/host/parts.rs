//! Diagnostics: the submitting thread's time by part, where the pieces are
//! too many and too short for spans of the timeline: the lists' steps by
//! kind, what the line does between submissions, and inside the refreshes
//! the asking, the arming of guards, the copying and the waits.
//!
//! Measured on the thread that submits, while the timeline records or with
//! `TIDEWALK_SUBMIT_PARTS=1` (builds with `diagnostics`); else a [`Clock`]
//! costs one load of a flag of the thread's, and without `diagnostics`
//! nothing. The parts are exclusive: a clock inside another's part takes
//! its time out of that part. Each submission adds what the thread summed
//! since the one before to the frame line's ([`line`]) and, while the
//! timeline records, puts one summed event per part
//! ([`crate::timeline::summed`]).

pub(crate) const STEP_COPY: usize = 0;
pub(crate) const STEP_FILL: usize = 1;
pub(crate) const STEP_PLACED: usize = 2;
pub(crate) const STEP_REFRESH: usize = 3;
pub(crate) const STEP_RUN: usize = 4;
pub(crate) const STEP_WRITE: usize = 5;
pub(crate) const STEP_TEXTURE: usize = 6;
pub(crate) const STEP_PLANE: usize = 7;
pub(crate) const STEP_TAKEN: usize = 8;
pub(crate) const STEP_FILLS: usize = 9;
pub(crate) const STEP_FLUSH: usize = 10;
pub(crate) const STEP_FLUSH_ONE: usize = 11;
pub(crate) const STEP_TEXTURES: usize = 12;
pub(crate) const STEP_PRELUDE: usize = 13;
pub(crate) const LINE_HEADS: usize = 14;
pub(crate) const LINE_UNFOLD: usize = 15;
pub(crate) const LINE_JOIN: usize = 16;
pub(crate) const LINE_MARKS: usize = 17;
pub(crate) const LINE_WAIT: usize = 18;
pub(crate) const REFRESH_ASK: usize = 19;
pub(crate) const REFRESH_ARM: usize = 20;
pub(crate) const REFRESH_LOOK: usize = 21;
pub(crate) const REFRESH_COPY: usize = 22;
pub(crate) const GUARDS_WAIT: usize = 23;
pub(crate) const HELPERS_WAIT: usize = 24;
pub(crate) const SEND_WAIT: usize = 25;
pub(crate) const REFRESH_KNOWN: usize = 26;
pub(crate) const FRONT_WALK: usize = 27;
pub(crate) const FRONT_SPANS: usize = 28;
pub(crate) const LAST_FLUSH: usize = 29;
pub(crate) const PREPARING: usize = 30;
pub(crate) const LINE_AROUND: usize = 31;
pub(crate) const AROUND_PRESENT: usize = 32;
pub(crate) const AROUND_CUT: usize = 33;
pub(crate) const SUB_LOCK: usize = 34;
pub(crate) const SUB_CARD_STEPS: usize = 35;
pub(crate) const SUB_FLIGHTS: usize = 36;
pub(crate) const SUB_HEAPS: usize = 37;
pub(crate) const PREP_ASK: usize = 38;
pub(crate) const PREP_STALE: usize = 39;
pub(crate) const PREP_GATE: usize = 40;
pub(crate) const PREP_SNAP: usize = 41;
pub(crate) const PREP_CARD: usize = 42;
pub(crate) const PREP_HAND: usize = 43;
pub(crate) const AFTER_LINE: usize = 44;
pub(crate) const AFTER_GIVE: usize = 45;
pub(crate) const AFTER_SETTLE: usize = 46;
pub(crate) const FRONT_SIFT: usize = 47;
pub(crate) const FRONT_ASK: usize = 48;
pub(crate) const FRONT_PASS: usize = 49;
pub(crate) const FRONT_END: usize = 50;

const PARTS: usize = 51;

/// The parts' names, by number: those of their spans too ([`Clock::spanned`]).
const NAMES: [&str; PARTS] = [
    "steps: title buffer copies",
    "steps: fills noted, or done one by one",
    "steps: copies at their place prepared",
    "steps: refreshes noted",
    "steps: steps of ours run",
    "steps: shader writes noted (snapshots)",
    "steps: textures noted",
    "steps: planes filled",
    "steps: left to the card",
    "steps: noted fills done",
    "steps: refreshes due before a title write",
    "steps: a copy refreshed before shaders write it",
    "steps: textures refreshed",
    "steps: preludes, and between lists",
    "the line: looking at the queues' heads",
    "the line: unfolding translated submissions",
    "the line: joining what follows",
    "the line: heap marks",
    "the line: waiting for work",
    "a copy's refresh: asking which pages were written",
    "a copy's refresh: arming guards",
    "a copy's refresh: pages looked at",
    "a copy's refresh: copying",
    "waiting for the guards' lock",
    "work spread over threads: waiting for the helpers",
    "waiting for tidewalk-send (TIDEWALK_SEND_THREAD=1)",
    "a copy's refresh: told nothing new without asking",
    "refreshes in front: the walk over the steps",
    "refreshes in front: sifting, asking ahead, the helpers",
    "the last refreshes",
    "a submission's preparing: the rest",
    "the line: around submissions and presents (outside preparing)",
    "the line: a present",
    "the line: a submission's cut",
    "before preparing: the lock, the sent waited for, the asking begun",
    "before preparing: steps given to the card",
    "before preparing: waiting for flights it reads from",
    "before preparing: the heaps' records begun, the sweep, gathering",
    "preparing: the asking waited for",
    "preparing: title bytes under flights' writes",
    "preparing: the gate (tidewalk-send)",
    "preparing: snapshots",
    "preparing: copies in the card's memory, views picked",
    "preparing: handing over",
    "after a submission: into the line",
    "after a submission: given to tidewalk-send",
    "after a submission: settles, the rest",
    "refreshes in front: sifting",
    "refreshes in front: asking ahead",
    "refreshes in front: the pass over the threads (this thread's share, its waits)",
    "refreshes in front: the end",
];

/// Counts of the refresh steps and the joins, for the line of [`counts_line`]
/// ([`count`]): refresh steps the front walk met, and dropped
/// (`TIDEWALK_REFRESH_SEEN`); steps added to a batch, under the front's
/// refreshes, dropped; why a step looked at was not dropped
/// (`crate::shadow::Shadow::seen_unchanged`); refreshes done, and of those the
/// ones that copied something; joins looked at (`crate::host::joinable`),
/// lists ahead whose written ranges were gathered, and kept
/// (`TIDEWALK_JOIN_KEEP`).
pub(crate) const FRONT_STEPS: usize = 0;
pub(crate) const FRONT_DROPPED: usize = 1;
pub(crate) const ADD_STEPS: usize = 2;
pub(crate) const ADD_AHEAD: usize = 3;
pub(crate) const ADD_DROPPED: usize = 4;
pub(crate) const KEPT_UNSEEN: usize = 5;
pub(crate) const KEPT_CHANGED: usize = 6;
pub(crate) const KEPT_WRITTEN: usize = 7;
pub(crate) const KEPT_UNASKED: usize = 8;
pub(crate) const KEPT_BUSY: usize = 9;
pub(crate) const REFRESHED: usize = 10;
pub(crate) const REFRESH_COPIED: usize = 11;
pub(crate) const JOINS: usize = 12;
pub(crate) const JOIN_GATHERED: usize = 13;
pub(crate) const JOIN_KEPT: usize = 14;
#[cfg(feature = "diagnostics")]
const COUNTED: usize = 15;

#[cfg(feature = "diagnostics")]
static COUNTS: [std::sync::atomic::AtomicU64; COUNTED] = [const { std::sync::atomic::AtomicU64::new(0) }; COUNTED];

/// Adds `n` to count `what` (diagnostics builds, with `TIDEWALK_SUBMIT_PARTS=1`).
#[inline(always)]
pub(crate) fn count(what: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    {
        static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if n != 0 && *ASKED.get_or_init(|| crate::switch::on("TIDEWALK_SUBMIT_PARTS")) {
            COUNTS[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (what, n);
}

/// For the frame line: [`count`]'s counts since the last, per frame.
#[cfg(feature = "diagnostics")]
fn counts_line(frames: f64) {
    let c: Vec<f64> = COUNTS.iter().map(|c| c.swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames).collect();
    if c.iter().all(|&n| n == 0.0) {
        return;
    }
    tracing::info!(
        "refresh steps and joins per frame (TIDEWALK_SUBMIT_PARTS=1; TIDEWALK_REFRESH_SEEN=1 drops, TIDEWALK_JOIN_KEEP=1 \
         keeps): the front walk met {:.0} refresh steps, dropped {:.0}; steps added {:.0}: under the front's {:.0}, \
         dropped {:.0}; not dropped: never told nothing new or outside it {:.0}, the copy changed {:.0}, written near it \
         {:.0}, not in the asking {:.0}, busy {:.0}; refreshes done {:.0}, {:.0} copied something; joins {:.0}, lists \
         ahead gathered {:.0}, kept {:.0}",
        c[FRONT_STEPS],
        c[FRONT_DROPPED],
        c[ADD_STEPS],
        c[ADD_AHEAD],
        c[ADD_DROPPED],
        c[KEPT_UNSEEN],
        c[KEPT_CHANGED],
        c[KEPT_WRITTEN],
        c[KEPT_UNASKED],
        c[KEPT_BUSY],
        c[REFRESHED],
        c[REFRESH_COPIED],
        c[JOINS],
        c[JOIN_GATHERED],
        c[JOIN_KEPT],
    );
}

/// Times a thread's work by part: each stretch goes to the part named at its
/// beginning ([`Clock::start`], [`Clock::next`]), until the next or the drop.
pub(crate) struct Clock {
    #[cfg(feature = "diagnostics")]
    at: u64,
    #[cfg(feature = "diagnostics")]
    nested: u64,
    #[cfg(feature = "diagnostics")]
    part: usize,
    /// The part of the clock this one runs inside (`usize::MAX`: none), for the gap line.
    #[cfg(feature = "diagnostics")]
    outer: usize,
    span: Option<crate::timeline::Span>,
}

impl Clock {
    /// A clock in part `part`.
    #[inline(always)]
    pub(crate) fn start(part: usize) -> Clock {
        #[cfg(feature = "diagnostics")]
        {
            let on = HERE.with(|h| h.on.get());
            Clock {
                at: if on { crate::timeline::ticks() } else { 0 },
                nested: if on { HERE.with(|h| h.nested.get()) } else { 0 },
                part,
                outer: if on { now_in(part) } else { usize::MAX },
                span: None,
            }
        }
        #[cfg(not(feature = "diagnostics"))]
        {
            let _ = part;
            Clock { span: None }
        }
    }

    /// [`Clock::start`], with a span of the timeline named as the part, on
    /// every thread.
    #[inline(always)]
    pub(crate) fn spanned(part: usize) -> Clock {
        let mut clock = Clock::start(part);
        clock.span = Some(crate::timeline::span(NAMES[part]));
        clock
    }

    /// The part ends here and `part` begins.
    #[inline(always)]
    pub(crate) fn next(&mut self, part: usize) {
        #[cfg(feature = "diagnostics")]
        {
            if self.at != 0 {
                self.close();
                now_in(part);
            }
            self.part = part;
        }
        if let Some(span) = &mut self.span {
            span.next(NAMES[part]);
        }
    }

    #[cfg(feature = "diagnostics")]
    fn close(&mut self) {
        let now = crate::timeline::ticks();
        HERE.with(|h| {
            let inside = h.nested.get() - self.nested;
            let own = (now - self.at).saturating_sub(inside);
            let (ticks, n) = h.sums[self.part].get();
            h.sums[self.part].set((ticks + own, n + 1));
            h.nested.set(self.nested + inside + own);
            self.nested = h.nested.get();
        });
        self.at = now;
    }
}

impl Drop for Clock {
    #[inline(always)]
    fn drop(&mut self) {
        #[cfg(feature = "diagnostics")]
        if self.at != 0 {
            self.close();
            now_in(self.outer);
        }
    }
}

/// This thread is in `part` from now on (`usize::MAX`: in none); the part it
/// was in. Told to the gap line (`super::between`).
#[cfg(feature = "diagnostics")]
fn now_in(part: usize) -> usize {
    let was = HERE.with(|h| h.part.replace(part));
    super::between::part(part);
    was
}

#[cfg(feature = "diagnostics")]
struct Here {
    /// Whether this thread's parts are timed.
    on: std::cell::Cell<bool>,
    /// The ticks the clocks of this thread have counted so far.
    nested: std::cell::Cell<u64>,
    /// When the sums were last taken ([`submission`]).
    since: std::cell::Cell<u64>,
    /// Per part, ticks and stretches since then.
    sums: [std::cell::Cell<(u64, u64)>; PARTS],
    /// The part this thread is in now (`usize::MAX`: none).
    part: std::cell::Cell<usize>,
}

#[cfg(feature = "diagnostics")]
thread_local! {
    static HERE: Here = const {
        Here {
            on: std::cell::Cell::new(false),
            nested: std::cell::Cell::new(0),
            since: std::cell::Cell::new(0),
            sums: [const { std::cell::Cell::new((0, 0)) }; PARTS],
            part: std::cell::Cell::new(usize::MAX),
        }
    };
}

/// Since the last frame line, per part: ticks and stretches.
#[cfg(feature = "diagnostics")]
static SUMS: [[std::sync::atomic::AtomicU64; 2]; PARTS] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; PARTS];

/// A submission begins on this thread: what was summed here since the last
/// goes to the frame line and the timeline, and whether this thread is timed
/// from here on is decided anew.
pub(crate) fn submission() {
    #[cfg(feature = "diagnostics")]
    {
        use std::sync::atomic::Ordering::Relaxed;
        static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let asked = *ASKED.get_or_init(|| crate::switch::on("TIDEWALK_SUBMIT_PARTS"));
        HERE.with(|h| {
            let since = h.since.replace(crate::timeline::ticks());
            for (part, sum) in h.sums.iter().enumerate() {
                let (ticks, n) = sum.take();
                if n > 0 {
                    SUMS[part][0].fetch_add(ticks, Relaxed);
                    SUMS[part][1].fetch_add(n, Relaxed);
                    crate::timeline::summed(NAMES[part], since, n, ticks);
                }
            }
            h.on.set(asked || crate::timeline::on() || super::between::on());
        });
    }
}

/// For the frame line: the parts since the last, per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    counts_line(frames);
    let mut frequency = 0;
    // SAFETY: a valid out pointer.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut frequency) };
    let ms = |ticks: u64| ticks as f64 * 1e3 / frequency.max(1) as f64 / frames;
    let taken: Vec<(usize, u64, u64)> = (0..PARTS)
        .map(|part| (part, SUMS[part][0].swap(0, Relaxed), SUMS[part][1].swap(0, Relaxed)))
        .filter(|p| p.2 > 0)
        .collect();
    if taken.is_empty() {
        return;
    }
    let all: u64 = taken.iter().map(|p| p.1).sum();
    let parts: Vec<String> =
        taken.iter().map(|&(part, ticks, n)| format!("{} {:.2} ms in {:.0}", NAMES[part], ms(ticks), n as f64 / frames)).collect();
    tracing::info!(
        "the submitting thread per frame, by part (TIDEWALK_SUBMIT_PARTS=1, or while the timeline records; each part without \
         those inside it): {:.1} ms timed: {}",
        ms(all),
        parts.join(", ")
    );
    let (waits, wait_ms) = taken.iter().find(|p| p.0 == GUARDS_WAIT).map_or((0.0, 0.0), |&(_, ticks, n)| (n as f64 / frames, ms(ticks)));
    let [outside, blocks, inside] = crate::watch::armed(frames);
    tracing::info!(
        "the guards' lock per frame: the submitting thread waited {waits:.0} times, {wait_ms:.2} ms; runs of guards armed \
         (all threads) outside the lock {outside:.0} ({blocks:.0} blocks), under it {inside:.0} (TIDEWALK_ARM_OUTSIDE=1 for outside)"
    );
}

#[cfg(all(test, feature = "diagnostics"))]
mod tests {
    use super::*;

    fn work(us: u128) {
        let began = std::time::Instant::now();
        while began.elapsed().as_micros() < us {
            std::hint::spin_loop();
        }
    }

    /// On a timed thread the parts reach the sums the frame line reads, each
    /// without the parts timed inside it.
    #[test]
    fn a_timed_thread_sums_its_parts_each_without_those_inside() {
        use std::sync::atomic::Ordering::Relaxed;
        HERE.with(|h| h.on.set(true));
        {
            let mut outer = Clock::start(LINE_JOIN);
            work(2000);
            {
                let _inner = Clock::start(LINE_UNFOLD);
                work(3000);
            }
            outer.next(LINE_MARKS);
            work(1000);
        }
        let sums: Vec<u64> = HERE.with(|h| [LINE_JOIN, LINE_UNFOLD, LINE_MARKS].map(|p| h.sums[p].get().0).to_vec());
        submission();
        let [join, unfold, marks] = [LINE_JOIN, LINE_UNFOLD, LINE_MARKS].map(|p| SUMS[p][1].load(Relaxed));
        assert!(join >= 1 && unfold >= 1 && marks >= 1, "{join} {unfold} {marks}");
        let mut frequency = 0;
        // SAFETY: a valid out pointer.
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut frequency) };
        let ms: Vec<f64> = sums.iter().map(|&t| t as f64 * 1e3 / frequency as f64).collect();
        // The outer part counts its own 2 ms, not the inner 3 ms.
        assert!(ms[0] >= 1.9 && ms[0] < 2.9, "{ms:?}");
        assert!(ms[1] >= 2.9 && ms[2] >= 0.9, "{ms:?}");
    }
}
