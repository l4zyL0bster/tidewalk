//! What is recorded, and when. Every event goes into one buffer made ahead:
//! a write takes a place in it (one atomic addition) and nothing else, so it
//! can be done anywhere, the handler of write faults included.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// What an event is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    /// A span of ours.
    Span,
    /// An instantaneous dependency observation; a is the correlation id.
    Point,
    /// A run of list calls: `a` calls, `b` ticks inside them.
    Calls,
    /// A wait on the object `a` (an address, or a handle's value); `b`: the
    /// value of the host's fence it stands for (0: none, [`COPY_QUEUE`]).
    Wait,
    /// The object `a` is signalled or released.
    Wake,
    /// A call of the kernel's that took long; `a` its bytes.
    Kernel,
    /// Lists went to the card: `a` the value signalled behind them, `b` the
    /// place of their timestamps plus one.
    Sent,
    /// A present came back: a frame ends.
    Frame,
    /// The title is told something: `b` is stored at `a` (a fence, or what
    /// a list writes when it has run).
    Told,
    /// The title asked a fence (`a`) for its value and got `b`, again and
    /// again from the beginning to the end.
    Poll,
    /// Where a thread of the title's was: `a` the instruction, the stack
    /// what on its stack may be return addresses.
    Sample,
    /// Pieces of work too many and too short to be spans, summed: `a` of
    /// them, `b` ticks together, done between `t0` and `t1` ([`summed`]).
    /// Not part of any chain or budget: what they sum lies in the spans.
    Sum,
}

/// The `b` of a wait for the card's copy queue.
pub(super) const COPY_QUEUE: u64 = u64::MAX;

#[derive(Clone, Copy, Debug)]
pub(super) struct Event {
    pub(super) t0: u64,
    pub(super) t1: u64,
    pub(super) a: u64,
    pub(super) b: u64,
    pub(super) name: &'static str,
    pub(super) thread: u32,
    /// Its place among the stacks, plus one (0: none).
    pub(super) stack: u32,
    pub(super) cpu: u16,
    pub(super) kind: Kind,
}

struct Slot {
    event: std::cell::UnsafeCell<std::mem::MaybeUninit<Event>>,
    written: AtomicBool,
}

/// Events kept by a timeline, and by a critical path (`TIDEWALK_CRITPATH`:
/// some hundred frames of some ten thousand events), and stacks.
const EVENTS: usize = 1 << 20;
const EVENTS_CRITPATH: usize = 1 << 24;
const STACKS: usize = 1 << 16;
/// A critical path's stacks: those of its long waits, to tell a lock's from a signal's.
const STACKS_CRITPATH: usize = 1 << 20;
/// Places for stacks ([`make_room`]).
static STACK_CAPACITY: AtomicUsize = AtomicUsize::new(0);
/// Return addresses of a stack.
pub(super) const DEPTH: usize = 14;

static ON: AtomicBool = AtomicBool::new(false);
static SLOTS: AtomicPtr<Slot> = AtomicPtr::new(std::ptr::null_mut());
static NEXT: AtomicUsize = AtomicUsize::new(0);
/// Places in the buffer ([`make_room`]).
static CAPACITY: AtomicUsize = AtomicUsize::new(0);
/// A thread takes places this many at a time, then fills them alone: the
/// threads do not meet on one counter for every event.
const CHUNK: usize = 256;
/// Bumped when a recording ends: the places threads still hold are void.
static GENERATION: AtomicUsize = AtomicUsize::new(0);
/// Events there was no room for.
static LOST: AtomicUsize = AtomicUsize::new(0);
static STACK: AtomicPtr<[usize; DEPTH]> = AtomicPtr::new(std::ptr::null_mut());
static NEXT_STACK: AtomicUsize = AtomicUsize::new(0);

/// [`ticks`] per second.
pub(super) fn frequency() -> u64 {
    static TICKS: OnceLock<u64> = OnceLock::new();
    *TICKS.get_or_init(|| {
        let mut ticks = 0;
        // SAFETY: a valid out pointer.
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut ticks) };
        ticks.max(1) as u64
    })
}

/// The performance counter: the clock the card's is calibrated against.
pub(crate) fn ticks() -> u64 {
    let mut ticks = 0;
    // SAFETY: a valid out pointer.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut ticks) };
    ticks as u64
}

pub(super) fn micros(ticks: u64) -> u64 {
    ticks.saturating_mul(1_000_000) / frequency()
}

/// Whether events are recorded now.
#[inline(always)]
pub(crate) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

pub(super) fn thread() -> u32 {
    thread_local!(static ID: Cell<u32> = const { Cell::new(0) });
    ID.with(|id| {
        if id.get() == 0 {
            // SAFETY: a plain query.
            id.set(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() });
        }
        id.get()
    })
}

