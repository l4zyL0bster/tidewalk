//! Diagnostics: what the card spends the time inside our lists on, by kind
//! (`TIDEWALK_CARD_SPLIT=1`). Where commands are put into a host list, the
//! kind of what follows is marked; a timestamp goes into the list wherever
//! the kind changes (adjacent marks of one kind are one segment) and one
//! before the list closes, resolved into the list's own read-back buffer.
//! The stamps are read when the list records again (its runs are done then).
//! What a mark does not see (barriers, state, our commands with no mark of
//! their own) counts to the segment it falls in; a list's head before its
//! first mark, preludes' barriers and the gaps between lists are in none.
//! Without the `diagnostics` feature every function here is empty.
//!
//! `TIDEWALK_CARD_SPLIT=2` also stamps every title dispatch and our passes
//! one by one, and adds a line: title compute by pipeline (shader hash),
//! what lies between dispatches (a title wait, a transition, a pass of
//! ours) and where the buffer copies they are given live; our passes by
//! which pass. Its stamps cost a little card time of their own: compare
//! its title compute total with `=1`'s.

use windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList;

use crate::pipeline::host::HostPipeline;

/// What a segment of a list does on the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The title's draws with no colour target bound.
    Depth,
    /// The title's other draws.
    Colour,
    /// The title's compute dispatches.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    Compute,
    /// The title's own copies, resolves and clears.
    TitleCopy,
    /// Our copies of title memory to the card (refreshes, placed constants,
    /// texture uploads, detiling, the card's steps).
    Upload,
    /// Our copies of what shaders wrote back for title memory.
    Back,
    /// Our other passes (clamps, twins, hashes, the picture's passes).
    Ours,
    /// What a list recorded after its stamps ran out.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    Over,
}

/// Where a closed list runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ran {
    /// In a submission, which says so with [`ran`].
    Later,
    /// In a submission sent next (a prelude).
    Inside,
    /// On its own, between submissions.
    Alone,
    /// Never: its recording is thrown away.
    Never,
}

/// Which of our other passes a [`Kind::Ours`] is (`TIDEWALK_CARD_SPLIT=2`);
/// a plain [`mark`] is `Other`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) enum Pass {
    /// Index 0, what a plain mark counts as; not named by a caller.
    #[allow(dead_code)]
    Other,
    Clamp,
    Batch,
    Twin,
    Plane,
    Hash,
    Ambient,
    Present,
}

/// Where a buffer copy given to a shader lives (`TIDEWALK_CARD_SPLIT=2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) enum Mem {
    /// The card's own memory.
    Card,
    /// The card's memory the CPU maps (resizable BAR).
    Bar,
    /// Title memory in place, in the PC's memory.
    InPlace,
    /// A copy or scratch memory in the PC's memory.
    Pc,
}

/// Marks that what `list` records next is of `kind` (`bytes` it moves, 0
/// if not at hand). `list` is open.
#[inline]
pub(crate) fn mark(list: &ID3D12GraphicsCommandList, kind: Kind, bytes: u64) {
    #[cfg(feature = "diagnostics")]
    on::mark(list, kind, bytes);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (list, kind, bytes);
}

/// [`mark`] of [`Kind::Ours`], for `pass`.
#[inline]
pub(crate) fn ours(list: &ID3D12GraphicsCommandList, pass: Pass) {
    #[cfg(feature = "diagnostics")]
    on::ours(list, pass);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (list, pass);
}

/// [`mark`] of [`Kind::Compute`] for a dispatch of `p` of `groups` thread
/// groups (`None`: indirect), bound since [`binding`].
#[inline]
pub(crate) fn dispatch(list: &ID3D12GraphicsCommandList, p: &HostPipeline, groups: Option<u64>) {
    #[cfg(feature = "diagnostics")]
    on::dispatch(list, p, groups);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (list, p, groups);
}

/// A dispatch's binding begins on this thread.
#[inline]
pub(crate) fn binding() {
    #[cfg(feature = "diagnostics")]
    on::binding();
}

/// A buffer in `mem` is given to the shader being bound on this thread.
#[inline]
pub(crate) fn bound(mem: Mem) {
    #[cfg(feature = "diagnostics")]
    on::bound(mem);
    #[cfg(not(feature = "diagnostics"))]
    let _ = mem;
}

/// The title's barrier or sync recorded a wait for every earlier shader
/// write (`uav`) or a transition into `list`.
#[inline]
pub(crate) fn waited(list: &ID3D12GraphicsCommandList, uav: bool, transition: bool) {
    #[cfg(feature = "diagnostics")]
    on::waited(list, uav, transition);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (list, uav, transition);
}

/// `list` is about to close (it is still open).
#[inline]
pub(crate) fn end(list: &ID3D12GraphicsCommandList, ran: Ran) {
    #[cfg(feature = "diagnostics")]
    on::end(list, ran);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (list, ran);
}

/// The closed `list` goes into a submission now.
#[inline]
pub(crate) fn ran(list: &ID3D12GraphicsCommandList) {
    #[cfg(feature = "diagnostics")]
    on::ran(list);
    #[cfg(not(feature = "diagnostics"))]
    let _ = list;
}

#[cfg(feature = "diagnostics")]
pub(super) use on::line;

#[cfg(feature = "diagnostics")]
mod on {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use windows::Win32::Graphics::Direct3D12::*;
    use windows::core::Interface;

