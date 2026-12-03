//! New memory for the lists, made ahead off their threads (`TIDEWALK_RESIDENT_AHEAD=1`; off
//! by default: each is made when a list asks, as before).
//!
//! Ported from Darner 70ad47f92def (trustno1-coder), GPL-3.0-or-later, CREDITS.md#p124.
//!
//! The threads that record the title's lists make new memory whenever their pools have none
//! left: a scratch chunk ([`take_chunk_kind`]: 256 KiB for a list's first, 4 MiB after) and a
//! card buffer of 64 KiB ([`uav_pool::take_uav`]: the card's budget, the batched clamps'
//! arguments, bytes between copies). Each such allocation waits on the thread that asked
//! until the system has made it resident ([`resident`]) and, for the card's memory, mapped it
//! ([`mapped`]). With the PC's memory short or the card near its budget the system pages
//! first: on an RTX 5080 with 31 GB of RAM a 240 s walk counted 31,000 waits for residency
//! (10.6 s, the longest 583 ms) and 27,400 for mappings (3.6 s), on those threads (the
//! measurement of CREDITS.md#p124). The waits themselves stay: without them the device was lost
//! (`TIDEWALK_WAIT_RESIDENT=0`).
//!
//! So they are moved. A thread of low priority keeps a few of each kind made, resident and
//! mapped, and a list whose pool is empty takes one of those before it makes its own. How
//! many: as many as the lists took in the busiest second of the last eight, within a few MiB
//! a kind ([`Lane::target`]); a kind no list asked for keeps none. What a list takes from
//! here is what it would have made then: new, zeroed, its memory there. Nothing is named by a
//! list or a descriptor before its wait is over; only the thread that waits changes.
//!
//! With the PC's commit nearly gone (`crate::residency::critical_commit`) the chunks, which
//! are the PC's memory, are let go and none are made. The waits of this thread are counted
//! here, not in the lines of [`resident`] and [`mapped`], which keep counting the others.
//!
//! Chunks in the card's memory (`TIDEWALK_SCRATCH_CARD=1`) are never made here: a list that
//! asks for one goes its own way as before. A 64 KiB card buffer is taken from
//! `TIDEWALK_BUFFERS_AHEAD`'s store ([`crate::ahead::card_if_ready`]) first and from here only
//! when that store has none, so the two never hold buffers for the same ask.

use std::sync::atomic::{AtomicBool, AtomicU64};
use std::thread::Thread;

use super::*;

/// The name of the thread that makes them.
const THREAD: &str = "tidewalk-resident-ahead";

/// How many windows of asking a lane remembers.
const WINDOWS: usize = 8;

/// A window of asking.
const WINDOW: Duration = Duration::from_secs(1);

/// How long the thread sleeps when nothing is short (a take wakes it at once).
const IDLE: Duration = Duration::from_millis(50);

/// After a failed allocation, how long a lane waits before it tries again.
const RETRY: Duration = Duration::from_millis(250);

/// How often the line is written, when anything happened (as the placement ledger and the
/// memory report).
const SAY_EVERY: Duration = Duration::from_secs(5);

/// What a lane keeps made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// A list's scratch chunk in upload memory, write-back where [`scratch_wb`] says so.
    Scratch,
    /// A list's scratch chunk in shared memory ([`Scratch::shared`]).
    Shared,
    /// A card buffer of [`uav_pool`]'s smallest bucket.
    Card,
}

/// The lanes: what, of what size, and the most bytes kept ready.
const LANES: [(Kind, u64, u64); 5] = [
    (Kind::Scratch, SCRATCH_FIRST, 4 << 20),
    (Kind::Scratch, SCRATCH_CHUNK, 32 << 20),
    (Kind::Shared, SCRATCH_FIRST, 4 << 20),
    (Kind::Shared, SCRATCH_CHUNK, 32 << 20),
    (Kind::Card, crate::ahead::SIZE, 4 << 20),
];

/// Things of one size made ahead, and how many the lists asked for lately.
pub(super) struct Lane<T> {
    size: u64,
    /// The most kept ready.
    most: usize,
    /// Ready, the one made last at the end.
    ready: Vec<T>,
    /// Asked for in this window.
    asked: u32,
    /// Asked for in each of the last windows.
    windows: [u32; WINDOWS],
    at: usize,
}