/// Records an event of this thread.
pub(super) fn put(kind: Kind, name: &'static str, t: (u64, u64), a: u64, b: u64, stack: u32) {
    put_of(thread(), kind, name, t, a, b, stack);
}

/// Records an event of `thread`.
fn put_of(thread: u32, kind: Kind, name: &'static str, (t0, t1): (u64, u64), a: u64, b: u64, stack: u32) {
    // After `end`, a place would be one of the next recording's.
    if !on() {
        return;
    }
    let slots = SLOTS.load(Ordering::Acquire);
    if slots.is_null() {
        return;
    }
    thread_local! {
        /// This thread's places: of which recording, the next, the end.
        static MINE: Cell<(usize, usize, usize)> = const { Cell::new((usize::MAX, 0, 0)) };
    }
    let generation = GENERATION.load(Ordering::Relaxed);
    let capacity = CAPACITY.load(Ordering::Relaxed);
    let at = MINE.with(|mine| {
        let (at, now) = next_place(mine.get(), generation, capacity, || NEXT.fetch_add(CHUNK, Ordering::Relaxed));
        mine.set(now);
        at
    });
    let Some(at) = at else {
        LOST.fetch_add(1, Ordering::Relaxed);
        return;
    };
    // SAFETY: a plain query.
    let cpu = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessorNumber() } as u16;
    let event = Event { t0, t1, a, b, name, thread, stack, cpu, kind };
    // SAFETY: within the buffer, and this place was given to this call alone.
    unsafe {
        let slot = &*slots.add(at);
        (*slot.event.get()).write(event);
        slot.written.store(true, Ordering::Release);
    }
}

/// The place for a thread's next event, and what it holds after: `mine` is
/// what it held (recording, next, end), `take` hands out [`CHUNK`] places.
fn next_place(
    mine: (usize, usize, usize),
    generation: usize,
    capacity: usize,
    take: impl FnOnce() -> usize,
) -> (Option<usize>, (usize, usize, usize)) {
    let (of, next, end) = mine;
    if of == generation && next < end {
        return (Some(next), (of, next + 1, end));
    }
    let at = take();
    if at >= capacity {
        return (None, (generation, 0, 0));
    }
    (Some(at), (generation, at + 1, (at + CHUNK).min(capacity)))
}

/// The caller's stack: its place, plus one.
fn stack() -> u32 {
    if !on() {
        return 0;
    }
    let stacks = STACK.load(Ordering::Acquire);
    if stacks.is_null() {
        return 0;
    }
    let at = NEXT_STACK.fetch_add(1, Ordering::Relaxed);
    if at >= STACK_CAPACITY.load(Ordering::Relaxed) {
        return 0;
    }
    let mut frames = [0usize; DEPTH];
    // SAFETY: room for `DEPTH` return addresses; the place was given to this
    // call alone.
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(
            1,
            DEPTH as u32,
            frames.as_mut_ptr().cast(),
            std::ptr::null_mut(),
        );
        stacks.add(at).write(frames);
    }
    at as u32 + 1
}

/// Shorter spans of ours are not kept (microseconds).
const SHORTEST: u64 = 5;
/// The stack of a wait or a list call this long is kept (microseconds).
const DEEP: u64 = 50;

/// A span of ours: from where it is made until it is dropped.
pub struct Span {
    name: &'static str,
    /// When it began (0: nothing is recorded).
    began: u64,
}

/// A span named `name`.
#[inline(always)]
pub fn span(name: &'static str) -> Span {
    Span {
        name,
        began: if on() { ticks() } else { 0 },
    }
}

impl Span {
    /// The span ends here and another begins.
    #[inline(always)]
    pub fn next(&mut self, name: &'static str) {
        self.close();
        (self.name, self.began) = (name, if on() { ticks() } else { 0 });
    }

    /// The span ends here.
    #[inline(always)]
    pub fn end(self) {}

    fn close(&mut self) {
        let began = std::mem::take(&mut self.began);
        if began != 0 {
            let now = ticks();
            if micros(now - began) >= SHORTEST {
                put(Kind::Span, self.name, (began, now), 0, 0, 0);
            }
        }
    }
}

impl Drop for Span {
    #[inline(always)]
    fn drop(&mut self) {
        if self.began != 0 {
            self.close();
        }
    }
}

/// List calls closer than this (microseconds) are one event.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
const RUN_GAP: u64 = 10;