    use super::{HostPipeline, Kind, Mem, Pass, Ran};

    const KINDS: usize = 8;
    const PASSES: [&str; 8] = ["other", "clamp", "batch", "twin copy", "plane", "hash", "ambient", "present"];
    /// What lies between two marks ([`gap`]).
    const GAPS: [&str; 6] = ["nothing", "a title wait", "a transition", "a pass of ours", "other work", "the list's edge"];
    const EDGE: usize = 5;
    /// Pipelines named in the line.
    const TOP: usize = 12;
    /// Pipelines named per title queue in the queue line.
    const TOP_QUEUE: usize = 5;
    /// A dispatch of more groups than this is wide: it fills the card, so it
    /// does not overlap for free on a second queue (measured with `card2w`).
    const NARROW: u64 = 256;
    /// What a segment's groups are for an indirect dispatch.
    const INDIRECT: u64 = u64::MAX;
    /// A run of compute with no draw between of at least this many dispatches is long.
    const LONG_RUN: u64 = 16;
    /// The title's queues in the queue line: by [`queue_of`].
    const QUEUES: [&str; 2] = ["direct queue", "compute queues"];

    /// A title queue's list type as a place in [`QUEUES`].
    fn queue_of(kind: Option<u32>) -> Option<usize> {
        match kind {
            Some(0) => Some(0),
            Some(crate::host::two_queues::COMPUTE) => Some(1),
            _ => None,
        }
    }

    /// A dispatch's width: 0 narrow, 1 wide, 2 indirect (unknown).
    fn width(groups: u64) -> usize {
        match groups {
            INDIRECT => 2,
            g if g > NARROW => 1,
            _ => 0,
        }
    }

    /// What lies between a mark and the one of `kind` next to it (`None`:
    /// the list's head or close), with `since` the waits between them
    /// (bit 0 a title wait, bit 1 a transition): an index in [`GAPS`].
    fn gap(since: u8, kind: Option<Kind>) -> usize {
        match kind {
            Some(Kind::Ours) => 3,
            _ if since & 1 != 0 => 1,
            _ if since & 2 != 0 => 2,
            Some(Kind::Compute) => 0,
            Some(_) => 4,
            None => EDGE,
        }
    }

    /// A pipeline's dispatches (`TIDEWALK_CARD_SPLIT=2`).
    #[derive(Default, Clone, Copy, PartialEq, Debug)]
    pub(super) struct Pipe {
        pub(super) ticks: u64,
        pub(super) segments: u64,
        pub(super) dispatches: u64,
        pub(super) indirect: u64,
        pub(super) groups: u64,
        /// Dispatches given a buffer in the PC's memory: a copy or scratch,
        /// title memory in place; in BAR memory.
        pub(super) pc: u64,
        pub(super) in_place: u64,
        pub(super) bar: u64,
    }
    const NAMES: [&str; KINDS] = [
        "depth-only draws",
        "colour draws",
        "title compute",
        "title copies/resolves/clears",
        "our uploads",
        "our copy-backs",
        "our other passes",
        "past the cap",
    ];

    /// Stamps a list recording takes at most; at the cap, the rest of the
    /// list (to the closing stamp) is one segment of [`Kind::Over`].
    pub(super) const CAP: u32 = 4096;

    /// The kinds of one recording's segments: segment `i` runs from stamp
    /// `i` to stamp `i + 1`; the last stamp is the closing one.
    #[derive(Default)]
    pub(super) struct Segments {
        kinds: Vec<Kind>,
        /// By segment: its tag (a dispatch's pipeline, a pass of ours; 0)
        /// and what ends it ([`gap`]).
        tags: Vec<u32>,
        ends: Vec<u8>,
        /// By segment: a dispatch's groups ([`INDIRECT`]; 0 for the rest).
        groups: Vec<u64>,
        /// The waits since the last mark ([`gap`]), and its kind.
        pub(super) since: u8,
        last: Option<Kind>,
    }

    impl Segments {
        /// The stamp to write before what is recorded next, if `kind`
        /// begins a segment.
        #[cfg(test)]
        pub(super) fn mark(&mut self, kind: Kind) -> Option<u32> {
            self.mark_as(kind, 0, false, 0).0
        }

        /// As `mark`, for a mark with `tag` (a dispatch's `groups`): one
        /// with another tag than the segment's begins one, and so does each
        /// one `alone`. Also what lies before the mark ([`gap`]).
        pub(super) fn mark_as(&mut self, kind: Kind, tag: u32, alone: bool, groups: u64) -> (Option<u32>, usize) {
            let before = gap(self.since, self.last);
            let since = std::mem::take(&mut self.since);
            self.last = Some(kind);
            let n = self.kinds.len() as u32;
            if !alone && self.kinds.last() == Some(&kind) && self.tags.last() == Some(&tag) || n >= CAP - 1 {
                return (None, before);
            }
            if let Some(end) = self.ends.last_mut() {
                *end = gap(since, Some(kind)) as u8;
            }
            self.kinds.push(if n == CAP - 2 { Kind::Over } else { kind });
            self.tags.push(tag);
            self.groups.push(groups);
            self.ends.push(EDGE as u8);
            (Some(n), before)
        }

