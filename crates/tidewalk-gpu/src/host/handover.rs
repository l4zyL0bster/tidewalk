//! A thread of its own for the tail of each submission sent ahead
//! (`TIDEWALK_SEND_THREAD=1`, with the relay): the copies in the card's
//! memory (`Host::card_before`, the placed copies), the wait for the heaps'
//! records, the sending of the lists and the signal behind them, and the
//! landed lists given back. The submitting thread goes on meanwhile with the
//! next submission's head (card steps, flights looked at, the asking).
//!
//! What keeps it sound:
//! - One tail at a time, in hand-over order: one thread sends, so the lists
//!   reach the queue in the title's order and fence values in send order.
//! - The flight joins the line at hand-over (`Host::send_late`), so the next
//!   submission, the relay's waits and the title's settles see it in the air;
//!   it cannot land before its signal, and its card plan is put into it
//!   before the lists go. The line's `target` moves only after the signal:
//!   the relay's fetch takes it for what is on the queue.
//! - The gate ([`wait_sent`]): before its refreshes, the next submission waits
//!   until this one is on the queue. Its refreshes write the CPU sides that
//!   `card_before` takes and the references `placed_copy` sets, its texture
//!   refreshes add slots `make_waiting` would make, and what it sends to the
//!   queue itself must go behind these lists.
//! - The narrow gate ([`narrow`], `TIDEWALK_SEND_GATE=narrow`): the next
//!   submission waits only until this one is past its take (what changed,
//!   the bytes taken out of the CPU sides, the placed copies). Its own lists
//!   go behind these anyway, sent by the one thread in order; the slots
//!   `make_waiting` makes early were already seen early by lists in the air.
//! - Every other submission (waited for, the present's copy) waits at its
//!   start until everything handed over is sent.

use super::{Declared, Host, Late, line, two_queues};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::ID3D12CommandList;

/// Whether the tails go to `tidewalk-send`: `TIDEWALK_SEND_THREAD=1`, and only
/// with the relay (without it a settle takes flights out of the line before
/// their card plan is in them, and the copy-back's fetch counts on the lock).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !crate::switch::on("TIDEWALK_SEND_THREAD") {
            return false;
        }
        if !super::relay() {
            tracing::warn!("TIDEWALK_SEND_THREAD=1 needs the relay (TIDEWALK_RELAY): each submission is sent by the submitting thread");
            return false;
        }
        tracing::info!(
            "each submission sent ahead is finished by a thread of its own, tidewalk-send, one at a time: the copies in the card's \
             memory, the wait for the heaps' records, the sending and the landed lists (TIDEWALK_SEND_THREAD=1)"
        );
        true
    })
}

/// Whether the gate waits only for the take of the one before
/// (`TIDEWALK_SEND_GATE=narrow`; unset: until it is sent).
fn narrow() -> bool {
    // (Named in `TIDEWALK_AB`: narrow in the phases it is on, unless the steps give tiles.)
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if let Some(on) = crate::ab_on!("TIDEWALK_SEND_GATE") {
        return on && !crate::tiles::wanted();
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !std::env::var_os("TIDEWALK_SEND_GATE").is_some_and(|v| v == "narrow") {
            return false;
        }
        // The lists' steps give tiles on the queue itself, which must go behind the lists before.
        if crate::tiles::wanted() {
            tracing::warn!("TIDEWALK_SEND_GATE=narrow is off with TIDEWALK_LEVELS_ON_DEMAND=1: the gate waits until the one before is sent");
            return false;
        }
        tracing::info!(
            "a submission handed over waits ahead of its refreshes only until the one before is past its take of the CPU sides, \
             not until it is sent (TIDEWALK_SEND_GATE=narrow)"
        );
        true
    })
}

