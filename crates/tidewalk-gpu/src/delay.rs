//! Known delays injected in one place at a time (`TIDEWALK_DELAY=<place>:<us>[,...]`;
//! off when unset), to find the frame's critical path by what it does to the
//! frame, not by timers: a place on the path adds its delay to the frame, a
//! place off it adds nothing. Why: every change on the card's side (a lower
//! resolution, title shaders made constant, title compute emptied) left the
//! heavy scene at 31-32 ms a frame while the card's timestamps kept adding up
//! to 24-26 ms "busy" (2026-11-30); timestamps count a wait for the CPU as
//! work.
//!
//! The delays on the CPU are busy spins, no sleep and no yield, so that they
//! look like work on their thread. Places (microseconds each):
//! - `submit`: `tidewalk-submit`, once per frame, at the frame's present in the line;
//! - `list`: each `tidewalk-list-N`, per title list it translates, before the list is done;
//! - `title`: the title's thread, just before our `PresentX` returns to it;
//! - `titlecall`: the title's threads, at each 1,000th draw call a thread
//!   records (in the call, before it is written down);
//! - `send`: `tidewalk-send`, once per frame, before the frame's first submission;
//! - `ask`: `tidewalk-ask`, once per frame, before the frame's first asking;
//! - `card`: one dispatch of ours on the title's queue, once per frame, ahead
//!   of the frame's first submission on `tidewalk-send` (with
//!   `TIDEWALK_DELAY_CARD_AT=<k>`: of its k-th, from 0), its loop count kept by
//!   its own timestamps at about the value;
//! - `card2`: the same dispatch, at the same moment, on a compute queue of its
//!   own (`D3D12_COMMAND_LIST_TYPE_COMPUTE`) with its own fence: nothing waits
//!   for it, so its cost to the frame tells whether the card runs a second
//!   queue's work beside the title's;
//! - `card2w`: as `card2`, but 4,096 groups of 64 threads each looping (count
//!   kept at about the value too): whether throughput work overlaps as well.
//!
//! "Once per frame": the first time after `tidewalk-submit` passed a present.
//!
//! Per submission, not per frame (whether CPU time in the gaps between
//! submissions is on the path: the card idles about 8.8 ms a frame between
//! them while a delay once a frame cost nothing, 2026-12-01):
//! - `submit-each`: `tidewalk-submit`, per title submission it prepares, once
//!   its lists are known, before it is handed to `tidewalk-send`;
//! - `send-each`: `tidewalk-send` (and the sender of `TIDEWALK_SUBMIT_SPLIT`),
//!   per submission, before its `ExecuteCommandLists`;
//! - `land-each`: the thread that lands flights, per flight landed, before
//!   its read-backs and the writes and signals behind it tell anyone;
//! - `title-wait`: the title's thread, per wait of its own for the card,
//!   just before it returns: a blocking fence wait (`SetEventOnCompletion`
//!   without an event), `WaitForSingleObject(Ex)` / `WaitForMultipleObjects(Ex)`
//!   returning on an event given to `SetEventOnCompletion` (those imports are
//!   wrapped only with this place asked, or with `TIDEWALK_SUBMIT_GAPS=1`),
//!   and `PresentX`;
//! - `ask-each`: `tidewalk-ask`, per asking job.
//! - `site`: the title's thread, after each of its waits on a handle
//!   (`WaitForSingleObject(Ex)`) returns whose caller, among the four
//!   nearest return addresses, lies at `TIDEWALK_DELAY_SITE=<offset hex>` in
//!   its image (the offset stays out of the code: it is the title's);
//! - `call`: the title's thread, per list call it makes, as the call is
//!   written down (`TIDEWALK_THIN`); the value is in NANOSECONDS, not
//!   microseconds (some 60,000 calls a frame).
//! - `desc`: the title's thread, per descriptor call it makes (a view or
//!   sampler written, `CopyDescriptors(Simple)`), at its start; NANOSECONDS
//!   too. The line also gives the most one thread spun in a frame (frames
//!   counted at `tidewalk-submit`'s presents): what the slowest job got.
//! - `big`: `tidewalk-list-N`, per chunk of a title list it translates, from
//!   the recording's `TIDEWALK_DELAY_BIG_FROM=<k>`-th chunk on (default 32,
//!   from 0): only the long recordings, whose chunks one thread translates
//!   in order; NANOSECONDS. The line also gives recordings reaching chunk k
//!   and recordings closed by size (chunks), per frame.
//! - `heap`: whoever frees a run of dynamic descriptor slots
//!   (`HostHeap::free_run`, the relay after landing), inside the slots'
//!   lock the list threads allocate under; NANOSECONDS.
//! - `wide-each`: `tidewalk-submit`, per hand-off of its work to the
//!   `tidewalk-wide` threads, once they are done with it.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(crate) enum Place {
    Submit,
    List,
    Title,
    TitleCall,
    Send,
    Ask,
    Card,
    Card2,
    Card2W,
    SubmitEach,
    SendEach,
    LandEach,
    TitleWait,
    AskEach,
    Call,
    Site,
    Desc,
    Big,
    Heap,
    WideEach,
}