/// A list call of the title's that took `took` has returned.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn called(took: std::time::Duration) {
    if !on() {
        return;
    }
    let inside = (took.as_nanos() as u64).saturating_mul(frequency()) / 1_000_000_000;
    let t1 = ticks();
    let t0 = t1 - inside;
    thread_local! {
        /// The run under way: from, to, calls, ticks inside them.
        static RUN: Cell<(u64, u64, u64, u64)> = const { Cell::new((0, 0, 0, 0)) };
    }
    RUN.with(|run| {
        let (from, to, calls, sum) = run.get();
        if calls > 0 && micros(t0.saturating_sub(to)) < RUN_GAP {
            run.set((from, t1, calls + 1, sum + inside));
            return;
        }
        if calls > 0 {
            put(Kind::Calls, "list calls", (from, to), calls, sum, 0);
        }
        run.set((t0, t1, 1, inside));
    });
    if micros(inside) >= DEEP {
        put(Kind::Span, "a long list call", (t0, t1), 0, 0, stack());
    }
}

thread_local! {
    /// What the wait this thread makes now stands for ([`card_wait`]).
    static CARD: Cell<u64> = const { Cell::new(0) };
}

/// While it lives, this thread's waits are for the card.
pub(crate) struct CardWait(());

/// This thread's waits are for the card to reach `fence` (`None`: for its
/// copy queue) until what comes back is dropped.
pub(crate) fn card_wait(fence: Option<u64>) -> CardWait {
    CARD.with(|c| c.set(fence.unwrap_or(COPY_QUEUE)));
    CardWait(())
}

impl Drop for CardWait {
    fn drop(&mut self) {
        CARD.with(|c| c.set(0));
    }
}

/// This thread waited on `object` with `name` since `t0`.
pub(super) fn waited(name: &'static str, object: u64, t0: u64) {
    waited_until(name, object, t0, ticks());
}

/// This thread waited on `object` with `name` from `t0` to `t1`.
pub(super) fn waited_until(name: &'static str, object: u64, t0: u64, t1: u64) {
    let us = micros(t1 - t0);
    if us >= 2 {
        // (A critical path keeps every wait's: a short one may be a lock's too.)
        let stack = if us >= DEEP || critpath() { stack() } else { 0 };
        put(Kind::Wait, name, (t0, t1), object, CARD.with(Cell::get), stack);
    }
}

/// `object` is about to be signalled.
pub(super) fn woken(name: &'static str, object: u64) {
    let t = ticks();
    put(Kind::Wake, name, (t, t), object, 0, 0);
}

/// A call of the kernel's on `bytes` began at `t0`.
pub(super) fn kernel(name: &'static str, bytes: u64, t0: u64) {
    let t1 = ticks();
    if micros(t1 - t0) >= 20 {
        put(Kind::Kernel, name, (t0, t1), bytes, 0, 0);
    }
}

/// Lists went to the card between `t0` ([`ticks`]) and now, the value
/// `fence` signalled behind them, with the timestamps at `stamp`;
/// `compute`: a submission of a compute queue of the title's ([`COMPUTE`]).
pub(crate) fn sent(t0: u64, fence: u64, stamp: Option<usize>, compute: bool) {
    if on() {
        let b = stamp.map_or(0, |s| s as u64 + 1) | if compute { COMPUTE } else { 0 };
        put(Kind::Sent, "ExecuteCommandLists", (t0, ticks()), fence, b, 0);
    }
}

/// `count` pieces of work named `name`, `ticks` long together, were done
/// on this thread since `t0` ([`Kind::Sum`]).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn summed(name: &'static str, t0: u64, count: u64, ticks_: u64) {
    if on() && count > 0 {
        put(Kind::Sum, name, (t0, ticks()), count, ticks_, 0);
    }
}

/// The bit of a sent event's second word (the timestamps' place plus one)
/// that says it was a submission of a compute queue of the title's.
pub(super) const COMPUTE: u64 = 1 << 63;

/// `value` is being stored at `at`, where the title looks for it.
#[inline(always)]
pub(crate) fn told(name: &'static str, at: usize, value: u64) {
    if on() {
        let t = ticks();
        put(Kind::Told, name, (t, t), at as u64, value, 0);
    }
}

/// The title asked the fence at `at` for its value, which is `value`.
#[inline(always)]
pub(crate) fn polled(at: usize, value: u64) {
    if !on() {
        return;
    }
    thread_local! {
        /// The same answer, again and again: fence, value, from, to.
        static SAME: Cell<(usize, u64, u64, u64)> = const { Cell::new((0, 0, 0, 0)) };
    }
    let t = ticks();
    SAME.with(|same| {
        let (fence, was, from, to) = same.get();
        if (fence, was) == (at, value) && micros(t.saturating_sub(to)) < 1000 {
            same.set((at, value, from, t));
            return;
        }
        // The read that saw the same fence's new value ends the wait.
        let end = if fence == at && micros(t.saturating_sub(to)) < 1000 { t } else { to };
        if fence != 0 && micros(end.saturating_sub(from)) >= 10 {
            put(Kind::Poll, "asks a fence", (from, end), fence as u64, was, 0);
        }
        same.set((at, value, t, t));
    });
}

