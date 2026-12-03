//! Diagnostic (`TIDEWALK_BACK_PROBE=1`; off unless asked for): does the
//! title's CPU ever read or write the memory that shaders write and we fetch
//! back? If it never does, that memory could stay on the card.
//!
//! A copy of a megabyte or more that shaders are declared to write
//! ([`declared`]) is watched: what of it lands in title memory that is
//! private and read-write ([`landed`]) has its whole 4 KiB pages made
//! no-access, armed. A fault on one (the first thing `crate::watch`'s
//! handler looks at: [`fault`]) is counted, read or write, the title's or
//! ours (a frame of our image among the first few of the faulting stack:
//! our copies call the C runtime's), the first addresses kept; then the page
//! is read-write again and the access is made again, so the title runs on as
//! without the probe.
//!
//! Our refresh opens what it reads of armed pages around itself and arms it
//! again after ([`ours`]); our own writes into title memory, the landings
//! and the kernel's file reads, open them first (`crate::watch::writing`,
//! `kernel_writing`), and the landing arms them again. Any other access of
//! ours faults, is counted as ours, and leaves the page open until the next
//! landing there.
//!
//! A probe, not a fast path: protection calls at every landing and refresh,
//! a fault for every page touched. Only with safe copies (`TIDEWALK_SAFE_COPY`,
//! on by default): a copy through the kernel fails on an armed page instead
//! of faulting. What the kernel reads or writes there on the title's behalf
//! with nobody telling (a system call given such a buffer) fails the same
//! way, and is not counted. Not with `crate::watch::unseen_writers`, whose
//! writes would fail on armed pages.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;

/// The unit armed: the kernel's page.
const PAGE: usize = 4096;
/// How many distinct addresses are kept, of each kind.
const KEPT: usize = 16;
/// Frames of a faulting stack looked through for ours.
const FRAMES: usize = 8;

/// See the file; checked where pages are armed, so turned off it lets what
/// is armed run out.
pub(crate) fn on() -> bool {
    let asked = crate::asked_for!("TIDEWALK_BACK_PROBE");
    if asked && (!crate::safecopy::on() || crate::watch::unseen_writers()) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!("TIDEWALK_BACK_PROBE=1 refused: it needs safe copies (TIDEWALK_SAFE_COPY) and nothing that writes title memory unseen (TIDEWALK_INPLACE, TIDEWALK_DSTORAGE_IO=direct)");
        });
        return false;
    }
    asked
}

// The counts since the start ([`COUNTS`]).
const TITLE_READS: usize = 0;
const TITLE_WRITES: usize = 1;
const OURS: usize = 2;
/// Pieces landed and armed, and their bytes.
const PIECES: usize = 3;
const BYTES: usize = 4;
/// Pages opened around our refreshes ([`ours`]).
const AROUND: usize = 5;
const COUNTERS: usize = 6;

/// Which count a fault goes to: ours whatever it was, else the title's
/// read or write.
fn counter(ours: bool, write: bool) -> usize {
    match (ours, write) {
        (true, _) => OURS,
        (false, false) => TITLE_READS,
        (false, true) => TITLE_WRITES,
    }
}

static COUNTS: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];
/// [`COUNTS`] at the last line.
static LAST: Mutex<[u64; COUNTERS]> = Mutex::new([0; COUNTERS]);

/// The first [`KEPT`] distinct addresses: of the title's faulting code, of
/// the data it faulted on, and of our code that faulted (the first frame of
/// ours). Fixed arrays: noted in the fault handler.
struct Book {
    lists: [[usize; KEPT]; 3],
    n: [usize; 3],
}

const CODE: usize = 0;
const DATA: usize = 1;
const OUR_CODE: usize = 2;

impl Book {
    const fn new() -> Book {
        Book { lists: [[0; KEPT]; 3], n: [0; 3] }
    }

    /// Keeps `at` in list `which`, if it is new and there is room.
    fn keep(&mut self, which: usize, at: usize) {
        let n = self.n[which];
        if n < KEPT && !self.lists[which][..n].contains(&at) {
            self.lists[which][n] = at;
            self.n[which] = n + 1;
        }
    }

    fn list(&self, which: usize) -> String {
        self.lists[which][..self.n[which]].iter().map(|x| format!("{x:#x}")).collect::<Vec<_>>().join(" ")
    }
}

