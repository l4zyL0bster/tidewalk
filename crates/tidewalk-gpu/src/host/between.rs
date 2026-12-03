//! Diagnostics: what the CPU did while the card stood idle between two of
//! our submissions (`TIDEWALK_SUBMIT_GAPS=1`; it turns the stamps of
//! `TIDEWALK_CARD_SPANS` on). Why: on the heavy walk the card idles about
//! 8.8 ms a frame between the frame's submissions while delays spun once a
//! frame cost nothing (2026-12-01): is CPU time inside those gaps what holds
//! the card, and whose?
//!
//! A gap runs from the card's end of one bracketed submission to its start
//! of the next ([`super::spans`]), both put on the PC's counter by
//! `GetClockCalibration`. Its time goes, latest stage first, to where the
//! next submission was: on the queue, the card not at it yet (after its
//! `ExecuteCommandLists` returned); with `tidewalk-send` (handed over, not
//! sent yet); before that, to what the submitting thread was doing, by its
//! parts ([`super::parts::Clock`]) and the reason the line parked with. A
//! park with nothing in the line is the title not having submitted yet,
//! split by whether a thread of the title's was inside a call of ours
//! ([`crate::delay::TitleIn`]: its `ExecuteCommandLists`, `PresentX`, frame
//! wait, fence waits, waits on fences' events).
//!
//! shortcut: the submitting thread's state stands for the next submission's
//! before its hand-over (it may be preparing another queue's or a present);
//! "inside our calls" is any title thread in one of those calls, not the
//! submitting one alone; a submission sent by `TIDEWALK_SUBMIT_SPLIT`'s sender
//! has no hand-over time. Good enough to say which side the gaps are on.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use super::gaps::Lane;
use super::parts;

/// Where the time of a gap went.
const TITLE_INSIDE: u8 = 0;
const TITLE_OUTSIDE: u8 = 1;
const LISTS: u8 = 2;
const FENCE: u8 = 3;
const ASK: u8 = 4;
const FLIGHTS: u8 = 5;
const GATE: u8 = 6;
const PREPARING: u8 = 7;
const SENDING: u8 = 8;
const QUEUED: u8 = 9;
const REST: u8 = 10;
const CATS: usize = 11;

const NAMES: [&str; CATS] = [
    "the title not submitted yet, inside our calls",
    "the title not submitted yet, outside our calls",
    "tidewalk-submit waiting for list translation",
    "tidewalk-submit at a queue's wait not met (a fence or value: a landing, or the title's own signal)",
    "tidewalk-submit waiting for the asking",
    "tidewalk-submit waiting for flights it reads (a landing)",
    "tidewalk-submit waiting for tidewalk-send (the gate)",
    "tidewalk-submit preparing (refreshes, planning, preludes, the line)",
    "tidewalk-send, hand-over to ExecuteCommandLists returned",
    "sent, the card not at it yet",
    "the rest (tidewalk-submit untimed, or woken and not running yet)",
];

/// Whether gaps are measured: `TIDEWALK_SUBMIT_GAPS=1`.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("TIDEWALK_SUBMIT_GAPS").is_some_and(|v| v == "1");
        if on {
            tracing::info!("the card's gaps between submissions are measured, by what the CPU did in them (TIDEWALK_SUBMIT_GAPS=1)");
        }
        on
    })
}

/// How long the CPU's records are kept (PC ticks are converted at the line).
const KEEP_S: u64 = 5;

#[derive(Default)]
struct Log {
    /// The submitting thread's category from each time on.
    submit: VecDeque<(u64, u8)>,
    /// Whether a title thread is inside a call of ours, from each time on.
    title: VecDeque<(u64, bool)>,
    /// By host fence value: handed over at, `ExecuteCommandLists` returned at (0: not seen).
    marks: VecDeque<(u64, u64, u64)>,
    /// Gaps read from the card's stamps: from, to (card ticks), the next submission's fence.
    gaps: Vec<(u64, u64, u64)>,
}

static LOG: Mutex<Option<Log>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut Log) -> T) -> T {
    f(LOG.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Log::default))
}

fn now() -> u64 {
    crate::timeline::ticks()
}

/// The submitting thread is in `category` from now on.
fn submit_is(category: u8) {
    thread_local!(static LAST: std::cell::Cell<u8> = const { std::cell::Cell::new(u8::MAX) });
    if LAST.replace(category) != category {
        let t = now();
        with(|log| log.submit.push_back((t, category)));
    }
}