/// Threads of the title's that submit or present.
static TITLES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

/// This thread is one of the title's that submit: what it does is sampled.
#[inline(always)]
pub(crate) fn title_thread() {
    if !on() {
        return;
    }
    let id = thread();
    for place in &TITLES {
        match place.load(Ordering::Relaxed) {
            there if there == id => return,
            0 if place.compare_exchange(0, id, Ordering::Relaxed, Ordering::Relaxed).is_ok() => return,
            _ => {}
        }
    }
}

/// Looks every quarter of a millisecond where the title's submitting threads
/// are, while the recording goes on: what they do outside our calls (a loop
/// on a value in memory has no event of its own).
fn sample() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_CONTROL_AMD64, CONTEXT_INTEGER_AMD64, GetThreadContext};
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME,
    };
    /// `GetThreadContext` wants a 16-byte aligned context.
    #[repr(C, align(16))]
    struct Aligned(CONTEXT);
    let mut open: Vec<(u32, *mut std::ffi::c_void)> = Vec::new();
    // Threads of ours asked for by name (TIDEWALK_TIMELINE_SAMPLE), and the
    // place of our program: what on their stacks lies in it.
    let own = asked().map_or(Vec::new(), |a| {
        let threads = super::report::Threads::now();
        chosen(threads.names(), &a.sample, a.sample_most, thread())
    });
    if !own.is_empty() {
        tracing::info!(threads = ?own, "threads of ours are sampled too (TIDEWALK_TIMELINE_SAMPLE)");
    }
    // Of those, the ones without a name (`unnamed`: the title's).
    let title_own: Vec<u32> = asked().map_or(Vec::new(), |_| {
        let threads = super::report::Threads::now();
        let named: Vec<u32> = threads.names().filter(|t| !t.1.is_empty()).map(|t| t.0).collect();
        own.iter().copied().filter(|id| !named.contains(id)).collect()
    });
    // SAFETY: our own program's headers: `e_lfanew`, then `SizeOfImage`.
    let program = unsafe {
        let base = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) as usize;
        let headers = base + (base as *const u8).add(0x3c).cast::<u32>().read_unaligned() as usize;
        base..base + (headers as *const u8).add(0x50).cast::<u32>().read_unaligned() as usize
    };
    while on() {
        for id in TITLES.iter().map(|p| p.load(Ordering::Relaxed)).chain(own.iter().copied()) {
            if id == 0 {
                continue;
            }
            let thread = match open.iter().find(|o| o.0 == id) {
                Some(o) => o.1,
                None => {
                    // SAFETY: a thread of our own process.
                    let handle = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, 0, id) };
                    open.push((id, handle));
                    handle
                }
            };
            if thread.is_null() {
                continue;
            }
            let mut words = [0usize; 64];
            let mut registers = [0u64; 14];
            // SAFETY: zeroed is a valid CONTEXT; the thread is another one of
            // this process and runs on before anything here allocates or
            // locks; its stack is read from its pointer to the end of that
            // page alone.
            let at = unsafe {
                let mut context = Aligned(std::mem::zeroed());
                context.0.ContextFlags = CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64;
                if SuspendThread(thread) == u32::MAX {
                    continue;
                }
                let known = GetThreadContext(thread, &mut context.0) != 0;
                if known {
                    let sp = context.0.Rsp as usize & !7;
                    let n = ((sp | 0xfff) + 1 - sp) / 8;
                    for (i, word) in words.iter_mut().enumerate().take(n) {
                        *word = (sp as *const usize).add(i).read_volatile();
                    }
                }
                ResumeThread(thread);
                if known {
                    let c = &context.0;
                    registers = [c.Rax, c.Rbx, c.Rcx, c.Rdx, c.Rsi, c.Rdi, c.R8, c.R9, c.R10, c.R11, c.R12, c.R13, c.R14, c.R15];
                }
                if known { context.0.Rip as usize } else { 0 }
            };
            let t = ticks();
            // What lies near the instruction may be a return address; where
            // the instruction is the system's, all of it may tell something.
            let mut frames = [0usize; DEPTH];
            // (Of our own threads only what lies in our program.)
            let ours = own.contains(&id) && !title_own.contains(&id);
            let near = words.iter().copied().filter(|w| {
                *w != 0 && if ours { program.contains(w) } else { at >> 40 == 0x7f || w.abs_diff(at) < 0x1000_0000 }
            });
            for (frame, word) in frames.iter_mut().zip(near) {
                *frame = word;
            }
            // (A critical path keeps no stacks: where the thread was is enough.)
            let stack = if critpath() { 0 } else { keep(frames) };
            put_of(id, Kind::Sample, "a sample", (t, t), at as u64, 0, stack);
            // A critical path: outside our program, a register on a fence's value is a loop on it
            // (`a`: where the value is, `b`: what the thread may wait for, 0: not known).
            if critpath()
                && at != 0
                && !program.contains(&at)
                && let Some((value_at, target)) = crate::fence::polled_by(&registers)
            {
                put_of(id, Kind::Point, "a poll's fence", (t, t), value_at as u64, target, 0);
            }
        }
        let until = ticks() + frequency() * asked().map_or(250, |a| a.sample_us) / 1_000_000;
        while ticks() < until {
            std::hint::spin_loop();
        }
    }
    for (_, handle) in open {
        // SAFETY: opened above.
        unsafe { CloseHandle(handle) };
    }
}