        /// The closing stamp, if anything was marked.
        pub(super) fn end(&self) -> Option<u32> {
            (!self.kinds.is_empty()).then_some(self.kinds.len() as u32)
        }

        /// Adds the segments of a run whose stamps are `stamps`; `queue` the
        /// title queue it was submitted to ([`QUEUES`]), if one of those.
        pub(super) fn add(&self, stamps: &[u64], alone: bool, queue: Option<usize>, sums: &mut Sums) {
            let Some(n) = self.end() else { return };
            let Some(stamps) = stamps.get(..=n as usize) else { return };
            let w = usize::from(alone);
            sums.lists[w] += 1;
            sums.spanned[w] += stamps[n as usize].saturating_sub(stamps[0]);
            let mut by_queue = queue.map(|q| {
                let on = &mut sums.queues[q];
                on.lists += 1;
                on.spanned += stamps[n as usize].saturating_sub(stamps[0]);
                on
            });
            // The run of compute with no draw between (dispatches, ticks).
            let mut run = (0, 0);
            for (i, &kind) in self.kinds.iter().enumerate() {
                let (a, b) = (stamps[i], stamps[i + 1]);
                sums.backwards += u64::from(b < a);
                sums.ticks[w][kind as usize] += b.saturating_sub(a);
                sums.segments[kind as usize] += 1;
                // Tagged marks only with `TIDEWALK_CARD_SPLIT=2`.
                let (tag, end) = (self.tags[i], usize::from(self.ends[i]));
                if let Some(on) = by_queue.as_deref_mut() {
                    let t = b.saturating_sub(a);
                    on.ticks[kind as usize] += t;
                    on.segments[kind as usize] += 1;
                    match kind {
                        Kind::Compute if tag > 0 => {
                            on.dispatches += 1;
                            *on.pipes.entry(tag).or_default() += t;
                            let wide = &mut on.wide[width(self.groups[i])];
                            wide.0 += t;
                            wide.1 += 1;
                            run = (run.0 + 1, run.1 + t);
                        }
                        Kind::Depth | Kind::Colour => on.end_run(std::mem::take(&mut run)),
                        _ => {}
                    }
                }
                match kind {
                    Kind::Compute if tag > 0 => {
                        let pipe = sums.pipes.entry(tag).or_default();
                        pipe.ticks += b.saturating_sub(a);
                        pipe.segments += 1;
                        sums.ends[end].0 += b.saturating_sub(a);
                        sums.ends[end].1 += 1;
                    }
                    Kind::Ours => {
                        sums.passes[tag as usize].0 += b.saturating_sub(a);
                        sums.passes[tag as usize].1 += 1;
                    }
                    _ => {}
                }
            }
            if let Some(on) = by_queue {
                on.end_run(run);
            }
            sums.capped += u64::from(self.kinds.last() == Some(&Kind::Over));
        }
    }

    /// The lists of one of the title's queues ([`QUEUES`],
    /// `TIDEWALK_CARD_SPLIT=2`).
    #[derive(Default, Clone, PartialEq, Debug)]
    pub(super) struct Queue {
        pub(super) lists: u64,
        pub(super) spanned: u64,
        pub(super) ticks: [u64; KINDS],
        pub(super) segments: [u64; KINDS],
        pub(super) dispatches: u64,
        /// Ticks by pipeline.
        pub(super) pipes: HashMap<u32, u64>,
        /// Ticks and dispatches by [`width`].
        pub(super) wide: [(u64, u64); 3],
        /// Runs of compute with no draw between (a list's edge ends one
        /// too): number, dispatches, ticks; likewise the long ones ([`LONG_RUN`]).
        pub(super) runs: (u64, u64, u64),
        pub(super) long: (u64, u64, u64),
    }

    impl Queue {
        fn end_run(&mut self, (n, t): (u64, u64)) {
            if n == 0 {
                return;
            }
            for r in [&mut self.runs].into_iter().chain((n >= LONG_RUN).then_some(&mut self.long)) {
                *r = (r.0 + 1, r.1 + n, r.2 + t);
            }
        }

        fn text(&self, name: &str, ms: impl Fn(u64) -> f64, per: impl Fn(u64) -> f64, names: &[(String, String)]) -> String {
            let k = |kind: Kind| self.ticks[kind as usize];
            let c = Kind::Compute as usize;
            let mean = |(n, d, _): (u64, u64, u64)| if n > 0 { d as f64 / n as f64 } else { 0.0 };
            let text = format!(
                "{name} {:.1} lists, {:.2} ms: title compute {:.2} ms in {:.0} segments, {:.0} dispatches; draws {:.2} ms; \
                 our passes {:.2} ms; our uploads and copy-backs {:.2} ms; title copies {:.2} ms; compute runs with no draw \
                 between {:.1}, {:.2} ms, {:.1} dispatches a run, of them {LONG_RUN}+ dispatches {:.1}, {:.2} ms; dispatches of \
                 more than {NARROW} groups {:.2} ms in {:.0}, of {NARROW} or fewer {:.2} ms in {:.0}, indirect {:.2} ms in {:.0}; \
                 top pipelines",
                per(self.lists),
                ms(self.spanned),
                ms(self.ticks[c]),
                per(self.segments[c]),
                per(self.dispatches),
                ms(k(Kind::Depth) + k(Kind::Colour)),
                ms(k(Kind::Ours)),
                ms(k(Kind::Upload) + k(Kind::Back)),
                ms(k(Kind::TitleCopy)),
                per(self.runs.0),
                ms(self.runs.2),
                mean(self.runs),
                per(self.long.0),
                ms(self.long.2),
                ms(self.wide[1].0),
                per(self.wide[1].1),
                ms(self.wide[0].0),
                per(self.wide[0].1),
                ms(self.wide[2].0),
                per(self.wide[2].1),
            );
            let mut pipes: Vec<_> = self.pipes.iter().collect();
            pipes.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
            let top: Vec<String> = pipes
                .into_iter()
                .take(TOP_QUEUE)
                .map(|(&id, &t)| format!(" {} {:.2} ms", names.get(id as usize - 1).map_or("?", |(h, _)| h.as_str()), ms(t)))
                .collect();
            text + &top.join(",")
        }
    }