const N: usize = 20;
const NAMES: [&str; N] = [
    "submit", "list", "title", "titlecall", "send", "ask", "card", "card2", "card2w", "submit-each", "send-each", "land-each",
    "title-wait", "ask-each", "call", "site", "desc", "big", "heap", "wide-each",
];
/// The places whose value is in nanoseconds.
const NS: [Place; 4] = [Place::Call, Place::Desc, Place::Big, Place::Heap];
const UNITS: [&str; N] = [
    "per frame",
    "per list",
    "per frame",
    "per 1000 draws on a thread",
    "per frame",
    "per frame",
    "per frame",
    "per frame",
    "per frame",
    "per submission prepared",
    "per submission sent",
    "per flight landed",
    "per title wait for the card",
    "per asking job",
    "per title list call",
    "per title wait returning to TIDEWALK_DELAY_SITE",
    "per title descriptor call",
    "per list chunk from TIDEWALK_DELAY_BIG_FROM on",
    "per descriptor run freed",
    "per hand-off of tidewalk-submit to tidewalk-wide",
];
/// The places that are dispatches of ours on the card.
const CARDS: [Place; 3] = [Place::Card, Place::Card2, Place::Card2W];

/// Microseconds asked per place, from `text`; a bad entry is left out with a warning.
fn parse(text: &str) -> [u64; N] {
    let mut asked = [0; N];
    for entry in text.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let parsed = entry.split_once(':').and_then(|(place, us)| {
            let i = NAMES.iter().position(|n| n.eq_ignore_ascii_case(place.trim()))?;
            Some((i, us.trim().parse::<u64>().ok()?))
        });
        match parsed {
            Some((i, us)) => asked[i] = us,
            None => tracing::warn!(entry, "TIDEWALK_DELAY: not <place>:<microseconds> with a known place ({}): left out", NAMES.join(", ")),
        }
    }
    asked
}

fn asked() -> &'static [u64; N] {
    static ASKED: OnceLock<[u64; N]> = OnceLock::new();
    ASKED.get_or_init(|| {
        let Ok(text) = std::env::var("TIDEWALK_DELAY") else {
            return [0; N];
        };
        let asked = parse(&text);
        let on: Vec<String> =
            (0..N).filter(|&i| asked[i] > 0).map(|i| format!("{} {} {} {}", NAMES[i], asked[i], if NS.iter().any(|&p| p as usize == i) { "ns" } else { "us" }, UNITS[i])).collect();
        tracing::info!("TIDEWALK_DELAY on: {} (busy spins; card, card2, card2w: a dispatch of ours)", if on.is_empty() { "nothing".into() } else { on.join(", ") });
        asked
    })
}

fn any() -> bool {
    asked().iter().any(|&us| us > 0)
}

/// Delays applied and nanoseconds spun (card: measured on the card) per place,
/// since the last line.
static APPLIED: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
static SPUN: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

/// Presents `tidewalk-submit` passed, and the last of them each place saw.
static FRAME: AtomicU64 = AtomicU64::new(0);
static SEEN: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

fn spin_ns(place: Place, ns: u64) {
    let began = Instant::now();
    let until = Duration::from_nanos(ns);
    while began.elapsed() < until {
        std::hint::spin_loop();
    }
    APPLIED[place as usize].fetch_add(1, Relaxed);
    SPUN[place as usize].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
}