/// The most threads `unnamed` picks in [`chosen`].
const UNNAMED_MOST: usize = 48;

/// Of `threads` (number, name), those whose name begins with one of
/// `prefixes`, at most `most` for each, `not` left out; `unnamed` names
/// the threads without a name (the title's).
fn chosen<'a>(threads: impl Iterator<Item = (u32, &'a str)>, prefixes: &[String], most: usize, not: u32) -> Vec<u32> {
    let mut threads: Vec<(u32, &str)> = threads.filter(|t| t.0 != not).collect();
    threads.sort_unstable();
    let mut ids = Vec::new();
    for prefix in prefixes {
        // `unnamed`: the threads without a name (the title's), all of them, up to `UNNAMED_MOST`.
        let (unnamed, most) = if prefix == "unnamed" { (true, UNNAMED_MOST) } else { (false, most) };
        let more: Vec<u32> = threads
            .iter()
            .filter(|t| if unnamed { t.1.is_empty() } else { t.1.starts_with(prefix.as_str()) } && !ids.contains(&t.0))
            .take(most)
            .map(|t| t.0)
            .collect();
        ids.extend(more);
    }
    ids
}

/// `frames` among the stacks: its place, plus one.
fn keep(frames: [usize; DEPTH]) -> u32 {
    let stacks = STACK.load(Ordering::Acquire);
    let at = NEXT_STACK.fetch_add(1, Ordering::Relaxed);
    if stacks.is_null() || at >= STACK_CAPACITY.load(Ordering::Relaxed) {
        return 0;
    }
    // SAFETY: the place was given to this call alone.
    unsafe { stacks.add(at).write(frames) };
    at as u32 + 1
}

/// What was asked for.
struct Asked {
    file: std::path::PathBuf,
    /// Seconds after which a recording begins, for each.
    after: Vec<f64>,
    frames: u64,
    /// Seconds without a present after which what was recorded is written
    /// all the same (0: never).
    stall: f64,
    started: std::time::Instant,
    /// Name prefixes of our threads to sample too, and how many of each.
    sample: Vec<String>,
    sample_most: usize,
    /// A critical path (`TIDEWALK_CRITPATH`): many frames, every event in a
    /// file of its own for `tools\critpath.py`, no samples.
    critpath: bool,
    /// Microseconds between two samples (`TIDEWALK_CRITPATH_SAMPLE_US`; 250;
    /// for a critical path 0 samples nothing).
    sample_us: u64,
}

/// `<from s>[+<from s>..],<frames>,<file>`, or a file alone.
fn parse(text: &str) -> (Option<(Vec<f64>, u64)>, &str) {
    let mut parts = text.splitn(3, ',');
    let three = (parts.next(), parts.next(), parts.next());
    if let (Some(from), Some(frames), Some(file)) = three
        && let Ok(from) = from.split('+').map(|f| f.trim().parse::<f64>()).collect::<Result<Vec<f64>, _>>()
        && let Ok(frames) = frames.trim().parse::<u64>()
    {
        return (Some((from, frames)), file);
    }
    (None, text)
}