/// What the submitting thread hands over: the submission as prepared.
pub(super) struct Tail {
    pub(super) number: u64,
    /// The value to signal on the host's fence behind it.
    pub(super) fence: u64,
    pub(super) lists: Vec<Option<ID3D12CommandList>>,
    pub(super) firsts: Vec<usize>,
    pub(super) parts: Vec<usize>,
    pub(super) declared: Vec<Declared>,
    pub(super) picked: crate::picked::Ranges,
    pub(super) placed: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, Vec<u8>)>,
    pub(super) heaps: crate::descriptor::SyncedHeaps,
    /// The slots its steps on the card fill (`TIDEWALK_SLOTS_HANDED`).
    pub(super) slots: Option<super::card_steps::Slots>,
    pub(super) probe: Option<two_queues::Probe>,
    /// Whether steps were taken off it to the card (`card_steps`).
    pub(super) steps: bool,
    pub(super) runs: usize,
    pub(super) flown: bool,
}

// SAFETY: D3D12 objects (free-threaded), host copies shared between threads
// already, a round number; nothing in it is touched by two threads at once.
unsafe impl Send for Tail {}

/// One slot between two threads, and how many were handed, sent and past
/// their take: the giver waits for room, so it is never more than one ahead.
struct Handover<T> {
    state: Mutex<(Option<T>, u64, u64, u64)>,
    moved: Condvar,
}

impl<T> Handover<T> {
    const fn new() -> Self {
        Handover {
            state: Mutex::new((None, 0, 0, 0)),
            moved: Condvar::new(),
        }
    }