/// The delay of `place`, here.
pub(crate) fn spin(place: Place) {
    let us = asked()[place as usize];
    if us > 0 {
        spin_ns(place, us * 1000);
    }
}

/// `call`: at each list call of the title's, `asked` nanoseconds.
#[inline]
pub(crate) fn title_call() {
    let ns = asked()[Place::Call as usize];
    if ns > 0 {
        spin_ns(Place::Call, ns);
    }
}

/// `desc`: the most one thread spun in a frame, per frame slot (frame % 8),
/// and the sum of those of the frames passed.
static DESC_MOST: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static DESC_MOST_SUM: AtomicU64 = AtomicU64::new(0);

/// `desc`: at each descriptor call of the title's, `asked` nanoseconds.
#[inline]
pub(crate) fn title_desc() {
    let ns = asked()[Place::Desc as usize];
    if ns == 0 {
        return;
    }
    thread_local! {
        static MINE: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((u64::MAX, 0)) };
    }
    spin_ns(Place::Desc, ns);
    let frame = FRAME.load(Relaxed);
    let (seen, sum) = MINE.get();
    let sum = if seen == frame { sum + ns } else { ns };
    MINE.set((frame, sum));
    DESC_MOST[(frame % 8) as usize].fetch_max(sum, Relaxed);
}

/// The delay of a place whose value is in nanoseconds (`heap`), here.
#[inline]
pub(crate) fn spin_in_ns(place: Place) {
    let ns = asked()[place as usize];
    if ns > 0 {
        spin_ns(place, ns);
    }
}

/// `big`: the chunk of a recording (from 0) from which on it spins.
fn big_from() -> u64 {
    static AT: OnceLock<u64> = OnceLock::new();
    *AT.get_or_init(|| std::env::var("TIDEWALK_DELAY_BIG_FROM").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(32))
}

/// `big`, since the last line: recordings that reached chunk [`big_from`],
/// and recordings closed by their chunks ([`size_class`]).
static BIG_REACHED: AtomicU64 = AtomicU64::new(0);
static BIG_SIZES: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const SIZE_NAMES: [&str; 8] = ["1", "2-3", "4-7", "8-15", "16-31", "32-63", "64-127", "128+"];

/// A recording of `chunks` chunks: 1, 2-3, 4-7, ..., 128 and more.
fn size_class(chunks: u64) -> usize {
    (chunks.max(1).ilog2() as usize).min(7)
}

/// `big`: a list thread translated chunk `nth` (from 0) of a recording
/// handed over to it; `closed`: the recording's last.
#[inline]
pub(crate) fn list_chunk(nth: u64, closed: bool) {
    let ns = asked()[Place::Big as usize];
    if ns == 0 {
        return;
    }
    let from = big_from();
    if nth == from {
        BIG_REACHED.fetch_add(1, Relaxed);
    }
    if closed {
        BIG_SIZES[size_class(nth + 1)].fetch_add(1, Relaxed);
    }
    if nth >= from {
        spin_ns(Place::Big, ns);
    }
}

/// `wide-each`: `tidewalk-submit`'s work handed to the wide threads is done.
#[inline]
pub(crate) fn wide_each() {
    if asked()[Place::WideEach as usize] == 0 {
        return;
    }
    thread_local! {
        static SUBMIT: bool = std::thread::current().name() == Some("tidewalk-submit");
    }
    if SUBMIT.with(|s| *s) {
        spin(Place::WideEach);
    }
}