struct Armed {
    /// Pages (by number) no-access by our hand now.
    now: BTreeSet<usize>,
    /// Pages ever armed and not forgotten: a fault on one that another
    /// thread opened after this one faulted is made again.
    ever: BTreeSet<usize>,
    /// The copies shaders write, by address: bytes ([`declared`]).
    declared: BTreeMap<usize, usize>,
    book: Book,
}

/// Changed with protections only, never with title memory touched: a fault
/// waits for it in the handler.
static ARMED: Mutex<Armed> =
    Mutex::new(Armed { now: BTreeSet::new(), ever: BTreeSet::new(), declared: BTreeMap::new(), book: Book::new() });

fn armed() -> std::sync::MutexGuard<'static, Armed> {
    ARMED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Not zero once anything was armed: before that every fault is let by.
static EVER: AtomicUsize = AtomicUsize::new(0);

/// Whether anything was ever armed.
pub(crate) fn any() -> bool {
    EVER.load(Ordering::Acquire) != 0
}

/// Our image: first and end, learnt before the first page is armed (the
/// handler only reads them).
static IMAGE: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

fn learn_image() {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW,
    };
    if IMAGE[1].load(Ordering::Acquire) != 0 {
        return;
    }
    let mut module = std::ptr::null_mut();
    // SAFETY: looks up the module holding this function, no reference.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            learn_image as *const () as *const u16,
            &mut module,
        )
    } != 0;
    if !found {
        return;
    }
    let base = module as usize;
    // SAFETY: a mapped image: its headers are there (the DOS header's offset
    // of the PE header, and that header's size of the image).
    let size = unsafe {
        let pe = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((pe + 0x50) as *const u32).read_unaligned() as usize
    };
    IMAGE[0].store(base, Ordering::Relaxed);
    IMAGE[1].store(base + size, Ordering::Release);
}

/// The unwinder and `RtlCaptureContext` want a 16-byte aligned context.
#[repr(C, align(16))]
struct Aligned(CONTEXT);

/// The first frame of `context`'s stack, among the first [`FRAMES`], whose
/// code lies in `image` (first, end); `None` if there is none.
fn ours_in(context: &CONTEXT, image: (usize, usize)) -> Option<usize> {
    use windows_sys::Win32::System::Diagnostics::Debug::{RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER};
    let mut aligned = Aligned(*context);
    let c = &mut aligned.0;
    for _ in 0..FRAMES {
        let pc = c.Rip as usize;
        if (image.0..image.1).contains(&pc) {
            return Some(pc);
        }
        if pc == 0 || c.Rsp == 0 {
            return None;
        }
        let mut base = 0u64;
        // SAFETY: a look into the loaded modules' tables.
        let entry = unsafe { RtlLookupFunctionEntry(c.Rip, &mut base, std::ptr::null_mut()) };
        if entry.is_null() {
            // A leaf: its return address is at the top of the stack.
            // SAFETY: the faulting thread's own stack.
            c.Rip = unsafe { (c.Rsp as *const u64).read() };
            c.Rsp += 8;
        } else {
            let (mut data, mut frame) = (std::ptr::null_mut(), 0u64);
            // SAFETY: unwinds our copy of the context, reading the thread's
            // stack.
            unsafe { RtlVirtualUnwind(UNW_FLAG_NHANDLER, base, c.Rip, entry, c, &mut data, &mut frame, std::ptr::null_mut()) };
        }
    }
    None
}

/// Runs of consecutive pages (in order): first page and how many.
fn runs(pages: impl IntoIterator<Item = usize>) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for page in pages {
        match runs.last_mut() {
            Some((first, n)) if *first + *n == page => *n += 1,
            _ => runs.push((page, 1)),
        }
    }
    runs
}

/// Sets `n` pages from `first` on to `how`; whether the host did.
fn protect(first: usize, n: usize, how: u32) -> bool {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    let mut old = 0;
    // SAFETY: a protection change of title memory whose bytes stay as they are.
    unsafe { VirtualProtect((first * PAGE) as *const _, n * PAGE, how, &mut old) != 0 }
}

/// The host's look at `at`.
fn query(at: usize) -> Option<windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    (n != 0).then_some(info)
}

/// Whether pages `[first, first + n)` are committed private memory, all of
/// it read-write: memory the guards never touch (they guard views), whose
/// protection we may take and give back.
fn armable(first: usize, n: usize) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_PRIVATE, PAGE_READWRITE};
    query(first * PAGE).is_some_and(|i| {
        i.State == MEM_COMMIT
            && i.Type == MEM_PRIVATE
            && i.Protect == PAGE_READWRITE
            && i.BaseAddress as usize + i.RegionSize >= (first + n) * PAGE
    })
}

