//! Diagnostics: a timeline of a few frames. `TIDEWALK_TIMELINE=<file>` writes
//! one, from the first present after `TIDEWALK_TIMELINE_AT` seconds (60) on
//! and for `TIDEWALK_TIMELINE_FRAMES` frames (3);
//! `TIDEWALK_TIMELINE=<from s>[+<from s>..],<frames>,<file>` one for each of
//! the times (each in a file of its own, the second in its name): a Chrome trace (JSON, for
//! `chrome://tracing` or Perfetto) and beside it a text summary (`.txt`)
//! with the chain of work and waits each frame's present came out of.
//! When no present comes for `TIDEWALK_TIMELINE_STALL` seconds (10; 0: never)
//! while it records, what it has is written, `.stall` in the file's name.
//!
//! What is recorded while it runs, by every thread:
//! - spans of ours ([`span`]): the title's calls, the submitting thread's
//!   stages, the relay's, the pools' jobs, texture and streaming work;
//! - parts summed where there are too many for spans (the submitting
//!   thread's steps by kind, `crate::host::parts`): one event a part a
//!   submission, with how many and how long;
//! - waits and the wake-ups that end them ([`hooks`]): the functions the
//!   title's threads wait with (its imports are bound to wrappers) and those
//!   our own code does (the entries of our own import table: every contended
//!   lock, condition and park of the standard library is a `WaitOnAddress`),
//!   each with the thread that woke it and where it waited;
//! - kernel calls on the address space that took long;
//! - the card: when each submission began and ended on it (timestamps).
//!
//! `TIDEWALK_CRITPATH=<from s>,<frames>,<file>` (or `1`: 60 s, 300 frames,
//! `critpath.bin`) records the same events for up to 5,000 frames, each
//! thread into places of its own in a larger buffer, and writes them as they
//! are (`report::write_critpath`) for `tools\critpath.py`, which walks each
//! frame's critical path back from its present. It samples, every
//! `TIDEWALK_CRITPATH_SAMPLE_US` (250; 0: never), only the
//! title's threads that submit, present and remap: where they wait without a
//! call (a loop on a fence's value).
//!
//! Without the variable nothing is wrapped and a span is one load of a
//! flag; a build without `diagnostics` or `timeline` has nothing of it.

#[cfg(all(windows, feature = "timeline"))]
mod hooks;
#[cfg(all(windows, feature = "timeline"))]
mod record;
#[cfg(all(windows, feature = "timeline"))]
mod report;

#[cfg(all(windows, feature = "timeline"))]
pub use hooks::import;
#[cfg(all(windows, feature = "timeline"))]
pub use record::{Span, span};
#[cfg(all(windows, feature = "timeline"))]
#[cfg_attr(not(feature = "diagnostics"), allow(unused_imports))]
pub(crate) use record::{called, card_wait, on, polled, presented, sent, summed, ticks, title_thread, told};

/// A dependency observed at this instant. The id is process-local.
#[inline(always)]
pub(crate) fn point(_name: &'static str, _id: u64) {
    #[cfg(all(windows, feature = "timeline"))]
    if record::on() {
        let now = record::ticks();
        record::put(record::Kind::Point, _name, (now, now), _id, 0, 0);
    }
}

/// A span of ours: from where it is made until it is dropped.
#[cfg(not(all(windows, feature = "timeline")))]
pub struct Span;

#[cfg(not(all(windows, feature = "timeline")))]
impl Span {
    /// The span ends here and another begins.
    #[inline(always)]
    pub fn next(&mut self, _name: &'static str) {}

    /// The span ends here.
    #[inline(always)]
    pub fn end(self) {}
}

/// A span named `name`.
#[cfg(not(all(windows, feature = "timeline")))]
#[inline(always)]
pub fn span(_name: &'static str) -> Span {
    Span
}