    /// What the stamps read so far add up to, and what the marks counted.
    #[derive(Default, Clone, PartialEq, Debug)]
    pub(super) struct Sums {
        /// `TIDEWALK_CARD_SPLIT=2`: by pipeline (its number in [`PIPELINES`]);
        /// dispatches by what lies before them, and the ticks and number
        /// of compute segments by what ends them ([`GAPS`]); ticks,
        /// segments and marks of our passes ([`PASSES`]).
        pub(super) pipes: HashMap<u32, Pipe>,
        pub(super) before: [u64; GAPS.len()],
        pub(super) ends: [(u64, u64); GAPS.len()],
        pub(super) passes: [(u64, u64, u64); PASSES.len()],
        /// The lists of the title's queues ([`QUEUES`]).
        pub(super) queues: [Queue; 2],
        /// Ticks by kind: in lists of submissions, in lists sent alone.
        pub(super) ticks: [[u64; KINDS]; 2],
        pub(super) segments: [u64; KINDS],
        /// Marks (commands or calls, as each place counts them), bytes.
        pub(super) items: [u64; KINDS],
        pub(super) bytes: [u64; KINDS],
        /// Lists read, and their ticks from first to last stamp, likewise.
        pub(super) lists: [u64; 2],
        pub(super) spanned: [u64; 2],
        /// Segments whose end stamp was before their start.
        pub(super) backwards: u64,
        /// Lists that ran out of stamps.
        pub(super) capped: u64,
        /// Recordings closed but not seen sent, not read.
        pub(super) unread: u64,
    }

    impl Sums {
        /// The line, per frame; `spans` the brackets' (busy, between) ms
        /// per frame of `TIDEWALK_CARD_SPANS`, if on.
        pub(super) fn text(&self, frames: f64, ticks_per_ms: f64, spans: Option<(f64, f64)>) -> String {
            let ms = |ticks: u64| ticks as f64 / ticks_per_ms / frames;
            let per = |n: u64| n as f64 / frames;
            let of = |inside: f64, total: Option<f64>| match total {
                Some(t) if t > 0.0 => format!(" of {t:.1} ms ({:.0}%)", 100.0 * inside / t),
                _ => String::new(),
            };
            let (inside, alone) = (ms(self.spanned[0]), ms(self.spanned[1]));
            let mut text = format!(
                "the card's work by kind per frame: lists in submissions {inside:.1} ms{} (rest: list heads, \
                 prelude barriers, gaps between lists), lists sent alone {alone:.1} ms{} (rest: idle); {:.1} + {:.1} lists",
                of(inside, spans.map(|s| s.0)),
                of(alone, spans.map(|s| s.1)),
                per(self.lists[0]),
                per(self.lists[1]),
            );
            for k in 0..KINDS {
                let (a, b) = (ms(self.ticks[0][k]), ms(self.ticks[1][k]));
                if a + b == 0.0 && self.items[k] == 0 {
                    continue;
                }
                text += &format!("; {} {a:.2} ms", NAMES[k]);
                if b > 0.0 {
                    text += &format!(" (+{b:.2} alone)");
                }
                text += &format!(" in {:.0} segments, {:.0} marks", per(self.segments[k]), per(self.items[k]));
                if self.bytes[k] > 0 {
                    text += &format!(", {:.1} MB", per(self.bytes[k]) / 1e6);
                }
            }
            text + &format!(
                "; {:.2} lists over {CAP} stamps, {:.1} segments backwards, {:.2} lists unread",
                per(self.capped),
                per(self.backwards),
                per(self.unread)
            )
        }