/// Whether `at` is still as we left it: committed private memory,
/// no-access. Else it was given up or changed since, and not ours to open.
fn still_armed(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_PRIVATE, PAGE_NOACCESS};
    query(at).is_some_and(|i| i.State == MEM_COMMIT && i.Type == MEM_PRIVATE && i.Protect == PAGE_NOACCESS)
}

/// Shaders are declared to write a copy of `len` bytes (a megabyte or more)
/// at `start`: what of it lands from now on is armed.
pub(crate) fn declared(start: usize, len: usize) {
    if !on() {
        return;
    }
    learn_image();
    crate::watch::install();
    let mut a = armed();
    let n = a.declared.entry(start).or_insert(0);
    *n = (*n).max(len);
}

/// The part of `[at, end)` inside a declared copy, if any (copies do not
/// overlap in what matters here: the first that holds `at` is taken).
fn inside(declared: &BTreeMap<usize, usize>, at: usize, end: usize) -> Option<(usize, usize)> {
    let (&a, &n) = declared.range(..=at).next_back().filter(|&(&a, &n)| at < a + n)?;
    Some((at.max(a), end.min(a + n)))
}

/// What shaders wrote landed in title memory `[at, at + len)`: its whole
/// pages that lie in a declared copy are armed, with the probe on, where
/// the memory is [`armable`].
pub(crate) fn landed(at: usize, len: usize) {
    if !on() {
        return;
    }
    let mut a = armed();
    let Some((from, to)) = inside(&a.declared, at, at.saturating_add(len)) else {
        return;
    };
    let (first, last) = (from.div_ceil(PAGE), to / PAGE);
    if first >= last {
        return;
    }
    COUNTS[PIECES].fetch_add(1, Ordering::Relaxed);
    COUNTS[BYTES].fetch_add(((last - first) * PAGE) as u64, Ordering::Relaxed);
    let new: Vec<usize> = (first..last).filter(|page| !a.now.contains(page)).collect();
    arm_held(&mut a, new);
}

/// Arms `pages` (in order) that are [`armable`], the lock held: a fault in
/// between waits for it and finds them armed.
fn arm_held(a: &mut Armed, pages: Vec<usize>) {
    use windows_sys::Win32::System::Memory::PAGE_NOACCESS;
    for (first, n) in runs(pages) {
        if armable(first, n) && protect(first, n, PAGE_NOACCESS) {
            a.now.extend(first..first + n);
            a.ever.extend(first..first + n);
            EVER.store(1, Ordering::Release);
        }
    }
}

/// Opens what is armed of `[from, to)`: its pages, in order.
fn open(a: &mut Armed, from: usize, to: usize) -> Vec<usize> {
    use windows_sys::Win32::System::Memory::PAGE_READWRITE;
    let pages: Vec<usize> = a.now.range(from / PAGE..to.div_ceil(PAGE)).copied().collect();
    for (first, n) in runs(pages.iter().copied()) {
        // (Given up since, the host refuses: nothing to open.)
        protect(first, n, PAGE_READWRITE);
    }
    for page in &pages {
        a.now.remove(page);
    }
    pages
}

/// We are about to write title memory `[at, at + len)`, or have the kernel
/// write it: what is armed of it is opened, and stays so.
pub(crate) fn disarm(at: usize, len: usize) {
    if EVER.load(Ordering::Acquire) == 0 || len == 0 {
        return;
    }
    open(&mut armed(), at, at.saturating_add(len));
}

/// Title memory `[at, at + len)` is freed or given up: what is armed of it
/// is opened, and nothing there is the probe's any more.
pub(crate) fn forget(at: usize, len: usize) {
    if EVER.load(Ordering::Acquire) == 0 || len == 0 {
        return;
    }
    let end = at.saturating_add(len);
    let mut a = armed();
    open(&mut a, at, end);
    let ever: Vec<usize> = a.ever.range(at / PAGE..end.div_ceil(PAGE)).copied().collect();
    for page in ever {
        a.ever.remove(&page);
    }
    let gone: Vec<usize> = a.declared.range(..end).filter(|&(&s, &n)| s + n > at).map(|(&s, _)| s).collect();
    for start in gone {
        a.declared.remove(&start);
    }
}

/// What [`ours`] opened: armed again when dropped.
pub(crate) struct Opened(Vec<usize>);