/// [`parts::Clock`] on the submitting thread: it is in `part` from now on
/// (`usize::MAX`: none).
pub(crate) fn part(part: usize) {
    if !on() {
        return;
    }
    submit_is(match part {
        parts::PREP_ASK => ASK,
        parts::SUB_FLIGHTS | parts::PREP_STALE => FLIGHTS,
        parts::SEND_WAIT | parts::PREP_GATE => GATE,
        usize::MAX => REST,
        _ => PREPARING,
    });
}

/// The line parks for `reason`, or (`None`) goes on.
pub(crate) fn park(reason: Option<Lane>) {
    if !on() {
        return;
    }
    submit_is(match reason {
        None => PREPARING,
        Some(Lane::NoEntries) => TITLE_OUTSIDE,
        Some(Lane::Recording) => LISTS,
        Some(Lane::Fence | Lane::Value) => FENCE,
        Some(_) => REST,
    });
}

/// A title thread enters (`true`) or leaves a call of ours.
pub(crate) fn title_in(entering: bool) {
    static INSIDE: AtomicU32 = AtomicU32::new(0);
    if !on() {
        return;
    }
    with(|log| {
        let was = if entering { INSIDE.fetch_add(1, Relaxed) } else { INSIDE.fetch_sub(1, Relaxed) };
        if (was == 0) == entering {
            log.title.push_back((now(), entering));
        }
    });
}

fn mark(fence: u64, at: impl FnOnce(&mut (u64, u64, u64))) {
    with(|log| {
        let i = match log.marks.iter().rposition(|m| m.0 == fence) {
            Some(i) => i,
            None => {
                log.marks.push_back((fence, 0, 0));
                if log.marks.len() > 4096 {
                    log.marks.pop_front();
                }
                log.marks.len() - 1
            }
        };
        at(&mut log.marks[i]);
    });
}

/// The submission signalling `fence` is handed to `tidewalk-send`.
pub(crate) fn handed(fence: u64) {
    if on() {
        let t = now();
        mark(fence, |m| m.1 = t);
    }
}

/// `ExecuteCommandLists` returned for the submission signalling `fence`.
pub(crate) fn sent(fence: u64) {
    if on() {
        let t = now();
        mark(fence, |m| m.2 = t);
    }
}

/// The card was idle from `from` to `to` (its ticks), before the submission signalling `fence`.
pub(crate) fn gap(from: u64, to: u64, fence: u64) {
    if on() && to > from {
        with(|log| {
            if log.gaps.len() < 1 << 16 {
                log.gaps.push((from, to, fence));
            }
        });
    }
}

/// Calls `add(state, from, to)` for the stretches of `[from, to)` by the
/// state in force (`None` before the first point).
fn split<S: Copy>(points: &VecDeque<(u64, S)>, from: u64, to: u64, mut add: impl FnMut(Option<S>, u64, u64)) {
    if to <= from {
        return;
    }
    let mut i = points.partition_point(|p| p.0 <= from);
    let mut state = i.checked_sub(1).map(|j| points[j].1);
    let mut at = from;
    while at < to {
        let next = points.get(i).map_or(to, |p| p.0.min(to));
        if next > at {
            add(state, at, next);
        }
        at = next;
        if let Some(p) = points.get(i) {
            state = Some(p.1);
        }
        i += 1;
    }
}

/// The gap `[g0, g1)` (PC ticks) before the submission with `marks`, by category into `sums`.
fn attribute(log: &Log, (g0, g1): (u64, u64), marks: Option<(u64, u64)>, sums: &mut [u64; CATS]) {
    let mut end = g1;
    let (handed, sent) = marks.unwrap_or((0, 0));
    if sent != 0 {
        let s = sent.clamp(g0, end);
        sums[QUEUED as usize] += end - s;
        end = s;
    }
    if handed != 0 {
        let h = handed.clamp(g0, end);
        sums[SENDING as usize] += end - h;
        end = h;
    }
    split(&log.submit, g0, end, |category, a, b| match category {
        Some(TITLE_OUTSIDE) => split(&log.title, a, b, |inside, c, d| {
            sums[if inside == Some(true) { TITLE_INSIDE } else { TITLE_OUTSIDE } as usize] += d - c;
        }),
        Some(c) => sums[c as usize] += b - a,
        None => sums[REST as usize] += b - a,
    });
}