        /// The `TIDEWALK_CARD_SPLIT=2` line, per frame; `names` the
        /// pipelines' (shader hash, name) by number from 1.
        pub(super) fn fine_text(&self, frames: f64, ticks_per_ms: f64, names: &[(String, String)]) -> String {
            let ms = |ticks: u64| ticks as f64 / ticks_per_ms / frames;
            let per = |n: u64| n as f64 / frames;
            let mut pipes: Vec<_> = self.pipes.iter().collect();
            pipes.sort_by(|a, b| b.1.ticks.cmp(&a.1.ticks).then(a.0.cmp(b.0)));
            let mut text = "title compute by pipeline per frame".to_owned();
            for &(&id, p) in pipes.iter().take(TOP) {
                let (hash, name) = names.get(id as usize - 1).map_or(("?", "?"), |(h, n)| (h.as_str(), n.as_str()));
                text += &format!(
                    "; {hash} {name} {:.2} ms in {:.0} segments, {:.0} dispatches ({:.0} indirect), {:.0} groups, \
                     PC memory bound in {:.0} (in place {:.0}), BAR in {:.0}",
                    ms(p.ticks),
                    per(p.segments),
                    per(p.dispatches),
                    per(p.indirect),
                    per(p.groups),
                    per(p.pc),
                    per(p.in_place),
                    per(p.bar)
                );
            }
            let rest = pipes.iter().skip(TOP).fold(Pipe::default(), |mut r, (_, p)| {
                r.ticks += p.ticks;
                r.dispatches += p.dispatches;
                r.pc += p.pc;
                r
            });
            text += &format!(
                "; the other {} pipelines {:.2} ms, {:.0} dispatches, PC memory bound in {:.0}; dispatches after",
                pipes.len().saturating_sub(TOP),
                ms(rest.ticks),
                per(rest.dispatches),
                per(rest.pc)
            );
            for (g, &n) in GAPS.iter().zip(&self.before) {
                text += &format!(" {g} {:.0},", per(n));
            }
            text.pop();
            text += "; compute segments ended by";
            for (g, &(t, n)) in GAPS.iter().zip(&self.ends) {
                text += &format!(" {g} {:.2} ms in {:.0},", ms(t), per(n));
            }
            text.pop();
            text += "; our other passes";
            for (p, &(t, n, m)) in PASSES.iter().zip(&self.passes) {
                text += &format!(" {p} {:.2} ms in {:.0} segments, {:.0} marks,", ms(t), per(n), per(m));
            }
            text.pop();
            text
        }

        /// The `TIDEWALK_CARD_SPLIT=2` line of the lists by the title's queue
        /// they were submitted to, per frame; `names` as in [`Sums::fine_text`].
        pub(super) fn queue_text(&self, frames: f64, ticks_per_ms: f64, names: &[(String, String)]) -> String {
            let ms = |ticks: u64| ticks as f64 / ticks_per_ms / frames;
            let per = |n: u64| n as f64 / frames;
            let parts: Vec<String> = QUEUES.iter().zip(&self.queues).map(|(name, q)| q.text(name, ms, per, names)).collect();
            format!("the card's work by the title's queue per frame: {}", parts.join("; "))
        }
    }

    /// A list's marks, and its stamps and where they are read back.
    #[derive(Default)]
    struct Marks {
        segments: Segments,
        /// Query heap, read-back buffer, its mapping; `None` inside if
        /// they could not be made.
        stamps: Option<Option<(ID3D12QueryHeap, ID3D12Resource, usize)>>,
        open: bool,
        /// The last recording ran (and where), so its stamps can be read.
        ran: Option<bool>,
        /// The title queue it was last submitted to ([`queue_of`]).
        queue: Option<usize>,
        closed: bool,
    }

    // SAFETY: free-threaded objects and a mapping only read behind a lock.
    unsafe impl Send for Marks {}

    impl Marks {
        fn stamps(&mut self) -> Option<&(ID3D12QueryHeap, ID3D12Resource, usize)> {
            self.stamps
                .get_or_insert_with(|| {
                    make()
                        .inspect_err(|e| tracing::warn!(error = %e, "no stamps for the card's work by kind"))
                        .ok()
                })
                .as_ref()
        }

        /// Adds the last recording's stamps, if it ran.
        fn read(&mut self, sums: &mut Sums) {
            match (self.ran.take(), &self.stamps) {
                (Some(alone), Some(Some((_, _, data)))) => {
                    let n = self.segments.end().map_or(0, |n| n as usize + 1);
                    // SAFETY: the list was reset to record again, so its
                    // runs, and the resolve at their end, are done; the
                    // range is inside the mapping; the CPU never writes it.
                    let stamps: Vec<u64> =
                        (0..n).map(|i| unsafe { (*data as *const u64).add(i).read_volatile() }).collect();
                    self.segments.add(&stamps, alone, self.queue, sums);
                }
                (None, _) if self.closed => sums.unread += 1,
                _ => {}
            }
            self.closed = false;
            self.queue = None;
        }
    }