impl<T> Lane<T> {
    /// A lane of things of `size` bytes, keeping at most `most_bytes` of them.
    pub(super) const fn new(size: u64, most_bytes: u64) -> Self {
        Lane {
            size,
            most: (most_bytes / size) as usize,
            ready: Vec::new(),
            asked: 0,
            windows: [0; WINDOWS],
            at: 0,
        }
    }

    /// A list asks: the one made last, if any is ready. Counted either way.
    pub(super) fn take(&mut self) -> Option<T> {
        self.asked = self.asked.saturating_add(1);
        self.ready.pop()
    }

    /// The window is over.
    pub(super) fn tick(&mut self) {
        self.windows[self.at] = self.asked;
        self.at = (self.at + 1) % WINDOWS;
        self.asked = 0;
    }

    /// How many to keep ready: the most asked for in one window lately (this one counts as
    /// it goes), at most [`Lane::most`]. None for a lane no one asked of in that time.
    pub(super) fn target(&self) -> usize {
        let busiest = self.windows.iter().copied().max().unwrap_or(0).max(self.asked);
        (busiest as usize).min(self.most)
    }

    /// How many more to make now.
    pub(super) fn short(&self) -> usize {
        self.target().saturating_sub(self.ready.len())
    }

    /// Keeps `thing`, made ahead, unless the lane already holds its target (asking fell while
    /// it was made): then it comes back.
    pub(super) fn give(&mut self, thing: T) -> Option<T> {
        if self.ready.len() >= self.target() {
            return Some(thing);
        }
        self.ready.push(thing);
        None
    }

    /// The ready ones past the target, the oldest first, to be let go.
    pub(super) fn over(&mut self) -> Vec<T> {
        let past = self.ready.len().saturating_sub(self.target());
        self.ready.drain(..past).collect()
    }

    /// Every ready one, to be let go.
    pub(super) fn all(&mut self) -> Vec<T> {
        std::mem::take(&mut self.ready)
    }

    /// Bytes ready.
    pub(super) fn bytes(&self) -> u64 {
        self.ready.len() as u64 * self.size
    }
}

/// Whether lists take new memory made ahead (`TIDEWALK_RESIDENT_AHEAD=1`). (Off in unit tests:
/// a test makes them with [`step`] on its own thread.)
fn on() -> bool {
    if cfg!(test) {
        return false;
    }
    crate::asked_for!("TIDEWALK_RESIDENT_AHEAD")
}

/// The lanes of chunks (the PC's memory), by [`LANES`]' order.
static CHUNKS: Mutex<[Lane<Chunk>; 4]> = Mutex::new([
    Lane::new(LANES[0].1, LANES[0].2),
    Lane::new(LANES[1].1, LANES[1].2),
    Lane::new(LANES[2].1, LANES[2].2),
    Lane::new(LANES[3].1, LANES[3].2),
]);

/// The lane of card buffers ([`LANES`]' last).
static CARDS: Mutex<Lane<ID3D12Resource>> = Mutex::new(Lane::new(LANES[4].1, LANES[4].2));

/// The thread that makes them, once started.
static FILLER: OnceLock<Thread> = OnceLock::new();

/// Whether any list ever asked of the lanes (only then can they hold anything): with the
/// switch off, [`let_go_chunks`] takes no lock.
static USED: AtomicBool = AtomicBool::new(false);

/// Counts, for the line: chunks and card buffers taken from here, chunks and card buffers
/// lists made themselves as none was ready (their microseconds, the longest), made here (and
/// their microseconds, the longest), let go unused, the waits of this thread for residency
/// and mappings (times, microseconds).
static COUNTS: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];
mod at {
    pub(super) const TAKEN_CHUNKS: usize = 0;
    pub(super) const TAKEN_CARDS: usize = 1;
    pub(super) const OWN_CHUNKS: usize = 2;
    pub(super) const OWN_CARDS: usize = 3;
    pub(super) const OWN_US: usize = 4;
    pub(super) const OWN_LONGEST: usize = 5;
    pub(super) const MADE: usize = 6;
    pub(super) const MADE_US: usize = 7;
    pub(super) const MADE_LONGEST: usize = 8;
    pub(super) const LET_GO: usize = 9;
    pub(super) const RESIDENT: usize = 10;
    pub(super) const RESIDENT_US: usize = 11;
    pub(super) const MAPPED: usize = 12;
    pub(super) const MAPPED_US: usize = 13;
}