/// The variables, read once (before the title runs: its imports are bound
/// by them).
fn asked() -> Option<&'static Asked> {
    static ASKED: OnceLock<Option<Asked>> = OnceLock::new();
    ASKED
        .get_or_init(|| {
            let some = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
            let (file, critpath) = match some("TIDEWALK_TIMELINE") {
                Some(file) => (file, false),
                // `1`: from 60 s on, 300 frames, `critpath.bin` where the title runs.
                None => match some("TIDEWALK_CRITPATH")? {
                    one if one == "1" => ("critpath.bin".into(), true),
                    file => (file, true),
                },
            };
            let number = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<f64>().ok());
            let text = file.to_string_lossy();
            let (when, file) = parse(&text);
            let (after, frames) = when.unwrap_or_else(|| {
                (
                    vec![number("TIDEWALK_TIMELINE_AT").unwrap_or(60.0)],
                    number("TIDEWALK_TIMELINE_FRAMES").map_or(if critpath { 300 } else { 3 }, |n| n as u64),
                )
            });
            Some(Asked {
                file: file.into(),
                after,
                frames: frames.clamp(1, if critpath { 5000 } else { 60 }),
                stall: number("TIDEWALK_TIMELINE_STALL").unwrap_or(10.0).max(0.0),
                started: std::time::Instant::now(),
                sample: std::env::var("TIDEWALK_TIMELINE_SAMPLE")
                    .unwrap_or_default()
                    .split(',')
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .collect(),
                // (Each one sampled is stopped for a moment every quarter millisecond.)
                sample_most: number("TIDEWALK_TIMELINE_SAMPLE_MAX").map_or(4, |n| n as usize),
                // A critical path samples the title's threads that submit, present and remap (the
                // game thread): where they wait without a call (a loop on a fence's value).
                sample_us: if critpath { number("TIDEWALK_CRITPATH_SAMPLE_US").map_or(250, |n| n as u64) } else { 250 },
                critpath,
            })
        })
        .as_ref()
}

/// Whether a timeline was asked for.
pub(super) fn wanted() -> bool {
    asked().is_some()
}

/// Whether a critical path was asked for (`TIDEWALK_CRITPATH`).
fn critpath() -> bool {
    asked().is_some_and(|a| a.critpath)
}

/// Where the recording is.
struct Stage {
    ready: bool,
    began: bool,
    frames: u64,
    /// Recordings made, and whether one is being written.
    made: usize,
    writing: bool,
    before: Option<super::report::Threads>,
}

static STAGE: Mutex<Stage> = Mutex::new(Stage {
    ready: false,
    began: false,
    frames: 0,
    made: 0,
    writing: false,
    before: None,
});

/// When the last present came back ([`ticks`]).
static LAST_PRESENT: AtomicU64 = AtomicU64::new(0);

/// The title's present came back.
pub(crate) fn presented() {
    let Some(asked) = asked() else {
        return;
    };
    LAST_PRESENT.store(ticks(), Ordering::Relaxed);
    if asked.critpath {
        // Its buffer is large: made and touched long before it records.
        static EARLY: std::sync::Once = std::sync::Once::new();
        EARLY.call_once(|| {
            let _ = std::thread::Builder::new().name("tidewalk-critpath-room".into()).spawn(|| {
                make_room();
                crate::host::timeline_ready();
            });
        });
    }
    let mut stage = STAGE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(&after) = asked.after.get(stage.made) else {
        return;
    };
    if stage.writing || asked.started.elapsed().as_secs_f64() < after {
        return;
    }
    if !stage.ready {
        // The buffers, the card's lists and the threads' clocks take a
        // while: the recording begins two frames later.
        stage.ready = true;
        make_room();
        crate::host::timeline_ready();
        return;
    }
    if !stage.began {
        stage.began = true;
        stage.before = Some(super::report::Threads::now());
        tracing::info!(file = %asked.file.display(), frames = asked.frames, "the timeline begins (TIDEWALK_TIMELINE)");
        begin();
        if asked.sample_us > 0 && std::thread::Builder::new().name("tidewalk-sample".into()).spawn(move || {
            crate::own_cpus::place_own_thread("tidewalk-sample");
            sample()
        }).is_err() {
            tracing::warn!("the timeline is without samples of the title's threads");
        }
        if asked.stall > 0.0 && std::thread::Builder::new().name("tidewalk-stall".into()).spawn(watch).is_err() {
            tracing::warn!("a hang will not write the timeline");
        }
        frame();
        return;
    }
    frame();
    stage.frames += 1;
    if stage.frames < asked.frames {
        return;
    }
    write(asked, stage, after, "");
}

/// While a recording goes on: if no present comes for `TIDEWALK_TIMELINE_STALL`
/// seconds, what was recorded so far is written (a hang would never write it).
fn watch() {
    let Some(asked) = asked() else {
        return;
    };
    let most = (asked.stall * frequency() as f64) as u64;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let stage = STAGE.lock().unwrap_or_else(|e| e.into_inner());
        if !stage.began || stage.writing {
            return;
        }
        let waited = ticks().saturating_sub(LAST_PRESENT.load(Ordering::Relaxed));
        if waited < most {
            continue;
        }
        let Some(&after) = asked.after.get(stage.made) else {
            return;
        };
        tracing::warn!(seconds = asked.stall, frames = stage.frames, "no present: the timeline is written as it stands");
        write(asked, stage, after, "stall.");
        return;
    }
}