/// `titlecall`: at one draw call of the title's; every 1,000th on this
/// thread spins (a clock read at each draw would cost more than the value).
pub(crate) fn title_draw() {
    thread_local! {
        static DRAWS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    if asked()[Place::TitleCall as usize] == 0 {
        return;
    }
    let n = DRAWS.get() + 1;
    DRAWS.set(n % 1000);
    if n == 1000 {
        spin(Place::TitleCall);
    }
}

/// Whether `place` is asked and this is its first time since a present passed.
fn first_this_frame(place: Place) -> bool {
    if asked()[place as usize] == 0 {
        return false;
    }
    let frame = FRAME.load(Relaxed);
    frame != SEEN[place as usize].swap(frame, Relaxed)
}

/// The delay of `place` if this is its first time this frame.
pub(crate) fn once_per_frame(place: Place) {
    if first_this_frame(place) {
        spin(place);
    }
}

/// `tidewalk-submit` at a present in the line: the frame ends, and `submit`.
pub(crate) fn at_present() {
    if !any() {
        return;
    }
    let ended = FRAME.fetch_add(1, Relaxed);
    // shortcut: a thread still spinning in the ended frame after this is lost to the sum.
    DESC_MOST_SUM.fetch_add(DESC_MOST[(ended % 8) as usize].swap(0, Relaxed), Relaxed);
    spin(Place::Submit);
}

/// The title's thread leaves `PresentX` when this is dropped: `title`.
pub(crate) struct TitleLeaves;

impl Drop for TitleLeaves {
    fn drop(&mut self) {
        spin(Place::Title);
    }
}

/// The title is inside a call of ours until this is dropped: one of its
/// waits for the card (`title-wait` spins at the drop) or another call the
/// gap line counts as the title's time inside ours (`TIDEWALK_SUBMIT_GAPS`).
pub(crate) struct TitleIn(bool);

/// See [`TitleIn`]; `wait`: a wait for the card.
#[inline(always)]
pub(crate) fn title_in(wait: bool) -> TitleIn {
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::host::between::title_in(true);
    TitleIn(wait)
}

impl Drop for TitleIn {
    fn drop(&mut self) {
        if self.0 {
            spin(Place::TitleWait);
        }
        #[cfg(all(windows, feature = "diagnostics"))]
        crate::host::between::title_in(false);
    }
}

/// Whether the title's waits on handles are wrapped ([`import`]).
fn waits_wrapped() -> bool {
    #[cfg(all(windows, feature = "diagnostics"))]
    if crate::host::between::on() {
        return true;
    }
    asked()[Place::TitleWait as usize] > 0 || asked()[Place::Site as usize] > 0
}

/// `TIDEWALK_DELAY_SITE`: the offset in the title's image of the call `site` spins after (0: none).
#[cfg(windows)]
fn site_offset() -> usize {
    static AT: OnceLock<usize> = OnceLock::new();
    *AT.get_or_init(|| {
        let text = std::env::var("TIDEWALK_DELAY_SITE").unwrap_or_default();
        usize::from_str_radix(text.trim().trim_start_matches("0x"), 16).unwrap_or(0)
    })
}

/// `site`: spins if this wait was called from [`site_offset`] (four return
/// addresses looked at, each as an offset in the image that holds it).
#[cfg(windows)]
fn at_site() {
    if asked()[Place::Site as usize] == 0 || site_offset() == 0 {
        return;
    }
    use windows_sys::Win32::System::Diagnostics::Debug::{RtlCaptureStackBackTrace, RtlPcToFileHeader};
    let mut frames = [std::ptr::null_mut::<std::ffi::c_void>(); 4];
    // SAFETY: room for four return addresses.
    let n = unsafe { RtlCaptureStackBackTrace(1, 4, frames.as_mut_ptr(), std::ptr::null_mut()) } as usize;
    // SAFETY: a plain query: our own program's base.
    let ours = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) } as usize;
    for &pc in &frames[..n.min(4)] {
        let mut base = std::ptr::null_mut();
        // SAFETY: a plain lookup of the image holding `pc`.
        unsafe { RtlPcToFileHeader(pc, &mut base) };
        let base = base as usize;
        // (Our own image's frames are not the title's.)
        if base != 0 && base != ours && pc as usize - base == site_offset() {
            spin(Place::Site);
            return;
        }
    }
}

/// Events the title gave to `SetEventOnCompletion` (handles; 0: free).
static FENCE_EVENTS: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];

/// `event` was given to `SetEventOnCompletion`: a wait on it is a wait for the card.
pub(crate) fn fence_event(event: usize) {
    if event == 0 || !waits_wrapped() {
        return;
    }
    let event = event as u64;
    if FENCE_EVENTS.iter().any(|e| e.load(Relaxed) == event) {
        return;
    }
    // shortcut: the first 64 events only (a title keeps a few), never forgotten.
    let _ = FENCE_EVENTS.iter().any(|e| e.compare_exchange(0, event, Relaxed, Relaxed).is_ok());
}

#[cfg(windows)]
fn is_fence_event(handle: usize) -> bool {
    handle != 0 && FENCE_EVENTS.iter().any(|e| e.load(Relaxed) == handle as u64)
}