thread_local! {
    /// Whether this thread is the one that makes them.
    static FILLING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A wait for residency (`mapped`: for a mapping) that began at `started`, if it was this
/// module's thread's: counted here, and `true` (the caller counts nothing). Always `false`
/// with the switch off: the thread is never started.
pub(super) fn own_wait(mapped: bool, started: Instant) -> bool {
    if !FILLING.get() {
        return false;
    }
    let us = started.elapsed().as_micros() as u64;
    let (n, t) = if mapped { (at::MAPPED, at::MAPPED_US) } else { (at::RESIDENT, at::RESIDENT_US) };
    COUNTS[n].fetch_add(1, Ordering::Relaxed);
    COUNTS[t].fetch_add(us, Ordering::Relaxed);
    true
}

/// The lane of a scratch chunk a list asks for: `size` bytes, write-back with `wb`, in shared
/// memory with `shared`. `None` where none is made ahead: off, another size, or not the kind
/// the lane makes (an upload that asks for write-combined memory where scratch is write-back).
pub(super) fn chunk_lane(host: &Host, size: u64, wb: bool, shared: bool) -> Option<usize> {
    if !on() {
        return None;
    }
    let kind = if shared {
        Kind::Shared
    } else if wb == scratch_wb(host) {
        Kind::Scratch
    } else {
        return None;
    };
    LANES.iter().position(|&(k, s, _)| k == kind && s == size)
}

/// A chunk of lane `lane` ([`chunk_lane`]), if one is ready. The ask is counted, and the
/// thread that makes them started and woken.
pub(super) fn take_chunk(lane: usize) -> Option<Chunk> {
    USED.store(true, Ordering::Relaxed);
    let taken = CHUNKS.lock().unwrap_or_else(|e| e.into_inner())[lane].take();
    asked(taken.is_some(), at::TAKEN_CHUNKS);
    taken
}

/// Whether a card buffer of `size` bytes is made ahead.
pub(super) fn card_lane(size: u64) -> bool {
    on() && size == LANES[4].1
}

/// A card buffer of the 64 KiB bucket, if one is ready ([`card_lane`]). As [`take_chunk`].
pub(super) fn take_card() -> Option<ID3D12Resource> {
    USED.store(true, Ordering::Relaxed);
    let taken = CARDS.lock().unwrap_or_else(|e| e.into_inner()).take();
    asked(taken.is_some(), at::TAKEN_CARDS);
    taken
}

fn asked(taken: bool, count: usize) {
    if taken {
        COUNTS[count].fetch_add(1, Ordering::Relaxed);
    }
    start();
    if let Some(filler) = FILLER.get() {
        filler.unpark();
    }
}

/// A list found none ready and made its own (`card`: a card buffer, else a chunk), from
/// `started` until now.
pub(super) fn made_by_list(started: Instant, card: bool) {
    let us = started.elapsed().as_micros() as u64;
    COUNTS[if card { at::OWN_CARDS } else { at::OWN_CHUNKS }].fetch_add(1, Ordering::Relaxed);
    COUNTS[at::OWN_US].fetch_add(us, Ordering::Relaxed);
    COUNTS[at::OWN_LONGEST].fetch_max(us, Ordering::Relaxed);
}

/// Lets go of the chunks made ahead (the PC's memory): for callers that need it back now.
/// Their bytes. Nothing to do, and no lock taken, while no list ever asked of the lanes.
pub(super) fn let_go_chunks() -> u64 {
    if !USED.load(Ordering::Relaxed) {
        return 0;
    }
    let gone: Vec<Chunk> = {
        let mut lanes = CHUNKS.lock().unwrap_or_else(|e| e.into_inner());
        lanes.iter_mut().flat_map(Lane::all).collect()
    };
    let bytes = gone.iter().map(c_bytes).sum();
    COUNTS[at::LET_GO].fetch_add(gone.len() as u64, Ordering::Relaxed);
    // Released outside the lock.
    drop(gone);
    bytes
}

/// A chunk's bytes (its buffer's width).
fn c_bytes(chunk: &Chunk) -> u64 {
    // SAFETY: a live buffer.
    unsafe { chunk.buffer.GetDesc() }.Width
}

/// A new scratch chunk of `size` bytes in the PC's memory: shared memory with `shared`, else
/// upload memory, write-back if `wb` asks and the host gives it. What [`take_chunk_kind`]
/// makes for a list when the chunk does not go to the card's memory.
fn new_chunk(host: &Host, size: u64, wb: bool, shared: bool) -> Option<Chunk> {
    let (buffer, data, actual_wb) = if shared {
        let (b, d) = host.shared_buffer(size)?;
        (b, d, false)
    } else {
        host.upload_buffer_maybe_wb(size, wb)?
    };
    name(&buffer, || if shared { "list shared scratch made ahead" } else { "list scratch made ahead" }.into());
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    Some(Chunk {
        buffer,
        data: data as usize,
        gpu,
        wb: actual_wb,
        card: false,
    })
}

fn start() {
    // (Unit tests make them with [`step`] on their own thread.)
    if cfg!(test) {
        return;
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        match std::thread::Builder::new().name(THREAD.into()).spawn(|| {
            crate::own_cpus::place_own_thread(THREAD);
            fill()
        }) {
            Ok(handle) => {
                let _ = FILLER.set(handle.thread().clone());
            }
            Err(_) => tracing::warn!("no thread for new memory made ahead: lists make their own"),
        }
    });
}