/// Our refresh is about to read title memory `[from, to)`: what is armed of
/// it is open until what this returns is dropped, then armed again. (A
/// title access meanwhile goes uncounted.)
pub(crate) fn ours(from: usize, to: usize) -> Opened {
    if EVER.load(Ordering::Acquire) == 0 || from >= to {
        return Opened(Vec::new());
    }
    let pages = open(&mut armed(), from, to);
    COUNTS[AROUND].fetch_add(pages.len() as u64, Ordering::Relaxed);
    Opened(pages)
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        let mut a = armed();
        // (A landing may have armed some since, or a free forgotten them.)
        let back: Vec<usize> = self.0.iter().copied().filter(|page| !a.now.contains(page) && a.ever.contains(page)).collect();
        arm_held(&mut a, back);
    }
}

/// The fault handler's look (before anything else of it): an access at
/// `at` (`write` or a read) faulted, in `context`. True if it was an armed
/// page, now counted and open again, or one another thread opened since:
/// the access is made again. False: not the probe's.
pub(crate) fn fault(at: usize, write: bool, context: &CONTEXT) -> bool {
    use windows_sys::Win32::System::Memory::PAGE_READWRITE;
    if EVER.load(Ordering::Acquire) == 0 {
        return false;
    }
    let page = at / PAGE;
    let mut a = armed();
    if !a.now.contains(&page) {
        return a.ever.contains(&page) && crate::watch::writable(at);
    }
    if !still_armed(at) {
        a.now.remove(&page);
        return false;
    }
    if !protect(page, 1, PAGE_READWRITE) {
        return false;
    }
    a.now.remove(&page);
    let image = (IMAGE[0].load(Ordering::Relaxed), IMAGE[1].load(Ordering::Acquire));
    let ours = ours_in(context, image);
    COUNTS[counter(ours.is_some(), write)].fetch_add(1, Ordering::Relaxed);
    match ours {
        Some(code) => a.book.keep(OUR_CODE, code),
        None => {
            a.book.keep(CODE, context.Rip as usize);
            a.book.keep(DATA, at);
        }
    }
    true
}