/// For the frame line: the gaps read since the last one, per frame.
pub(super) fn line(frames: f64) {
    if !on() {
        return;
    }
    let Some(host) = super::host() else {
        return;
    };
    let (mut card, mut pc) = (0, 0);
    // SAFETY: plain queries.
    let card_frequency = unsafe {
        if host.queue.GetClockCalibration(&mut card, &mut pc).is_err() {
            return;
        }
        host.queue.GetTimestampFrequency().unwrap_or(0)
    };
    if card_frequency == 0 {
        return;
    }
    let mut pc_frequency = 0;
    // SAFETY: a valid out pointer.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut pc_frequency) };
    let pc_frequency = pc_frequency.max(1) as u64;
    let rate = pc_frequency as f64 / card_frequency as f64;
    let to_pc = |ticks: u64| (pc as f64 + (ticks as f64 - card as f64) * rate).max(0.0) as u64;
    let mut sums = [0u64; CATS];
    let mut count = 0usize;
    with(|log| {
        for (from, to, fence) in std::mem::take(&mut log.gaps) {
            let marks = log.marks.iter().rev().find(|m| m.0 == fence).map(|m| (m.1, m.2));
            attribute(log, (to_pc(from), to_pc(to)), marks, &mut sums);
            count += 1;
        }
        // What is older than the gaps still to come can go, but for the state in force.
        let cut = pc.saturating_sub(KEEP_S * pc_frequency);
        while log.submit.len() > 1 && log.submit[1].0 < cut {
            log.submit.pop_front();
        }
        while log.title.len() > 1 && log.title[1].0 < cut {
            log.title.pop_front();
        }
    });
    let ms = |ticks: u64| ticks as f64 * 1e3 / pc_frequency as f64 / frames;
    let all: u64 = sums.iter().sum();
    let parts: Vec<String> =
        (0..CATS).filter(|&c| sums[c] > 0).map(|c| format!("{} {:.2}", NAMES[c], ms(sums[c]))).collect();
    tracing::info!(
        "gaps between submissions per frame: {:.1} gaps, {:.2} ms the card idle: {} (TIDEWALK_SUBMIT_GAPS=1; the card's \
         stamps of some hundred submissions ago, its clock calibrated to the PC's; the latest stage of the next submission wins)",
        count as f64 / frames,
        ms(all),
        if parts.is_empty() { "none".to_string() } else { parts.join(", ") }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(submit: &[(u64, u8)], title: &[(u64, bool)]) -> Log {
        Log { submit: submit.iter().copied().collect(), title: title.iter().copied().collect(), ..Log::default() }
    }

    #[test]
    fn a_stretch_goes_to_the_state_in_force() {
        let points: VecDeque<(u64, u8)> = [(10, 1), (20, 2), (30, 3)].into_iter().collect();
        let mut got = Vec::new();
        split(&points, 5, 25, |s, a, b| got.push((s, a, b)));
        assert_eq!(got, [(None, 5, 10), (Some(1), 10, 20), (Some(2), 20, 25)]);
        got.clear();
        split(&points, 30, 40, |s, a, b| got.push((s, a, b)));
        assert_eq!(got, [(Some(3), 30, 40)]);
        got.clear();
        split(&points, 40, 40, |s, a, b| got.push((s, a, b)));
        assert!(got.is_empty());
    }

    #[test]
    fn a_gap_goes_to_the_latest_stage_then_the_submitting_thread() {
        // Preparing until 100, idle with nothing in the line from 100 to 150
        // (the title inside our calls from 120 to 130), preparing again.
        let log = log(&[(0, PREPARING), (100, TITLE_OUTSIDE), (150, PREPARING)], &[(120, true), (130, false)]);
        let mut sums = [0; CATS];
        // Card idle 90..200; handed over at 170, sent at 190.
        attribute(&log, (90, 200), Some((170, 190)), &mut sums);
        assert_eq!(sums[QUEUED as usize], 10);
        assert_eq!(sums[SENDING as usize], 20);
        assert_eq!(sums[PREPARING as usize], 10 + 20);
        assert_eq!(sums[TITLE_INSIDE as usize], 10);
        assert_eq!(sums[TITLE_OUTSIDE as usize], 40);
        assert_eq!(sums.iter().sum::<u64>(), 110);
        // Sent before the gap began: all of it on the queue.
        let mut sums = [0; CATS];
        attribute(&log, (90, 200), Some((50, 80)), &mut sums);
        assert_eq!(sums[QUEUED as usize], 110);
        assert_eq!(sums.iter().sum::<u64>(), 110);
        // Nothing known of the submission: the submitting thread's alone.
        let mut sums = [0; CATS];
        attribute(&log, (90, 200), None, &mut sums);
        assert_eq!(sums[PREPARING as usize], 60);
        assert_eq!(sums.iter().sum::<u64>(), 110);
    }
}