fn fill() {
    crate::cores::keep_off_the_frames_cores(THREAD);
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        // SAFETY: this thread's own priority.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    }
    FILLING.set(true);
    let Some(host) = host() else { return };
    tracing::info!(
        "TIDEWALK_RESIDENT_AHEAD=1: new memory for lists made ahead on {THREAD}, at most {} and {} scratch chunks of \
         {} KiB and {} MiB in upload memory, as many in shared memory, and {} card buffers of {} KiB ({} MiB in all)",
        LANES[0].2 / LANES[0].1,
        LANES[1].2 / LANES[1].1,
        LANES[0].1 >> 10,
        LANES[1].1 >> 20,
        LANES[4].2 / LANES[4].1,
        LANES[4].1 >> 10,
        LANES.iter().map(|&(_, _, b)| b).sum::<u64>() >> 20,
    );
    let mut window = Instant::now();
    let mut said = Instant::now();
    let mut said_counts = [0u64; 14];
    let mut retry = [None::<Instant>; LANES.len()];
    loop {
        if window.elapsed() >= WINDOW {
            window = Instant::now();
            // A lost device makes nothing more: what is kept goes, and lists make their own
            // (and see the loss) as before.
            // SAFETY: a live device.
            if let Err(e) = unsafe { host.device.GetDeviceRemovedReason() } {
                tracing::warn!(error = %e, "the device is lost: no more new memory made ahead for lists");
                let _ = let_go_chunks();
                drop(CARDS.lock().unwrap_or_else(|e| e.into_inner()).all());
                return;
            }
            tick();
        }
        if !step(host, &mut retry) {
            std::thread::park_timeout(IDLE);
        }
        if said.elapsed() >= SAY_EVERY {
            said = Instant::now();
            let counts = COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed));
            if counts != said_counts {
                said_counts = counts;
                line(&counts);
            }
        }
    }
}

/// A window is over: every lane's, and what is ready past a lane's target goes.
fn tick() {
    let chunks: Vec<Chunk> = {
        let mut lanes = CHUNKS.lock().unwrap_or_else(|e| e.into_inner());
        lanes
            .iter_mut()
            .flat_map(|lane| {
                lane.tick();
                lane.over()
            })
            .collect()
    };
    let cards = {
        let mut lane = CARDS.lock().unwrap_or_else(|e| e.into_inner());
        lane.tick();
        lane.over()
    };
    COUNTS[at::LET_GO].fetch_add((chunks.len() + cards.len()) as u64, Ordering::Relaxed);
    drop((chunks, cards));
}