    fn make() -> windows::core::Result<(ID3D12QueryHeap, ID3D12Resource, usize)> {
        let host = super::super::host().ok_or_else(windows::core::Error::empty)?;
        // SAFETY: plain object creation and a mapping of a read-back buffer.
        unsafe {
            let mut heap: Option<ID3D12QueryHeap> = None;
            host.device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: CAP, NodeMask: 0 },
                &mut heap,
            )?;
            let heap = heap.ok_or_else(windows::core::Error::empty)?;
            let back = host.read_back_buffer(8 * u64::from(CAP)).ok_or_else(windows::core::Error::empty)?;
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data))?;
            Ok((heap, back, data as usize))
        }
    }

    struct Split {
        lists: HashMap<usize, Marks>,
        sums: Sums,
    }

    static SPLIT: Mutex<Option<Split>> = Mutex::new(None);

    /// The pipelines' (shader hash, name), numbered from 1, and the numbers.
    static PIPELINES: Mutex<(Vec<(String, String)>, Option<HashMap<String, u32>>)> = Mutex::new((Vec::new(), None));

    /// `TIDEWALK_CARD_SPLIT`: 0 off, 1, 2 (also by pipeline and pass).
    fn mode() -> u8 {
        static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
        *MODE.get_or_init(|| match std::env::var("TIDEWALK_CARD_SPLIT").as_deref() {
            Ok("1") => 1,
            Ok("2") => 2,
            _ => 0,
        })
    }

    fn on() -> bool {
        mode() != 0
    }

    fn fine() -> bool {
        mode() == 2
    }

    std::thread_local! {
        /// What the dispatch being bound on this thread was given: a bit
        /// per [`Mem`].
        static BOUND: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    }

    pub(super) fn binding() {
        if fine() {
            BOUND.set(0);
        }
    }

    pub(super) fn bound(mem: Mem) {
        if fine() {
            BOUND.set(BOUND.get() | 1 << mem as u8);
        }
    }

    pub(super) fn waited(list: &ID3D12GraphicsCommandList, uav: bool, transition: bool) {
        if !fine() {
            return;
        }
        with(|lists, _| {
            if let Some(marks) = lists.get_mut(&(list.as_raw() as usize)).filter(|m| m.open) {
                marks.segments.since |= u8::from(uav) | u8::from(transition) << 1;
            }
        });
    }

    pub(super) fn ours(list: &ID3D12GraphicsCommandList, pass: Pass) {
        if !fine() {
            return mark(list, Kind::Ours, 0);
        }
        with(|lists, sums| {
            sums.passes[pass as usize].2 += 1;
            record(lists, sums, list, Kind::Ours, 0, pass as u32, false, 0);
        });
    }

    pub(super) fn dispatch(list: &ID3D12GraphicsCommandList, p: &HostPipeline, groups: Option<u64>) {
        if !fine() {
            return mark(list, Kind::Compute, 0);
        }
        let mem = BOUND.take();
        let hash = p.stages.first().map_or("", |s| s.shader.hash.as_str());
        let id = {
            let mut names = PIPELINES.lock().unwrap_or_else(|e| e.into_inner());
            let (all, ids) = &mut *names;
            *ids.get_or_insert_with(HashMap::new).entry(hash.to_owned()).or_insert_with(|| {
                all.push((hash.to_owned(), p.name.clone()));
                all.len() as u32
            })
        };
        with(|lists, sums| {
            let pipe = sums.pipes.entry(id).or_default();
            pipe.dispatches += 1;
            pipe.indirect += u64::from(groups.is_none());
            pipe.groups += groups.unwrap_or(0);
            pipe.pc += u64::from(mem & (1 << Mem::Pc as u8 | 1 << Mem::InPlace as u8) != 0);
            pipe.in_place += u64::from(mem & 1 << Mem::InPlace as u8 != 0);
            pipe.bar += u64::from(mem & 1 << Mem::Bar as u8 != 0);
            let before = record(lists, sums, list, Kind::Compute, 0, id, true, groups.unwrap_or(INDIRECT));
            sums.before[before] += 1;
        });
    }

    fn with(f: impl FnOnce(&mut HashMap<usize, Marks>, &mut Sums)) {
        let mut split = SPLIT.lock().unwrap_or_else(|e| e.into_inner());
        let Split { lists, sums } = split.get_or_insert_with(|| Split { lists: HashMap::new(), sums: Sums::default() });
        f(lists, sums);
    }

    pub(super) fn mark(list: &ID3D12GraphicsCommandList, kind: Kind, bytes: u64) {
        if !on() {
            return;
        }
        with(|lists, sums| {
            record(lists, sums, list, kind, bytes, 0, false, 0);
        });
    }

    /// [`mark`] with a tag ([`Segments::mark_as`]); what lies before it.
    #[allow(clippy::too_many_arguments)]
    fn record(
        lists: &mut HashMap<usize, Marks>,
        sums: &mut Sums,
        list: &ID3D12GraphicsCommandList,
        kind: Kind,
        bytes: u64,
        tag: u32,
        alone: bool,
        groups: u64,
    ) -> usize {
        sums.items[kind as usize] += 1;
        sums.bytes[kind as usize] += bytes;
        let marks = lists.entry(list.as_raw() as usize).or_default();
        if !marks.open {
            marks.read(sums);
            marks.segments = Segments::default();
            marks.open = true;
        }
        if marks.stamps().is_none() {
            return EDGE;
        }
        let (at, before) = marks.segments.mark_as(kind, tag, alone, groups);
        if let Some(at) = at
            && let Some(Some((heap, ..))) = &marks.stamps
        {
            // SAFETY: an open list and our heap; `at` is below its count.
            unsafe { list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, at) };
        }
        before
    }

    pub(super) fn end(list: &ID3D12GraphicsCommandList, ran: Ran) {
        if !on() {
            return;
        }
        with(|lists, _| {
            let Some(marks) = lists.get_mut(&(list.as_raw() as usize)).filter(|m| m.open) else { return };
            marks.open = false;
            let (Some(n), Some(Some((heap, back, _)))) = (marks.segments.end(), &marks.stamps) else { return };
            if ran == Ran::Never {
                return;
            }
            // SAFETY: an open list, our heap and read-back buffer; stamps
            // 0..=n were all written in this recording.
            unsafe {
                list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, n);
                list.ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, n + 1, back, 0);
            }
            marks.closed = true;
            marks.ran = match ran {
                Ran::Inside => Some(false),
                Ran::Alone => Some(true),
                _ => None,
            };
        });
    }

    pub(super) fn ran(list: &ID3D12GraphicsCommandList) {
        if !on() {
            return;
        }
        with(|lists, _| {
            if let Some(marks) = lists.get_mut(&(list.as_raw() as usize))
                && marks.closed
            {
                marks.ran = Some(false);
                // On the thread that sends the title queue's submission.
                marks.queue = queue_of(crate::host::two_queues::title_kind());
            }
        });
    }

    /// For the frame-rate line: what the stamps read since the last one say,
    /// per frame (lists are read when they record again, a frame or so
    /// later: a steady-scene average).
    pub(crate) fn line(frames: f64, spans: Option<(f64, f64)>) {
        if !on() {
            return;
        }
        static TICKS_PER_MS: std::sync::OnceLock<Option<f64>> = std::sync::OnceLock::new();
        let Some(ticks_per_ms) = *TICKS_PER_MS.get_or_init(|| {
            let host = super::super::host()?;
            // SAFETY: a plain query of the queue.
            unsafe { host.queue.GetTimestampFrequency() }.ok().map(|f| f as f64 / 1000.0)
        }) else {
            return;
        };
        let mut sums = Sums::default();
        with(|_, s| sums = std::mem::take(s));
        tracing::info!("{}", sums.text(frames, ticks_per_ms, spans));
        if fine() {
            let names = PIPELINES.lock().unwrap_or_else(|e| e.into_inner());
            tracing::info!("{}", sums.fine_text(frames, ticks_per_ms, &names.0));
            tracing::info!("{}", sums.queue_text(frames, ticks_per_ms, &names.0));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{CAP, INDIRECT, Kind, Queue, Segments, Sums};

        #[test]
        fn dispatches_are_stamped_alone_with_what_lies_between() {
            let mut s = Segments::default();
            // List head, then a dispatch of pipeline 1.
            assert_eq!(s.mark_as(Kind::Compute, 1, true, 0), (Some(0), 5));
            // A title wait, then another of 1: a segment of its own.
            s.since = 1;
            assert_eq!(s.mark_as(Kind::Compute, 1, true, 0), (Some(1), 1));
            // Back to back, of pipeline 2.
            assert_eq!(s.mark_as(Kind::Compute, 2, true, 0), (Some(2), 0));
            // Two marks of one pass of ours are one segment; another pass is another.
            assert_eq!(s.mark_as(Kind::Ours, 1, false, 0), (Some(3), 0));
            assert_eq!(s.mark_as(Kind::Ours, 1, false, 0), (None, 3));
            assert_eq!(s.mark_as(Kind::Ours, 2, false, 0).0, Some(4));
            // After a pass of ours, the transition is that pass's.
            s.since = 2;
            assert_eq!(s.mark_as(Kind::Compute, 1, true, 0), (Some(5), 3));
            let mut sums = Sums::default();
            s.add(&[0, 10, 30, 60, 100, 150, 210], false, None, &mut sums);
            assert_eq!((sums.pipes[&1].ticks, sums.pipes[&1].segments), (10 + 20 + 60, 3));
            assert_eq!(sums.pipes[&2].ticks, 30);
            // Ended by a title wait, by nothing, by a pass of ours, by the close.
            assert_eq!(sums.ends[1], (10, 1));
            assert_eq!(sums.ends[0], (20, 1));
            assert_eq!(sums.ends[3], (30, 1));
            assert_eq!(sums.ends[5], (60, 1));
            assert_eq!(sums.ends[2], (0, 0), "the pass's end is no compute segment's");
            assert_eq!((sums.passes[1], sums.passes[2]), ((40, 1, 0), (50, 1, 0)));
            sums.pipes.get_mut(&1).unwrap().dispatches = 6;
            sums.before[1] = 2;
            let names = [("aa".to_owned(), "one".to_owned()), ("bb".to_owned(), "two".to_owned())];
            let text = sums.fine_text(2.0, 10.0, &names);
            assert!(text.starts_with("title compute by pipeline per frame; aa one 4.50 ms in 2 segments, 3 dispatches"), "{text}");
            assert!(text.contains("; bb two 1.50 ms"), "{text}");
            assert!(text.contains("dispatches after nothing 0, a title wait 1,"), "{text}");
            assert!(text.contains("ended by nothing 1.00 ms in 0, a title wait 0.50 ms"), "{text}");
            assert!(text.contains("our other passes other 0.00 ms in 0 segments, 0 marks, clamp 2.00 ms"), "{text}");
        }

        /// Lists by the title's queue: runs of compute end at a draw and at
        /// the list's edge, not at a pass of ours; dispatches by width.
        #[test]
        fn lists_are_split_by_the_titles_queue() {
            let mut s = Segments::default();
            s.mark_as(Kind::Compute, 1, true, 4096); // wide
            s.mark_as(Kind::Ours, 1, false, 0);
            s.mark_as(Kind::Compute, 2, true, 256); // narrow
            s.mark_as(Kind::Colour, 0, false, 0);
            s.mark_as(Kind::Compute, 2, true, INDIRECT);
            let mut sums = Sums::default();
            s.add(&[0, 10, 15, 35, 45, 85], false, Some(1), &mut sums);
            s.add(&[0, 1, 2, 3, 4, 5, 6], false, None, &mut sums);
            let q = &sums.queues[1];
            assert_eq!((q.lists, q.spanned, q.dispatches), (1, 85, 3));
            assert_eq!(q.wide, [(20, 1), (10, 1), (40, 1)]);
            assert_eq!(q.runs, (2, 3, 70), "10 + 20 before the draw, 40 after");
            assert_eq!(q.long, (0, 0, 0));
            assert_eq!(q.pipes[&2], 60);
            assert_eq!(sums.queues[0], Queue::default(), "not a title queue: nothing");
            let names = [("aa".to_owned(), "one".to_owned()), ("bb".to_owned(), "two".to_owned())];
            let text = sums.queue_text(1.0, 1.0, &names);
            assert!(text.starts_with("the card's work by the title's queue per frame: direct queue 0.0 lists"), "{text}");
            assert!(
                text.contains("compute queues 1.0 lists, 85.00 ms: title compute 70.00 ms in 3 segments, 3 dispatches; draws 10.00 ms; our passes 5.00 ms"),
                "{text}"
            );
            assert!(text.contains("compute runs with no draw between 2.0, 70.00 ms, 1.5 dispatches a run"), "{text}");
            assert!(text.contains("more than 256 groups 10.00 ms in 1, of 256 or fewer 20.00 ms in 1, indirect 40.00 ms in 1"), "{text}");
            assert!(text.ends_with("top pipelines bb 60.00 ms, aa 10.00 ms"), "{text}");
        }

        #[test]
        fn adjacent_marks_of_one_kind_are_one_segment() {
            let mut s = Segments::default();
            assert_eq!(s.end(), None);
            assert_eq!(s.mark(Kind::Upload), Some(0));
            assert_eq!(s.mark(Kind::Upload), None);
            assert_eq!(s.mark(Kind::Colour), Some(1));
            assert_eq!(s.mark(Kind::Colour), None);
            assert_eq!(s.mark(Kind::Upload), Some(2));
            assert_eq!(s.end(), Some(3));
        }

        #[test]
        fn past_the_cap_the_rest_of_the_list_is_one_segment() {
            let mut s = Segments::default();
            let kinds = [Kind::Depth, Kind::Ours];
            let stamped = (0..2 * CAP).filter(|&i| s.mark(kinds[i as usize % 2]).is_some()).count() as u32;
            // The closing stamp keeps the last place.
            assert_eq!(stamped, CAP - 1);
            assert_eq!(s.kinds.last(), Some(&Kind::Over));
            assert_eq!(s.kinds[CAP as usize - 3], Kind::Ours);
            assert_eq!(s.end(), Some(CAP - 1));
        }

        #[test]
        fn segments_add_up_to_the_list_span() {
            let mut s = Segments::default();
            s.mark(Kind::Upload);
            s.mark(Kind::Colour);
            s.mark(Kind::Upload);
            let mut sums = Sums::default();
            s.add(&[100, 130, 190, 200], false, None, &mut sums);
            s.add(&[1000, 1010, 1010, 1050], true, None, &mut sums);
            assert_eq!(sums.ticks[0][Kind::Upload as usize], 40);
            assert_eq!(sums.ticks[0][Kind::Colour as usize], 60);
            assert_eq!(sums.ticks[1][Kind::Upload as usize], 50);
            assert_eq!(sums.segments[Kind::Upload as usize], 4);
            assert_eq!((sums.lists, sums.spanned), ([1, 1], [100, 50]));
            let all: u64 = sums.ticks.iter().flatten().sum();
            assert_eq!(all, sums.spanned.iter().sum::<u64>());
            // Too few stamps, or nothing marked: nothing.
            s.add(&[1, 2], false, None, &mut sums);
            Segments::default().add(&[1, 2, 3], false, None, &mut sums);
            assert_eq!(sums.lists, [1, 1]);
            // A stamp before the one ahead of it counts as nothing.
            s.add(&[100, 90, 120, 130], false, None, &mut sums);
            assert_eq!(sums.backwards, 1);
            assert_eq!(sums.ticks[0][Kind::Upload as usize], 40 + 10);
        }

        #[test]
        fn the_line_is_per_frame_and_shows_the_coverage() {
            let mut sums = Sums::default();
            sums.spanned = [2_000, 400];
            sums.lists = [60, 6];
            sums.ticks[0][Kind::Colour as usize] = 1_500;
            sums.ticks[0][Kind::Upload as usize] = 500;
            sums.ticks[1][Kind::Upload as usize] = 400;
            sums.segments[Kind::Upload as usize] = 20;
            sums.items[Kind::Upload as usize] = 200;
            sums.bytes[Kind::Upload as usize] = 4_000_000;
            // 100 ticks a ms, 2 frames.
            let text = sums.text(2.0, 100.0, Some((12.5, 4.0)));
            assert!(text.contains("lists in submissions 10.0 ms of 12.5 ms (80%)"), "{text}");
            assert!(text.contains("lists sent alone 2.0 ms of 4.0 ms (50%)"), "{text}");
            assert!(text.contains("colour draws 7.50 ms in 0 segments"), "{text}");
            assert!(text.contains("our uploads 2.50 ms (+2.00 alone) in 10 segments, 100 marks, 2.0 MB"), "{text}");
            assert!(!text.contains("title compute"), "{text}");
            assert!(!sums.text(1.0, 100.0, None).contains(" of "), "no spans, no share");
        }
    }
}