/// The recording ends and is written, on a thread of its own; `mark` goes
/// ahead of the file's extension.
fn write(asked: &Asked, mut stage: std::sync::MutexGuard<'_, Stage>, after: f64, mark: &str) {
    stage.writing = true;
    let before = stage.before.take().unwrap_or_default();
    let kind = asked.file.extension().map_or("json".into(), |e| e.to_string_lossy().into_owned());
    // Several recordings: a file each.
    let file = match (asked.after.len(), mark) {
        (1, "") => asked.file.clone(),
        (1, _) => asked.file.with_extension(format!("{mark}{kind}")),
        _ => asked.file.with_extension(format!("{after:.0}.{mark}{kind}")),
    };
    drop(stage);
    let write = move || {
        let after = super::report::Threads::now();
        // The spans under way at the last present end first.
        std::thread::sleep(std::time::Duration::from_millis(250));
        let data = end();
        if critpath() {
            super::report::write_critpath(&file, data, &after, crate::host::timeline_stamps());
        } else {
            super::report::write(&file, data, &before, &after, crate::host::timeline_stamps());
        }
        crate::host::timeline_restart();
        let mut stage = STAGE.lock().unwrap_or_else(|e| e.into_inner());
        (stage.began, stage.frames, stage.writing) = (false, 0, false);
        stage.made += 1;
    };
    if std::thread::Builder::new().name("tidewalk-timeline".into()).spawn(move || {
        crate::own_cpus::place_own_thread("tidewalk-timeline");
        write()
    }).is_err() {
        tracing::warn!("no thread to write the timeline");
    }
}

/// A frame ends now.
pub(super) fn frame() {
    let t = ticks();
    put(Kind::Frame, "present", (t, t), 0, 0, 0);
}

/// Makes the buffers, once (kept for good: a thread may be about to write).
pub(super) fn make_room() {
    static MADE: std::sync::Once = std::sync::Once::new();
    MADE.call_once(|| {
        fn zeroed<T>(n: usize) -> *mut T {
            let layout = std::alloc::Layout::array::<T>(n).expect("a small number");
            // SAFETY: not of no size.
            unsafe { std::alloc::alloc_zeroed(layout) }.cast()
        }
        let events = if critpath() { EVENTS_CRITPATH } else { EVENTS };
        let slots: *mut Slot = zeroed(events);
        if critpath() {
            // Each page touched now, not by the threads while they record.
            let bytes = events * size_of::<Slot>();
            for at in (0..bytes).step_by(4096) {
                // SAFETY: within the allocation just made.
                unsafe { slots.cast::<u8>().add(at).write_volatile(0) };
            }
        }
        let stacks = if critpath() { STACKS_CRITPATH } else { STACKS };
        STACK.store(zeroed(stacks), Ordering::Release);
        STACK_CAPACITY.store(stacks, Ordering::Release);
        CAPACITY.store(events, Ordering::Release);
        SLOTS.store(slots, Ordering::Release);
    });
}

/// Recording starts.
pub(super) fn begin() {
    ON.store(true, Ordering::SeqCst);
}

/// What was recorded, in no order.
pub(super) struct Data {
    pub(super) events: Vec<Event>,
    pub(super) stacks: Vec<[usize; DEPTH]>,
    /// Events there was no room for.
    pub(super) lost: usize,
}

/// Recording ends.
pub(super) fn end() -> Data {
    ON.store(false, Ordering::SeqCst);
    // Those about to write do.
    std::thread::sleep(std::time::Duration::from_millis(20));
    GENERATION.fetch_add(1, Ordering::SeqCst);
    let taken = NEXT.load(Ordering::SeqCst).min(CAPACITY.load(Ordering::SeqCst));
    TITLES.iter().for_each(|t| t.store(0, Ordering::SeqCst));
    let slots = SLOTS.load(Ordering::Acquire);
    let mut events = Vec::with_capacity(taken);
    for at in 0..taken {
        // SAFETY: within the buffer; a written place is never written again.
        unsafe {
            let slot = &*slots.add(at);
            if slot.written.load(Ordering::Acquire) {
                events.push((*slot.event.get()).assume_init());
                slot.written.store(false, Ordering::Release);
            }
        }
    }
    NEXT.store(0, Ordering::SeqCst);
    let count = NEXT_STACK.swap(0, Ordering::SeqCst).min(STACK_CAPACITY.load(Ordering::SeqCst));
    // SAFETY: that many were given out; each was written before the event
    // that names it.
    let stacks = unsafe { std::slice::from_raw_parts(STACK.load(Ordering::Acquire), count) }.to_vec();
    Data {
        events,
        stacks,
        lost: LOST.swap(0, Ordering::SeqCst),
    }
}