/// Makes one of each lane that is short (made outside the lanes' locks). Whether anything was
/// made.
fn step(host: &Host, retry: &mut [Option<Instant>; LANES.len()]) -> bool {
    let critical = crate::residency::critical_commit();
    if critical {
        let_go_chunks();
    }
    let mut made_any = false;
    for (i, &(kind, size, _)) in LANES.iter().enumerate() {
        if kind != Kind::Card && critical {
            continue;
        }
        let short = match kind {
            Kind::Card => CARDS.lock().unwrap_or_else(|e| e.into_inner()).short(),
            Kind::Scratch | Kind::Shared => CHUNKS.lock().unwrap_or_else(|e| e.into_inner())[i].short(),
        };
        if short == 0 || retry[i].is_some_and(|at| Instant::now() < at) {
            continue;
        }
        let started = Instant::now();
        // Kept, or back if asking fell while it was made (let go here, outside the lock).
        let kept = match kind {
            Kind::Card => host.uav_buffer_now(size).map(|card| {
                name(&card, || "a card buffer made ahead".into());
                let back = CARDS.lock().unwrap_or_else(|e| e.into_inner()).give(card);
                back.is_none()
            }),
            Kind::Scratch | Kind::Shared => {
                let wb = kind == Kind::Scratch && scratch_wb(host);
                new_chunk(host, size, wb, kind == Kind::Shared).map(|chunk| {
                    let back = CHUNKS.lock().unwrap_or_else(|e| e.into_inner())[i].give(chunk);
                    back.is_none()
                })
            }
        };
        retry[i] = kept.is_none().then(|| Instant::now() + RETRY);
        let Some(kept) = kept else { continue };
        let us = started.elapsed().as_micros() as u64;
        COUNTS[at::MADE].fetch_add(1, Ordering::Relaxed);
        COUNTS[at::MADE_US].fetch_add(us, Ordering::Relaxed);
        COUNTS[at::MADE_LONGEST].fetch_max(us, Ordering::Relaxed);
        if !kept {
            COUNTS[at::LET_GO].fetch_add(1, Ordering::Relaxed);
        }
        made_any = true;
    }
    made_any
}