    /// The job taken last is past its take of the CPU sides.
    fn taken(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).3 += 1;
        self.moved.notify_all();
    }

    /// Whether every job handed is past its take.
    fn all_taken(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.3 == state.1
    }

    fn wait_taken(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.3 < state.1 {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Puts `job` in the slot once it is free; whether it had to wait.
    fn give(&self, job: T) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let waited = state.0.is_some();
        while state.0.is_some() {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.0 = Some(job);
        state.1 += 1;
        drop(state);
        self.moved.notify_all();
        waited
    }

    /// The next job, once there is one; the slot is free again.
    fn take(&self) -> T {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(job) = state.0.take() {
                drop(state);
                self.moved.notify_all();
                return job;
            }
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The job taken last is on the queue.
    fn sent(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).2 += 1;
        self.moved.notify_all();
    }

    /// Whether every job handed is sent.
    fn all_sent(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.2 == state.1
    }

    fn wait_sent(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.2 < state.1 {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

static HANDOVER: Handover<Tail> = Handover::new();

/// Since the last frame line, nanoseconds: of `tidewalk-send`, the copies in
/// the card's memory, the wait for the heaps' records, the sending, the
/// landed lists; then the tails it sent (a count); of the submitting thread,
/// its waits at the gate, before a submission it sends itself, for room; at
/// the narrow gate; the waits at the gate and at the narrow gate (counts).
static STATS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
const CARD: usize = 0;
const HEAPS: usize = 1;
const SENDING: usize = 2;
const LANDING: usize = 3;
const SENT: usize = 4;
const GATE: usize = 5;
const DRAIN: usize = 6;
const ROOM: usize = 7;
const TAKE: usize = 8;
const GATE_WAITS: usize = 9;
const TAKE_WAITS: usize = 10;

fn add(at: usize, since: std::time::Instant) {
    STATS[at].fetch_add(since.elapsed().as_nanos() as u64, Relaxed);
}

/// Tails handed with slots that `tidewalk-send` has not written yet.
static SLOTS_LEFT: AtomicU64 = AtomicU64::new(0);

/// Whether a tail handed over still has slots to write ([`Tail::slots`]).
pub(super) fn slots_left() -> bool {
    SLOTS_LEFT.load(Relaxed) != 0
}

/// Hands `tail` to `tidewalk-send` (started at the first); its flight is in
/// the line already.
pub(super) fn give(host: &Host, tail: Tail) {
    static STARTED: OnceLock<bool> = OnceLock::new();
    let started = *STARTED.get_or_init(|| {
        let made = std::thread::Builder::new().name("tidewalk-send".into()).spawn(|| {
            crate::own_cpus::place_own_thread("tidewalk-send");
            serve()
        });
        if let Err(e) = &made {
            tracing::warn!(error = %e, "no thread tidewalk-send: the submitting thread sends each submission itself");
        }
        made.is_ok()
    });
    if tail.slots.is_some() {
        SLOTS_LEFT.fetch_add(1, Relaxed);
    }
    #[cfg(feature = "diagnostics")]
    super::between::handed(tail.fence);
    let waiting = std::time::Instant::now();
    let room = crate::timeline::span("send: waiting for room to hand over");
    let waited = HANDOVER.give(tail);
    room.end();
    if waited {
        add(ROOM, waiting);
    }
    if !started {
        send(host, HANDOVER.take());
    }
}

/// `at`: [`GATE`] or [`TAKE`] ahead of a handed submission's refreshes,
/// [`DRAIN`] ahead of one the caller sends itself. Waits with `until` unless
/// `done`; whether it waited.
fn wait(at: usize, name: &'static str, done: fn() -> bool, until: fn()) -> bool {
    if done() {
        return false;
    }
    let was_working = super::working(false);
    let waiting = std::time::Instant::now();
    let _clock = super::parts::Clock::start(super::parts::SEND_WAIT);
    let _span = crate::timeline::span(name);
    until();
    add(at, waiting);
    super::working(was_working);
    true
}

/// The gate, ahead of a handed submission's refreshes: until everything
/// handed is sent, or with [`narrow`] past its take.
pub(super) fn gate() {
    let waited = if narrow() {
        wait(TAKE, "send: waiting for the take of the one before", || HANDOVER.all_taken(), || HANDOVER.wait_taken())
            .then_some(TAKE_WAITS)
    } else {
        wait(GATE, "send: waiting for the one before to be sent", || HANDOVER.all_sent(), || HANDOVER.wait_sent())
            .then_some(GATE_WAITS)
    };
    if let Some(at) = waited {
        STATS[at].fetch_add(1, Relaxed);
    }
}

/// Ahead of a submission the caller sends itself, under the submission lock.
pub(super) fn drain() {
    wait(DRAIN, "send: waiting for everything handed over to be sent", || HANDOVER.all_sent(), || HANDOVER.wait_sent());
}

/// `tidewalk-send`: the tails, in the order given.
///
/// shortcut: never joined, like `tidewalk-relay` it lives as long as the
/// process; every end point (`drop_presenter`, a waited submission) waits for
/// what was handed over first. Join it if the host ever shuts down mid-run.
fn serve() {
    crate::cores::keep_on_fast_cores("tidewalk-send");
    let Some(host) = super::host() else {
        return;
    };
    loop {
        let tail = {
            let _idle = crate::timeline::span("send: waiting for work");
            HANDOVER.take()
        };
        send(host, tail);
    }
}

/// The tail of `Host::submit` for a submission sent ahead, as it ran there.
fn send(host: &Host, tail: Tail) {
    let Tail {
        number,
        fence,
        mut lists,
        #[cfg_attr(not(feature = "diagnostics"), allow(unused_mut))]
        mut firsts,
        parts,
        declared,
        picked,
        placed,
        heaps,
        slots,
        probe,
        steps,
        runs,
        flown,
    } = tail;
    crate::delay::once_per_frame(crate::delay::Place::Send);
    let began = std::time::Instant::now();
    let mut stage = crate::timeline::span("send: copies in the card's memory");
    let mut placed = Some(placed);
    // Once: the placed copies, then the next submission may refresh.
    let mut take_done = || {
        if let Some(placed) = placed.take() {
            // The sends are taken: from here on the references hold what the
            // copies in the lists put.
            for (shadow, at, bytes) in placed {
                shadow.placed_copy(at, &bytes);
            }
            HANDOVER.taken();
        }
    };
    let early = narrow();
    let card = host.card_before(&declared, &picked, flown, &mut || {
        if early {
            take_done();
        }
    });
    take_done();
    if let Some(probe) = probe {
        let finished = super::FINISHED.load(std::sync::atomic::Ordering::Acquire);
        two_queues::place(probe, number, card.is_some(), steps, runs, finished);
    }
    if let Some(check) = card.as_ref().and_then(|c| c.check.clone()) {
        lists.push(Some(check));
    }
    add(CARD, began);
    stage.next("send: waiting for the heaps' records");
    let heaps_began = std::time::Instant::now();
    drop(heaps);
    if crate::heap_marks::on() {
        crate::heap_marks::heaps_waited(heaps_began.elapsed().as_nanos() as u64);
    }
    // The slots that waited for a texture's host copy, before the lists
    // that may read them run.
    crate::descriptor::make_waiting();
    // The slots its steps on the card fill, after the records, as the
    // off-line sender does (`Host::send_published`); counted with the heaps.
    if let Some(slots) = slots {
        stage.next("send: the slots steps on the card fill");
        slots.write();
        SLOTS_LEFT.fetch_sub(1, Relaxed);
    }
    add(HEAPS, heaps_began);
    stage.next("send: sending");
    let sending_began = std::time::Instant::now();
    #[cfg(feature = "timeline")]
    let stamp = super::stamps::take();
    #[cfg(feature = "timeline")]
    if let Some((ahead, behind)) = stamp.and_then(super::stamps::lists) {
        lists.insert(0, Some(ahead));
        lists.push(Some(behind));
        firsts.iter_mut().for_each(|first| *first += 1);
    }
    #[cfg(feature = "timeline")]
    let sending = crate::timeline::ticks();
    #[cfg(feature = "diagnostics")]
    if let Some([front, behind]) = host.span_lists(fence) {
        lists.insert(0, Some(front));
        lists.push(Some(behind));
        firsts.iter_mut().for_each(|first| *first += 1);
    }
    // The plan goes into the flight before anything can land it: nothing
    // lands before the signal below.
    {
        let mut line = line();
        let flight = line.line.iter_mut().find_map(|l| match l {
            Late::Run(f) if f.number == number => Some(f),
            _ => None,
        });
        match flight {
            Some(flight) => flight.card = card,
            None => super::fail(format_args!("submission {number} was not in the line when it was sent (TIDEWALK_SEND_THREAD=1)")),
        }
    }
    // `TIDEWALK_DELAY=card:<us>`: ahead of the frame's first lists, on their queue.
    crate::delay::card(&host.device, &host.queue);
    // `TIDEWALK_DELAY=send-each:<us>`: before each submission's lists go.
    crate::delay::spin(crate::delay::Place::SendEach);
    let cuts: Vec<usize> = parts.iter().filter_map(|&n| firsts.get(n).copied()).collect();
    // SAFETY: closed lists; the fence is ours, and its values are given in
    // hand-over order, which is the order they are signalled in.
    let signalled = unsafe {
        let mut from = 0;
        for to in cuts.into_iter().chain([lists.len()]) {
            super::before_send(&host.queue);
            host.queue.ExecuteCommandLists(&lists[from..to]);
            from = to;
        }
        host.queue.Signal(&host.fence, fence)
    };
    super::awake::sent(&host.device);
    #[cfg(feature = "timeline")]
    crate::timeline::sent(sending, fence, stamp, two_queues::title_kind() == Some(two_queues::COMPUTE));
    #[cfg(feature = "diagnostics")]
    super::between::sent(fence);
    host.card_sent();
    if let Err(e) = signalled {
        super::fail(format_args!("a submission sent ahead could not be followed by a signal ({e})"));
    }
    // What the relay's fetch takes for on the queue.
    {
        let mut line = line();
        line.target = fence;
        super::tell_early(&mut line);
    }
    HANDOVER.sent();
    add(SENDING, sending_began);
    STATS[SENT].fetch_add(1, Relaxed);
    stage.next("send: landed lists reset and given back");
    let landing = std::time::Instant::now();
    super::land();
    add(LANDING, landing);
}

/// For the frame line, with [`on`]: `tidewalk-send`'s work and the submitting
/// thread's waits for it, per frame.
pub(super) fn frame_line(frames: f64) {
    if !on() {
        return;
    }
    let s: [f64; 11] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed) as f64);
    let ms = |i: usize| s[i] / 1e6 / frames;
    tracing::info!(
        "the sending thread per frame (TIDEWALK_SEND_THREAD=1): {:.1} ms in {:.1} submissions: {:.1} copies in the card's memory, \
         {:.1} waiting for the heaps' records, {:.1} sending the lists, {:.1} landed lists reset and given back (none of it in the \
         submitting thread's lines); the submitting thread waited {:.1} ms in {:.1} submissions for the one before to be sent, \
         ahead of their refreshes, {:.1} ms in {:.1} for the take of the one before (TIDEWALK_SEND_GATE=narrow), {:.1} ms for \
         everything handed over to be sent, ahead of submissions it sends itself (inside its wait for the submission lock), {:.1} \
         ms for room to hand over",
        ms(CARD) + ms(HEAPS) + ms(SENDING) + ms(LANDING),
        s[SENT] / frames,
        ms(CARD),
        ms(HEAPS),
        ms(SENDING),
        ms(LANDING),
        ms(GATE),
        s[GATE_WAITS] / frames,
        ms(TAKE),
        s[TAKE_WAITS] / frames,
        ms(DRAIN),
        ms(ROOM),
    );
}

#[cfg(test)]
mod tests {
    use super::Handover;
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

    /// Jobs come out in the order given, the giver is never more than one
    /// ahead, and past the gate everything given before is sent.
    #[test]
    fn handed_jobs_are_sent_in_order_one_at_a_time() {
        static SLOT: Handover<u64> = Handover::new();
        static DONE: AtomicU64 = AtomicU64::new(0);
        const N: u64 = 2000;
        let sender = std::thread::spawn(|| {
            for want in 1..=N {
                let got = SLOT.take();
                assert_eq!(got, want, "out of order");
                if want % 7 == 0 {
                    std::thread::yield_now();
                }
                DONE.store(got, SeqCst);
                SLOT.sent();
            }
        });
        for i in 1..=N {
            // The gate: the one before is sent.
            SLOT.wait_sent();
            assert_eq!(DONE.load(SeqCst), i - 1, "past the gate before the one before was sent");
            let state = SLOT.state.lock().unwrap();
            assert!(state.1 - state.2 <= 1, "more than one ahead");
            drop(state);
            SLOT.give(i);
        }
        sender.join().unwrap();
        SLOT.wait_sent();
        assert_eq!(DONE.load(SeqCst), N);
    }

    /// The narrow gate opens at the take, before the job is sent; the whole
    /// gate only once it is sent.
    #[test]
    fn the_narrow_gate_opens_at_the_take() {
        static SLOT: Handover<u64> = Handover::new();
        static SENT: AtomicU64 = AtomicU64::new(0);
        SLOT.give(1);
        let sender = std::thread::spawn(|| {
            assert_eq!(SLOT.take(), 1);
            SLOT.taken();
            std::thread::sleep(std::time::Duration::from_millis(100));
            SENT.store(1, SeqCst);
            SLOT.sent();
        });
        SLOT.wait_taken();
        assert!(SLOT.all_taken());
        assert_eq!(SENT.load(SeqCst), 0, "the narrow gate waited for the send");
        SLOT.wait_sent();
        assert_eq!(SENT.load(SeqCst), 1, "past the whole gate before the send");
        sender.join().unwrap();
    }

    /// With the slot full, the giver waits until the job is taken.
    #[test]
    fn a_full_slot_holds_the_giver() {
        static SLOT: Handover<u64> = Handover::new();
        assert!(!SLOT.give(1));
        let giver = std::thread::spawn(|| SLOT.give(2));
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(SLOT.state.lock().unwrap().1, 1, "given into a full slot");
        assert_eq!(SLOT.take(), 1);
        assert!(giver.join().unwrap(), "the second did not wait");
        assert_eq!(SLOT.take(), 2);
    }
}