/// Objects threads stand at now, by a hash of theirs: releases of a lock
/// nobody waits for are not recorded.
static STOOD_AT: [AtomicU32; 4096] = [const { AtomicU32::new(0) }; 4096];

fn place(object: u64) -> &'static AtomicU32 {
    &STOOD_AT[(object.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize]
}

/// This thread is about to wait for `object`, until what comes back is
/// dropped.
pub(super) fn standing(object: u64) -> Standing {
    place(object).fetch_add(1, Ordering::SeqCst);
    Standing(object)
}

/// See [`standing`].
pub(super) struct Standing(u64);

impl Drop for Standing {
    fn drop(&mut self) {
        place(self.0).fetch_sub(1, Ordering::SeqCst);
    }
}

/// Whether a thread may wait for `object`.
pub(super) fn stood_at(object: u64) -> bool {
    place(object).load(Ordering::SeqCst) != 0
}

#[cfg(test)]
mod tests {
    use super::{CHUNK, chosen, next_place, parse};

    #[test]
    fn a_thread_fills_its_own_places_and_takes_more_when_out_or_a_new_recording_began() {
        let mut taken = 0;
        let mut take = || {
            taken += CHUNK;
            taken - CHUNK
        };
        // The first event takes a chunk; the next ones are from it.
        let (at, mine) = next_place((usize::MAX, 0, 0), 0, 4 * CHUNK, &mut take);
        assert_eq!((at, mine), (Some(0), (0, 1, CHUNK)));
        let (at, mine) = next_place(mine, 0, 4 * CHUNK, &mut take);
        assert_eq!((at, mine), (Some(1), (0, 2, CHUNK)));
        // Out of places: the next chunk.
        let (at, mine) = next_place((0, CHUNK, CHUNK), 0, 4 * CHUNK, &mut take);
        assert_eq!((at, mine), (Some(CHUNK), (0, CHUNK + 1, 2 * CHUNK)));
        // A new recording: what was held is void.
        let (at, mine) = next_place(mine, 1, 4 * CHUNK, &mut take);
        assert_eq!((at, mine), (Some(2 * CHUNK), (1, 2 * CHUNK + 1, 3 * CHUNK)));
        // The last chunk ends at the buffer's end; past it nothing.
        let (at, mine) = next_place((1, 0, 0), 1, 3 * CHUNK + 10, &mut take);
        assert_eq!((at, mine), (Some(3 * CHUNK), (1, 3 * CHUNK + 1, 3 * CHUNK + 10)));
        let (at, _) = next_place((1, 3 * CHUNK + 10, 3 * CHUNK + 10), 1, 3 * CHUNK + 10, &mut take);
        assert_eq!(at, None);
    }

    #[test]
    fn threads_of_ours_are_chosen_by_prefix_at_most_so_many() {
        let threads = [(5, "tidewalk-list-1"), (3, "tidewalk-list-0"), (9, "tidewalk-list-2"), (7, "tidewalk-sample"), (4, ""), (8, "tidewalk-relay")];
        let prefixes = |p: &[&str]| p.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        assert_eq!(chosen(threads.into_iter(), &prefixes(&["tidewalk-list"]), 2, 0), [3, 5]);
        assert_eq!(chosen(threads.into_iter(), &prefixes(&["tidewalk-list", "tidewalk-relay"]), 4, 5), [3, 9, 8]);
        // A thread named by two prefixes is sampled once; the sampler never.
        assert_eq!(chosen(threads.into_iter(), &prefixes(&["tidewalk-", "tidewalk-list"]), 9, 7), [3, 5, 8, 9]);
        assert!(chosen(threads.into_iter(), &[], 4, 0).is_empty());
        // `unnamed`: the threads without a name, past the per-prefix most.
        assert_eq!(chosen(threads.into_iter(), &prefixes(&["unnamed", "tidewalk-relay"]), 0, 0), [4]);
        assert_eq!(chosen(threads.into_iter(), &prefixes(&["unnamed", "tidewalk-relay"]), 1, 0), [4, 8]);
    }

    #[test]
    fn a_timeline_is_asked_for_by_seconds_frames_and_a_file() {
        assert_eq!(parse("120,20,D:/a.json"), (Some((vec![120.0], 20)), "D:/a.json"));
        assert_eq!(parse("120+130.5,20,D:/a,b.json"), (Some((vec![120.0, 130.5], 20)), "D:/a,b.json"));
        assert_eq!(parse("D:/a,1,2.json"), (None, "D:/a,1,2.json"));
        assert_eq!(parse("D:/a.json"), (None, "D:/a.json"));
    }
}