fn line(counts: &[u64; 14]) {
    let ms = |i: usize| counts[i] as f64 / 1000.0;
    let (chunks, chunk_bytes) = {
        let lanes = CHUNKS.lock().unwrap_or_else(|e| e.into_inner());
        (lanes.iter().map(|l| l.ready.len()).sum::<usize>(), lanes.iter().map(Lane::bytes).sum::<u64>())
    };
    let cards = CARDS.lock().unwrap_or_else(|e| e.into_inner()).ready.len();
    let uav = uav_pool::UAV_SPARE_STATS.each_ref().map(|c| c.load(Ordering::Relaxed));
    tracing::info!(
        "new memory for lists made ahead (TIDEWALK_RESIDENT_AHEAD), since the start: taken from the reserve {} scratch \
         chunks and {} card buffers; made on the asking thread as none was ready {} scratch chunks and {} card buffers \
         ({:.1} ms, the longest {:.1} ms); made here {} ({:.1} ms, the longest {:.1} ms; waited for {} times resident, \
         {:.1} ms, and {} times mapped, {:.1} ms), {} let go unused; ready now {chunks} scratch chunks ({} MB) and {cards} \
         card buffers. The card's scratch pool: {} taken from it, {} not found there",
        counts[at::TAKEN_CHUNKS],
        counts[at::TAKEN_CARDS],
        counts[at::OWN_CHUNKS],
        counts[at::OWN_CARDS],
        ms(at::OWN_US),
        ms(at::OWN_LONGEST),
        counts[at::MADE],
        ms(at::MADE_US),
        ms(at::MADE_LONGEST),
        counts[at::RESIDENT],
        ms(at::RESIDENT_US),
        counts[at::MAPPED],
        ms(at::MAPPED_US),
        counts[at::LET_GO],
        chunk_bytes >> 20,
        uav[0],
        uav[1],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lane keeps as many ready as were asked for in the busiest window of the last eight,
    /// and none for a lane no one asked of.
    #[test]
    fn a_lane_keeps_what_the_busiest_recent_window_asked() {
        let mut lane: Lane<u32> = Lane::new(4 << 20, 32 << 20);
        assert_eq!((lane.target(), lane.short()), (0, 0));
        assert_eq!(lane.give(1), Some(1), "nothing is kept for a lane no one asked of");
        // Three asks, none ready: the target follows the window as it goes.
        for _ in 0..3 {
            assert_eq!(lane.take(), None);
        }
        assert_eq!((lane.target(), lane.short()), (3, 3));
        lane.tick();
        // A quiet window: the busy one is still remembered.
        assert_eq!(lane.target(), 3);
        for id in 10..13 {
            assert_eq!(lane.give(id), None);
        }
        assert_eq!((lane.short(), lane.bytes()), (0, 12 << 20));
        assert_eq!(lane.give(13), Some(13), "a full lane gives the new one back");
        // The one made last is taken first.
        assert_eq!(lane.take(), Some(12));
        assert_eq!(lane.short(), 1);
    }

    /// The busy window is forgotten after eight more, and what is ready past the target goes,
    /// the oldest first.
    #[test]
    fn a_lane_lets_go_past_its_target_once_asking_falls() {
        let mut lane: Lane<u32> = Lane::new(64 << 10, 4 << 20);
        for _ in 0..5 {
            lane.take();
        }
        lane.tick();
        for id in 0..5 {
            assert_eq!(lane.give(id), None);
        }
        // One ask a window from now on, each made good again.
        for k in 0..WINDOWS - 1 {
            assert_eq!(lane.take(), Some(if k == 0 { 4 } else { 9 }));
            lane.tick();
            assert_eq!(lane.target(), 5, "the busy window is still one of the last eight");
            assert!(lane.over().is_empty());
            assert_eq!(lane.give(9), None);
        }
        assert_eq!(lane.ready, vec![0, 1, 2, 3, 9]);
        // The eighth window after the busy one ends: one ask a window is all that is left.
        assert_eq!(lane.take(), Some(9));
        lane.tick();
        assert_eq!(lane.target(), 1);
        assert_eq!(lane.over(), vec![0, 1, 2]);
        assert_eq!(lane.ready, vec![3]);
        // A lane asked of no more keeps nothing.
        for _ in 0..WINDOWS {
            lane.tick();
        }
        assert_eq!(lane.target(), 0);
        assert_eq!(lane.over(), vec![3]);
    }

    /// A lane never keeps more than its bytes allow, however busy the windows.
    #[test]
    fn a_lane_keeps_no_more_than_its_bytes() {
        let mut lane: Lane<u32> = Lane::new(SCRATCH_CHUNK, 32 << 20);
        for _ in 0..1000 {
            lane.take();
        }
        assert_eq!((lane.target(), lane.short()), (8, 8));
        for id in 0..8 {
            assert_eq!(lane.give(id), None);
        }
        assert_eq!(lane.give(8), Some(8));
        assert_eq!(lane.bytes(), 32 << 20);
        assert_eq!(lane.all().len(), 8);
        assert_eq!(lane.short(), 8);
    }

    /// The lanes: the two sizes of a list's scratch chunk in each memory, and the card's
    /// smallest bucket, each within a few MiB; their sizes are what the pools ask for.
    #[test]
    fn the_lanes_are_the_sizes_lists_ask_for() {
        let sizes: Vec<(Kind, u64)> = LANES.iter().map(|&(k, s, _)| (k, s)).collect();
        assert_eq!(
            sizes,
            vec![
                (Kind::Scratch, 256 << 10),
                (Kind::Scratch, 4 << 20),
                (Kind::Shared, 256 << 10),
                (Kind::Shared, 4 << 20),
                (Kind::Card, 64 << 10),
            ]
        );
        assert_eq!(uav_pool::uav_bucket_size(crate::ahead::SIZE), LANES[4].1);
        let most: Vec<usize> = LANES.iter().map(|&(_, s, b)| Lane::<()>::new(s, b).most).collect();
        assert_eq!(most, vec![16, 8, 16, 8, 64]);
        assert!(LANES.iter().map(|&(_, _, b)| b).sum::<u64>() <= 80 << 20);
    }

    /// Off (as in every unit test), no lane serves a list.
    #[test]
    fn off_no_lane_serves() {
        assert!(!card_lane(crate::ahead::SIZE));
        if let Some(host) = host() {
            assert_eq!(chunk_lane(host, SCRATCH_CHUNK, scratch_wb(host), false), None);
        }
    }

    /// A card buffer and a first scratch chunk asked for with none ready: a step makes one
    /// of each, of the lane's size and resident (the card's mapped too), and the lanes give
    /// them out next. The other lanes, asked of by no one, make nothing.
    #[test]
    fn a_step_makes_what_was_asked_for_and_it_is_taken_next() {
        let Some(host) = host() else { return };
        if crate::residency::critical_commit() {
            // (No chunks are made then.)
            return;
        }
        // (Only this test asks of the lanes: every other one has the reserve off.)
        let _ = let_go_chunks();
        drop(CARDS.lock().unwrap_or_else(|e| e.into_inner()).all());
        let made = COUNTS[at::MADE].load(Ordering::Relaxed);
        assert!(take_card().is_none());
        assert!(take_chunk(0).is_none());
        let mut retry = [None; LANES.len()];
        assert!(step(host, &mut retry));
        assert_eq!(retry, [None; LANES.len()], "nothing failed");
        assert_eq!(COUNTS[at::MADE].load(Ordering::Relaxed) - made, 2);
        assert!(!step(host, &mut retry), "nothing is short any more");
        let card = take_card().expect("a card buffer made ahead");
        // SAFETY: a live buffer.
        let (desc, gpu) = unsafe { (card.GetDesc(), card.GetGPUVirtualAddress()) };
        assert_eq!((desc.Width, desc.Flags), (64 << 10, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
        assert_ne!(gpu, 0);
        let chunk = take_chunk(0).expect("a scratch chunk made ahead");
        // SAFETY: a live buffer.
        let (width, gpu) = unsafe { (chunk.buffer.GetDesc().Width, chunk.buffer.GetGPUVirtualAddress()) };
        assert_eq!((width, gpu), (SCRATCH_FIRST, chunk.gpu));
        assert_ne!(chunk.data, 0);
        assert!(!chunk.card, "made ahead in the PC's memory only");
        // Its mapping is the list's to write.
        // SAFETY: the chunk's own mapping of `SCRATCH_FIRST` bytes.
        unsafe { std::ptr::write_bytes(chunk.data as *mut u8, 0xA5, SCRATCH_FIRST as usize) };
        // Asked for twice in this window now, and none ready: two are short.
        assert_eq!(CARDS.lock().unwrap_or_else(|e| e.into_inner()).short(), 2);
        let _ = let_go_chunks();
        drop(CARDS.lock().unwrap_or_else(|e| e.into_inner()).all());
    }

    /// The waits of the thread that makes them are its own; any other thread's are not.
    #[test]
    fn only_the_filling_threads_waits_are_counted_here() {
        let before = COUNTS[at::RESIDENT].load(Ordering::Relaxed);
        assert!(!own_wait(false, Instant::now()));
        let counted = std::thread::spawn(|| {
            FILLING.set(true);
            own_wait(false, Instant::now()) && own_wait(true, Instant::now())
        })
        .join()
        .unwrap();
        assert!(counted);
        assert!(COUNTS[at::RESIDENT].load(Ordering::Relaxed) > before);
    }

    /// Takes and lists' own allocations are counted by kind, for the line.
    #[test]
    fn takes_and_own_allocations_are_counted_by_kind() {
        let count = |i: usize| COUNTS[i].load(Ordering::Relaxed);
        let (taken_chunks, taken_cards) = (count(at::TAKEN_CHUNKS), count(at::TAKEN_CARDS));
        let (own_chunks, own_cards) = (count(at::OWN_CHUNKS), count(at::OWN_CARDS));
        asked(false, at::TAKEN_CHUNKS);
        asked(true, at::TAKEN_CHUNKS);
        asked(true, at::TAKEN_CARDS);
        asked(true, at::TAKEN_CARDS);
        made_by_list(Instant::now(), false);
        made_by_list(Instant::now(), true);
        made_by_list(Instant::now(), true);
        assert_eq!(count(at::TAKEN_CHUNKS), taken_chunks + 1);
        assert_eq!(count(at::TAKEN_CARDS), taken_cards + 2);
        assert_eq!(count(at::OWN_CHUNKS), own_chunks + 1);
        assert_eq!(count(at::OWN_CARDS), own_cards + 2);
    }
}