/// What the title's import `name`, found at `address`, is bound to: with
/// [`waits_wrapped`], its waits on handles go through ours, which count those
/// on events of `SetEventOnCompletion` as waits for the card ([`TitleIn`]).
#[cfg(windows)]
pub fn import(name: &str, address: usize) -> usize {
    let which = match name {
        "WaitForSingleObject" => 0,
        "WaitForSingleObjectEx" => 1,
        "WaitForMultipleObjects" => 2,
        "WaitForMultipleObjectsEx" => 3,
        _ => return address,
    };
    if !waits_wrapped() {
        return address;
    }
    waits::REAL[which].store(address as u64, Relaxed);
    [
        waits::single as *const () as usize,
        waits::single_ex as *const () as usize,
        waits::multiple as *const () as usize,
        waits::multiple_ex as *const () as usize,
    ][which]
}

#[cfg(windows)]
mod waits {
    use super::{AtomicU64, Relaxed, TitleIn, at_site, is_fence_event, title_in};
    use std::ffi::c_void;

    pub(super) static REAL: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

    /// The function the title's import `which` was bound to before, as `F`.
    ///
    /// # Safety
    /// `F` is that function's type.
    unsafe fn real<F: Copy>(which: usize) -> F {
        let at = REAL[which].load(Relaxed) as usize;
        // SAFETY: a function address of type `F` (the caller's word).
        unsafe { std::mem::transmute_copy(&at) }
    }

    /// A wait for the card if one of `handles` is a fence's event.
    fn around(handles: &[*mut c_void]) -> Option<TitleIn> {
        handles.iter().any(|&h| is_fence_event(h as usize)).then(|| title_in(true))
    }

    /// No spin after a time-out or a failure: the card was not waited out.
    fn keep(inside: Option<TitleIn>, result: u32) {
        if let Some(mut inside) = inside
            && (result == 0x102 || result == u32::MAX)
        {
            inside.0 = false;
        }
    }

    pub(super) unsafe extern "system" fn single(handle: *mut c_void, ms: u32) -> u32 {
        let inside = around(&[handle]);
        // SAFETY: the title's own call, to the function it was bound to.
        let result = unsafe { real::<unsafe extern "system" fn(*mut c_void, u32) -> u32>(0)(handle, ms) };
        keep(inside, result);
        at_site();
        result
    }

    pub(super) unsafe extern "system" fn single_ex(handle: *mut c_void, ms: u32, alertable: i32) -> u32 {
        let inside = around(&[handle]);
        // SAFETY: as above.
        let result = unsafe { real::<unsafe extern "system" fn(*mut c_void, u32, i32) -> u32>(1)(handle, ms, alertable) };
        keep(inside, result);
        at_site();
        result
    }

    /// # Safety
    /// `handles` holds `count` handles, as the caller passes them.
    unsafe fn listed<'a>(count: u32, handles: *const *mut c_void) -> &'a [*mut c_void] {
        if handles.is_null() || count == 0 || count > 64 {
            return &[];
        }
        // SAFETY: as above.
        unsafe { std::slice::from_raw_parts(handles, count as usize) }
    }

    pub(super) unsafe extern "system" fn multiple(count: u32, handles: *const *mut c_void, all: i32, ms: u32) -> u32 {
        // SAFETY: the title's own arguments.
        let inside = around(unsafe { listed(count, handles) });
        // SAFETY: the title's own call, to the function it was bound to.
        let result =
            unsafe { real::<unsafe extern "system" fn(u32, *const *mut c_void, i32, u32) -> u32>(2)(count, handles, all, ms) };
        keep(inside, result);
        result
    }

    pub(super) unsafe extern "system" fn multiple_ex(count: u32, handles: *const *mut c_void, all: i32, ms: u32, alertable: i32) -> u32 {
        // SAFETY: the title's own arguments.
        let inside = around(unsafe { listed(count, handles) });
        // SAFETY: the title's own call, to the function it was bound to.
        let result = unsafe {
            real::<unsafe extern "system" fn(u32, *const *mut c_void, i32, u32, i32) -> u32>(3)(count, handles, all, ms, alertable)
        };
        keep(inside, result);
        result
    }
}