/// The frame line's words on the probe, per frame and since the start;
/// `None` with it off and nothing ever armed.
pub(crate) fn line(frames: f64) -> Option<String> {
    if EVER.load(Ordering::Acquire) == 0 && !on() {
        return None;
    }
    let now: [u64; COUNTERS] = std::array::from_fn(|i| COUNTS[i].load(Ordering::Relaxed));
    let d: [f64; COUNTERS] = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::array::from_fn(|i| now[i].saturating_sub(last[i]) as f64 / frames.max(1.0));
        *last = now;
        d
    };
    let a = armed();
    Some(format!(
        "the probe of fetched-back memory (TIDEWALK_BACK_PROBE=1): {} ranges shaders write of 1 MB or more, {:.1} MB; per frame \
         {:.1} pieces armed, {:.2} MB; {:.2} MB armed now; title faults per frame {:.2} reads, {:.2} writes, since the start {} \
         reads, {} writes; ours {:.1} per frame, {} since the start; {:.0} pages opened around our refreshes per frame; the \
         title's first code addresses: [{}]; their data addresses: [{}]; ours: [{}]",
        a.declared.len(),
        a.declared.values().sum::<usize>() as f64 / 1e6,
        d[PIECES],
        d[BYTES] / 1e6,
        (a.now.len() * PAGE) as f64 / 1e6,
        d[TITLE_READS],
        d[TITLE_WRITES],
        now[TITLE_READS],
        now[TITLE_WRITES],
        d[OURS],
        now[OURS],
        d[AROUND],
        a.book.list(CODE),
        a.book.list(DATA),
        a.book.list(OUR_CODE),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faults_go_to_ours_or_the_title_s_reads_and_writes() {
        assert_eq!(counter(true, false), OURS);
        assert_eq!(counter(true, true), OURS);
        assert_eq!(counter(false, false), TITLE_READS);
        assert_eq!(counter(false, true), TITLE_WRITES);
    }

    #[test]
    fn the_first_sixteen_distinct_addresses_are_kept() {
        let mut book = Book::new();
        book.keep(CODE, 7);
        book.keep(CODE, 7);
        book.keep(DATA, 100);
        book.keep(DATA, 101);
        assert_eq!((book.list(CODE), book.list(DATA)), ("0x7".to_string(), "0x64 0x65".to_string()));
        for i in 0..40 {
            book.keep(CODE, 10 + i);
        }
        assert_eq!(book.n[CODE], KEPT);
        assert_eq!(book.lists[CODE][KEPT - 1], 10 + KEPT - 2, "the first ones, not the last");
        assert_eq!(book.n[OUR_CODE], 0);
    }

    #[test]
    fn pages_go_by_runs_and_landings_by_the_copy_they_are_in() {
        assert!(runs([]).is_empty());
        assert_eq!(runs([3, 4, 5, 9, 11, 12]), [(3, 3), (9, 1), (11, 2)]);
        let declared = BTreeMap::from([(0x10000, 0x20000)]);
        assert_eq!(inside(&declared, 0x8000, 0x12000), None, "begins before it");
        assert_eq!(inside(&declared, 0x12000, 0x40000), Some((0x12000, 0x30000)), "cut at its end");
        assert_eq!(inside(&declared, 0x30000, 0x31000), None);
    }

    /// Our frame is found on a stack that runs through our code; none in
    /// an image range that holds nothing of it.
    #[test]
    fn a_frame_of_ours_is_found_on_the_stack() {
        use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureContext;
        learn_image();
        let image = (IMAGE[0].load(Ordering::Relaxed), IMAGE[1].load(Ordering::Relaxed));
        assert!(image.0 != 0 && image.0 < image.1);
        // SAFETY: zeroed is a valid CONTEXT; filled in for this thread.
        let mut c: Aligned = unsafe { std::mem::zeroed() };
        // SAFETY: room for this thread's context.
        unsafe { RtlCaptureContext(&mut c.0) };
        assert!(ours_in(&c.0, image).is_some());
        assert_eq!(ours_in(&c.0, (1, 2)), None);
    }

    /// An armed page faults into the handler, which counts the access (ours
    /// here: the test's code) and opens the page; the access is made. A
    /// refresh opens what it reads and arms it again; our own writes open
    /// it for good, and a free forgets it. The data is as it was throughout.
    #[test]
    fn armed_pages_fault_once_and_are_opened_and_armed_again_around_ours() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        learn_image();
        crate::watch::install();
        // SAFETY: a fresh allocation of ours, freed at the end.
        let p = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(p, 0);
        // SAFETY: committed read-write.
        unsafe { ((p + PAGE + 1) as *mut u8).write(5) };
        let first = p / PAGE;
        arm_held(&mut armed(), vec![first, first + 1, first + 2]);
        assert!([0, 1, 2].iter().all(|&i| still_armed(p + i * PAGE)));
        assert!(!still_armed(p + 3 * PAGE), "not armed");
        let [ours_before, reads_before] = [OURS, TITLE_READS].map(|i| COUNTS[i].load(Ordering::Relaxed));
        // SAFETY: armed: the handler opens it and the read is made again.
        assert_eq!(unsafe { ((p + PAGE + 1) as *const u8).read_volatile() }, 5);
        assert_eq!(COUNTS[OURS].load(Ordering::Relaxed) - ours_before, 1);
        assert_eq!(COUNTS[TITLE_READS].load(Ordering::Relaxed), reads_before, "ours, not the title's");
        assert!(!still_armed(p + PAGE) && still_armed(p) && still_armed(p + 2 * PAGE));
        // SAFETY: as above, a write.
        unsafe { (p as *mut u8).write_volatile(9) };
        assert_eq!(COUNTS[OURS].load(Ordering::Relaxed) - ours_before, 2);
        assert!(!still_armed(p));
        // Around a refresh: no fault, armed again after.
        {
            let _open = ours(p, p + 4 * PAGE);
            assert!(!still_armed(p + 2 * PAGE));
            // SAFETY: open now.
            assert_eq!(unsafe { ((p + 2 * PAGE) as *const u8).read_volatile() }, 0);
        }
        assert!(still_armed(p + 2 * PAGE) && !still_armed(p) && !still_armed(p + PAGE));
        assert_eq!(COUNTS[OURS].load(Ordering::Relaxed) - ours_before, 2);
        // Our write: open, and it stays so.
        disarm(p + 2 * PAGE, 1);
        assert!(!still_armed(p + 2 * PAGE));
        // A free: forgotten, and not armed again by a refresh that read it.
        arm_held(&mut armed(), vec![first + 3]);
        let open = ours(p, p + 4 * PAGE);
        forget(p, 4 * PAGE);
        drop(open);
        assert!((0..4).all(|i| !still_armed(p + i * PAGE)));
        assert!(!armed().ever.contains(&(first + 3)));
        // SAFETY: committed read-write again.
        assert_eq!(unsafe { [(p as *const u8).read(), ((p + PAGE + 1) as *const u8).read()] }, [9, 5]);
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }
}