/// `card`, `card2`, `card2w`: once per frame, our dispatch on `queue` (the
/// title's) or on a compute queue of its own, ahead of the frame's first
/// submission (`TIDEWALK_DELAY_CARD_AT=<k>`: of its k-th, from 0).
#[cfg(windows)]
pub(crate) fn card(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device, queue: &windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue) {
    static AT: OnceLock<u64> = OnceLock::new();
    static NTH: AtomicU64 = AtomicU64::new(0);
    let at = *AT.get_or_init(|| std::env::var("TIDEWALK_DELAY_CARD_AT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
    if !CARDS.iter().any(|&place| asked()[place as usize] > 0) {
        return;
    }
    // This submission's place in the frame: the count starts again at each present.
    let frame = FRAME.load(Relaxed);
    let nth = if SEEN[Place::Card as usize].swap(frame, Relaxed) != frame {
        NTH.store(1, Relaxed);
        0
    } else {
        NTH.fetch_add(1, Relaxed)
    };
    if nth != at {
        return;
    }
    for place in CARDS {
        if asked()[place as usize] > 0 {
            card::send(device, queue, place, asked()[place as usize]);
        }
    }
}

/// For the frame-rate line (each second): every 5 seconds, per place asked,
/// delays applied and microseconds spun per frame.
pub(crate) fn line(frames: f64) {
    static SINCE: std::sync::Mutex<Option<(Instant, f64)>> = std::sync::Mutex::new(None);
    if !any() {
        return;
    }
    let mut since = SINCE.lock().unwrap_or_else(|e| e.into_inner());
    let (began, counted) = since.get_or_insert((Instant::now(), 0.0));
    *counted += frames;
    if began.elapsed() < Duration::from_secs(5) || *counted <= 0.0 {
        return;
    }
    let frames = *counted;
    *since = None;
    let asked = asked();
    let parts: Vec<String> = (0..N)
        .filter(|&i| asked[i] > 0)
        .map(|i| {
            let applied = APPLIED[i].swap(0, Relaxed) as f64 / frames;
            let us = SPUN[i].swap(0, Relaxed) as f64 / 1e3 / frames;
            let on_card = CARDS.iter().any(|&p| p as usize == i);
            let what = if on_card { "us measured on the card" } else { "us spun" };
            #[cfg(windows)]
            let skipped = if on_card {
                format!(" skipped {:.2}/frame (its slot still on the card)", card::SKIPPED[i - Place::Card as usize].swap(0, Relaxed) as f64 / frames)
            } else {
                String::new()
            };
            #[cfg(not(windows))]
            let skipped = "";
            let most = if i == Place::Desc as usize {
                format!(" (most on one thread {:.0} us/frame)", DESC_MOST_SUM.swap(0, Relaxed) as f64 / 1e3 / frames)
            } else if i == Place::Big as usize {
                let sizes: Vec<String> =
                    (0..8).map(|k| format!("{}:{:.2}", SIZE_NAMES[k], BIG_SIZES[k].swap(0, Relaxed) as f64 / frames)).collect();
                format!(
                    " (recordings reaching chunk {} {:.2}/frame; closed per frame by chunks {})",
                    big_from(),
                    BIG_REACHED.swap(0, Relaxed) as f64 / frames,
                    sizes.join(" ")
                )
            } else {
                String::new()
            };
            format!("{} {applied:.2} delays/frame {us:.0} {what}/frame{skipped}{most}", NAMES[i])
        })
        .collect();
    tracing::info!("TIDEWALK_DELAY over {frames:.0} frames: {}", parts.join(", "));
}

/// The `card` dispatch: one group of 64 threads counting `count` times
/// (the loop of `host::awake`), between two timestamps; `count` follows
/// the measured time toward the asked one, frame by frame. `card2` and
/// `card2w`: the same on a compute queue of their own (its own fence and
/// timestamp frequency), `card2w` with `WIDE` groups.
#[cfg(windows)]
mod card {
    use super::{APPLIED, Place, SPUN};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

    const LOOP: &str = r#"
#define RS "RootConstants(num32BitConstants=1, b0), UAV(u0)"
cbuffer c : register(b0) { uint count; };
RWByteAddressBuffer sum : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint x = id.x;
    [loop] for (uint i = 0; i < count; i++) x = x * 1664525u + 1013904223u;
    sum.Store(id.x * 4u, x);
}
"#;

    /// Lists in turn; one is used again only once the card has run it.
    const SLOTS: usize = 3;

    /// `card2w`'s groups: many per streaming multiprocessor.
    const WIDE: u32 = 4096;

    /// Per `super::CARDS`.
    pub(super) static SKIPPED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

    struct Card {
        root: ID3D12RootSignature,
        pso: ID3D12PipelineState,
        sum: ID3D12Resource,
        heap: ID3D12QueryHeap,
        back: ID3D12Resource,
        /// `card2`, `card2w`: the compute queue of their own.
        own: Option<ID3D12CommandQueue>,
        groups: u32,
        stamps: *const u64,
        slots: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList, u64)>,
        fence: ID3D12Fence,
        value: u64,
        next: usize,
        count: f64,
        frequency: u64,
    }

    // SAFETY: host objects (free-threaded) and a mapping only read, behind a lock.
    unsafe impl Send for Card {}

    static CARD: [Mutex<Option<Option<Card>>>; 3] = [const { Mutex::new(None) }; 3];

    fn buffer(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, width: u64, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES) -> windows::core::Result<ID3D12Resource> {
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain object creation.
        unsafe {
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: width,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: flags,
                    ..Default::default()
                },
                state,
                None,
                &mut made,
            )?;
        }
        made.ok_or_else(windows::core::Error::empty)
    }

    fn make(device: &ID3D12Device, queue: &ID3D12CommandQueue, place: Place, us: u64) -> windows::core::Result<Card> {
        let kind = if matches!(place, Place::Card) { D3D12_COMMAND_LIST_TYPE_DIRECT } else { D3D12_COMMAND_LIST_TYPE_COMPUTE };
        let groups = if matches!(place, Place::Card2W) { WIDE } else { 1 };
        let code = crate::host::compile(LOOP, windows::core::s!("main"), windows::core::s!("cs_5_1"))?;
        // SAFETY: plain object creation; the code lives through the calls, the
        // root signature is inside it; the read-back buffer is mapped once and stays so.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &code)?;
            let pso: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })?;
            // Root UAV: no bounds check, so room for every thread's store.
            let sum = buffer(device, D3D12_HEAP_TYPE_DEFAULT, groups as u64 * 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
            let back = buffer(device, D3D12_HEAP_TYPE_READBACK, SLOTS as u64 * 16, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST)?;
            let mut heap: Option<ID3D12QueryHeap> = None;
            device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: SLOTS as u32 * 2, NodeMask: 0 },
                &mut heap,
            )?;
            let heap = heap.ok_or_else(windows::core::Error::empty)?;
            let mut mapped = std::ptr::null_mut();
            back.Map(0, None, Some(&mut mapped))?;
            let mut slots = Vec::new();
            for _ in 0..SLOTS {
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(kind)?;
                let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, kind, &allocator, &pso)?;
                list.Close()?;
                slots.push((allocator, list, 0));
            }
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let own: Option<ID3D12CommandQueue> = if kind == D3D12_COMMAND_LIST_TYPE_DIRECT {
                None
            } else {
                Some(device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() })?)
            };
            let frequency = own.as_ref().unwrap_or(queue).GetTimestampFrequency()?.max(1);
            Ok(Card {
                root,
                pso,
                sum,
                heap,
                back,
                own,
                groups,
                stamps: mapped.cast_const().cast(),
                slots,
                fence,
                value: 0,
                next: 0,
                // `host::awake`: 400,000 rounds in about 2 ms at full clocks;
                // wide: a guess the steps below correct within a few frames.
                count: us as f64 * 200.0 / groups.min(16) as f64,
                frequency,
            })
        }
    }

    pub(super) fn send(device: &ID3D12Device, queue: &ID3D12CommandQueue, place: Place, us: u64) {
        let k = place as usize - Place::Card as usize;
        let mut card = CARD[k].lock().unwrap_or_else(|e| e.into_inner());
        let Some(c) = card.get_or_insert_with(|| match make(device, queue, place, us) {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(error = %e, place = super::NAMES[place as usize], "TIDEWALK_DELAY: no dispatch of ours, place left out");
                None
            }
        }) else {
            return;
        };
        let slot = c.next;
        // SAFETY: our fence, our lists, allocators, heap and buffers; a slot's
        // allocator is reset only once the card has run what it holds, and its
        // stamps are read only then.
        unsafe {
            let ran = c.slots[slot].2;
            if c.fence.GetCompletedValue() < ran {
                SKIPPED[k].fetch_add(1, Relaxed);
                return;
            }
            if ran > 0 {
                let [a, b] = [0, 1].map(|k| c.stamps.add(slot * 2 + k).read_volatile());
                let ns = b.saturating_sub(a) as f64 * 1e9 / c.frequency as f64;
                APPLIED[place as usize].fetch_add(1, Relaxed);
                SPUN[place as usize].fetch_add(ns as u64, Relaxed);
                // Toward the asked time, at most twice or half as many rounds a step.
                if ns > 0.0 {
                    c.count = (c.count * (us as f64 * 1e3 / ns).clamp(0.5, 2.0)).clamp(1.0, 4e9);
                }
            }
            let (allocator, list, _) = &c.slots[slot];
            if allocator.Reset().is_err() || list.Reset(allocator, &c.pso).is_err() {
                return;
            }
            list.SetComputeRootSignature(&c.root);
            list.SetComputeRoot32BitConstant(0, c.count as u32, 0);
            list.SetComputeRootUnorderedAccessView(1, c.sum.GetGPUVirtualAddress());
            let first = slot as u32 * 2;
            list.EndQuery(&c.heap, D3D12_QUERY_TYPE_TIMESTAMP, first);
            list.Dispatch(c.groups, 1, 1);
            list.EndQuery(&c.heap, D3D12_QUERY_TYPE_TIMESTAMP, first + 1);
            list.ResolveQueryData(&c.heap, D3D12_QUERY_TYPE_TIMESTAMP, first, 2, &c.back, slot as u64 * 16);
            if list.Close().is_err() {
                return;
            }
            let Ok(sent) = windows::core::Interface::cast::<ID3D12CommandList>(list) else {
                return;
            };
            let queue = c.own.as_ref().unwrap_or(queue);
            queue.ExecuteCommandLists(&[Some(sent)]);
            c.value += 1;
            if queue.Signal(&c.fence, c.value).is_ok() {
                c.slots[slot].2 = c.value;
            }
        }
        c.next = (slot + 1) % SLOTS;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_are_read_and_bad_entries_left_out() {
        assert_eq!(parse(""), [0; N], "unset or empty: nothing");
        assert_eq!(parse("submit:2000"), [2000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            parse("submit:1, list:2,title:3 , titlecall:4,send:5,ask:6,card:7,card2:8,card2w:9"),
            [1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(parse("card2:4000"), [0, 0, 0, 0, 0, 0, 0, 4000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(parse("CARD2W:4000"), [0, 0, 0, 0, 0, 0, 0, 0, 4000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // Unknown place, no value, not a number, negative, no colon: left out.
        assert_eq!(parse("disk:5,list:,ask:x,send:-3,title,card3:1,card:500"), [0, 0, 0, 0, 0, 0, 500, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // Case and the last of a place repeated.
        assert_eq!(parse("SUBMIT:10,submit:20"), [20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // The places per submission, flight, wait and asking job.
        assert_eq!(
            parse("submit-each:1,send-each:2,land-each:3,title-wait:4,ask-each:5"),
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 0, 0, 0, 0, 0, 0]
        );
        // Not taken for their per-frame namesakes, nor the other way round.
        assert_eq!(parse("site:300"), [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 300, 0, 0, 0, 0]);
        assert_eq!(parse("call:40"), [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 40, 0, 0, 0, 0, 0]);
        assert_eq!(parse("submit-each:7,ask:8"), [0, 0, 0, 0, 0, 8, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(parse("title-waits:1,each:2,land:3"), [0; N]);
        assert_eq!(parse("desc:300,call:4")[Place::Desc as usize], 300);
        // The long recordings' chunks, the heap's lock, the hand-offs to the wide threads.
        assert_eq!(
            parse("big:40000,heap:500,wide-each:90,list:7"),
            [0, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 40000, 500, 90]
        );
        assert_eq!(parse("wide:1,big-each:2"), [0; N]);
        assert_eq!([1, 2, 3, 4, 7, 8, 127, 128, 5000].map(size_class), [0, 1, 1, 2, 2, 3, 6, 7, 7]);
        assert_eq!(size_class(0), 0);
    }
}
