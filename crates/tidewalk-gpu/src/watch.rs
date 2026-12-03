//! Which title memory the title wrote since a host copy took it (decision
//! 0007, "Copies of title memory"). The runtime reserves title GPU memory
//! with write watching (`tidewalk-hle` xmem), so the kernel keeps a dirty bit
//! per 4 KiB page; asking for a range's written pages also clears them. Host
//! copies of the same memory can overlap (nested buffers, textures in
//! buffers), so what one asks is kept here for the others: a journal of
//! each page's last write, numbered by the asking.
//!
//! Physical-page views (xmem's sections) cannot be write-watched. There a
//! copy leaves each 64 KiB block it took read-only, and our vectored handler
//! takes the first write to it: it notes the block as written and gives the
//! write access back. The runtime tells us when it maps or unmaps views
//! ([`title_memory_remapped`]), which resets their protection. Blocks found
//! wholly uncommitted are skipped while they remain so; one query can
//! confirm a whole region, including ordinary reservations between views.
//!
//! The title shows one physical page at several addresses, and writes it
//! through one while the card reads it at another. So a block is clean, and
//! known by its bit, only while every view of its page is read-only
//! ([`cover`]): a write through any of them faults, opens them all and takes
//! clean and bit from all of them ([`open`]). A view mapped anew of a page
//! that is guarded elsewhere has the others looked at again
//! ([`views_mapped`]). What we write ourselves is told at one address and
//! counts at all ([`writing`], [`landed_beside`], [`wrote`]). Not so for a
//! page shown in more than [`MANY_VIEWS`] places (what the title shows where
//! it has nothing). `TIDEWALK_VIEW_GUARD=0`: each address for itself, as
//! before.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Bound, RangeBounds};
use std::sync::{Condvar, Mutex, RwLock};

/// The unit tracked and copied: 64 KiB, the console's page (the kernel's
/// 4 KiB pages fold into it). Finer units made the checks of the world's
/// big buffers cost more than the copies they saved.
pub(crate) const PAGE: usize = 64 << 10;
/// The kernel's page, the unit of its answers.
const KERNEL_PAGE: usize = 4096;

/// The parts of a page.
const PARTS: usize = PAGE / KERNEL_PAGE;
/// All of them.
const WHOLE: u16 = u16::MAX;

/// Whether the parts of a page that the kernel names are kept, and a refresh
/// copies those (`TIDEWALK_PAGE_PARTS=0`: the 64 KiB page, as before).
///
/// The kernel says which 4 KiB pages were written, and a copy took the 64 KiB
/// around each: 29 MB a frame written so were most of 114 MB copied, and as
/// much sent up and hashed again on the card (session play-1125-0203, run
/// cpu-2). What is checked is as before, a page.
fn parts_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TIDEWALK_PAGE_PARTS").is_none_or(|v| v != "0"))
}

impl Journal {
    /// Page `page` was found written by asking `now`: the parts in `parts`
    /// (a bit each). The asking that found it written before (0: none).
    fn note(&mut self, page: usize, parts: u16, now: u64) -> u64 {
        let before = self.written.insert(page, now).unwrap_or(0);
        if self.sync_epochs {
            WRITTEN_EPOCHS.set(page, now);
        }
        moved(page * PAGE, (page + 1) * PAGE);
        if parts == WHOLE || !parts_on() {
            self.parts.remove(&page);
            return before;
        }
        let all = self.parts.entry(page).or_insert([before; PARTS]);
        for (k, at) in all.iter_mut().enumerate() {
            if parts >> k & 1 != 0 {
                *at = now;
            }
        }
        before
    }

    /// The parts of `page` written by an asking after `taken`.
    fn parts_since(&self, page: usize, taken: u64) -> u16 {
        match self.parts.get(&page) {
            Some(all) => all.iter().enumerate().filter(|(_, at)| **at > taken).fold(0, |m, (k, _)| m | 1 << k),
            None => WHOLE,
        }
    }
}

/// Whether `TIDEWALK_REFRESH_SEEN` (`crate::shadow::refresh_seen`) may be on in
/// this run: only then are the counts below raised, as they must be whenever
/// it is on, and while `TIDEWALK_AB` turns it off too (records made while on
/// are trusted again when it comes back).
pub(crate) fn seen_may() -> bool {
    static MAY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *MAY.get_or_init(|| {
        #[cfg(any(feature = "diagnostics", feature = "ab"))]
        if crate::ab::bit("TIDEWALK_REFRESH_SEEN").is_some() {
            return true;
        }
        cfg!(test) || crate::switch::on("TIDEWALK_REFRESH_SEEN")
    })
}

/// Per 4 MiB of the address space (folded into the table: two places that
/// share a count only see each other's changes), a count raised after each
/// change that can make [`nothing_new`] of a range there say no where it said
/// yes: a write noted in the journal ([`Journal::note`]), a block that is no
/// longer known clean by its bits ([`PUBLISHED`] unset, [`BESIDE`] set).
/// Raised after the change: who reads the count after it sees the change.
static MOVED: [std::sync::atomic::AtomicU64; MOVED_LEN] = [const { std::sync::atomic::AtomicU64::new(0) }; MOVED_LEN];
const MOVED_SHIFT: usize = 22;
const MOVED_LEN: usize = 1 << 14;

fn moved(start: usize, end: usize) {
    if !seen_may() {
        return;
    }
    let (first, last) = (start >> MOVED_SHIFT, end.max(start + 1).saturating_sub(1) >> MOVED_SHIFT);
    for region in first..=last.min(first + MOVED_LEN - 1) {
        MOVED[region & (MOVED_LEN - 1)].fetch_add(1, std::sync::atomic::Ordering::Release);
    }
}

/// The sum of [`MOVED`]'s counts over `[start, end)`: as long as it is the
/// same, none of them was raised.
pub(crate) fn moved_in(start: usize, end: usize) -> u64 {
    let (first, last) = (start >> MOVED_SHIFT, end.max(start + 1).saturating_sub(1) >> MOVED_SHIFT);
    (first..=last.min(first + MOVED_LEN - 1))
        .map(|region| MOVED[region & (MOVED_LEN - 1)].load(std::sync::atomic::Ordering::Acquire))
        .fold(0, u64::wrapping_add)
}

/// Raised (with the journal held alone) after each change of the asking
/// ahead's ranges (`Journal::ahead`), and after memory is [`disown`]ed: what
/// [`ahead_holds`] and [`owners_moved`] read.
static AHEAD_MOVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static OWNERS_MOVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn ahead_moved() {
    if seen_may() {
        AHEAD_MOVED.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
}

pub(crate) fn owners_moved() -> u64 {
    OWNERS_MOVED.load(std::sync::atomic::Ordering::Acquire)
}

/// Whether `[start, end)` lies in the ranges asked ahead, as [`nothing_new`]
/// asks it, from this thread's copy of them, taken anew when they changed.
pub(crate) fn ahead_holds(start: usize, end: usize) -> bool {
    use std::sync::atomic::Ordering::{Acquire, Relaxed};
    thread_local! {
        static AHEAD: std::cell::RefCell<(u64, Vec<(usize, usize)>)> = const { std::cell::RefCell::new((u64::MAX, Vec::new())) };
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    AHEAD.with_borrow_mut(|(at, ahead)| {
        if AHEAD_MOVED.load(Acquire) != *at {
            let j = journal();
            // (Read with the journal held: no change of the ranges is half done.)
            *at = AHEAD_MOVED.load(Relaxed);
            ahead.clear();
            ahead.extend_from_slice(&j.ahead);
        }
        ahead_contains(ahead, first, last)
    })
}

/// Of the pages of a copy that were written after it took them (page number,
/// the asking it took the page at): the parts to take again, a bit for each
/// 4 KiB, in the same order.
pub(crate) fn parts_written(pages: &[(usize, u64)]) -> Vec<u16> {
    if pages.is_empty() {
        return Vec::new();
    }
    let j = journal();
    pages.iter().map(|&(page, taken)| j.parts_since(page, taken)).collect()
}

/// Consecutive written 4 KiB parts within one 64 KiB page, in address order.
pub(crate) fn part_runs(parts: u16) -> impl Iterator<Item = (usize, usize)> {
    // Widen so clearing a run ending at bit 16 is an ordinary shift.
    let mut remaining = u32::from(parts);
    std::iter::from_fn(move || {
        if remaining == 0 {
            return None;
        }
        let first = remaining.trailing_zeros();
        let shifted = remaining >> first;
        let end = if shifted & 2 == 0 {
            remaining &= remaining - 1;
            first + 1
        } else {
            let end = first + shifted.trailing_ones();
            remaining &= u32::MAX << end;
            end
        };
        Some((first as usize, end as usize))
    })
}

/// Numbers the askings; 0 is "never". Counted up with the journal held
/// (shared will do: what notes an answer holds it alone).
static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_asking() -> u64 {
    ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// Page ranges `(first, last)` of memory of ours that only its owner writes,
/// and whose owner tells every write ([`owner_wrote`]): the kernel is not
/// asked about them, the journal alone answers.
///
/// The arenas of title memory by address (`crate::memory`) are such memory:
/// 64 MiB each, 18-21 of them with the title's ray tracing on, and every
/// list that reaches them refreshes all of them whole. Asked of the kernel
/// that was 5-9 GB of page tables walked a frame, 6.5-11 ms of the
/// submitting thread (i7-13700K, the office and the boat of the opening;
/// the time follows the megabytes, not the number of askings), to find the
/// few pages `crate::memory` itself had just written.
static OWNED: RwLock<Vec<(usize, usize)>> = RwLock::new(Vec::new());

/// Whether memory of ours is taken out of the kernel's askings when its
/// owner tells its writes (`TIDEWALK_MEMORY_OWNED=0`: asked of the kernel, as
/// before).
fn owned_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TIDEWALK_MEMORY_OWNED").is_none_or(|v| v != "0"))
}

/// `[start, start + len)` (whole pages) is written by its owner alone from
/// here on, and every write of it is told with [`owner_wrote`], after the
/// bytes are in. Whether it was taken: if not, the kernel goes on answering.
pub(crate) fn own(start: usize, len: usize) -> bool {
    if !owned_on() || len == 0 || !start.is_multiple_of(PAGE) || !len.is_multiple_of(PAGE) {
        return false;
    }
    let mut owned = OWNED.write().unwrap_or_else(|e| e.into_inner());
    owned.push((start / PAGE, (start + len) / PAGE));
    true
}

/// [`own`] undone: the memory is given back.
pub(crate) fn disown(start: usize) {
    let mut owned = OWNED.write().unwrap_or_else(|e| e.into_inner());
    owned.retain(|r| r.0 != start / PAGE);
    if seen_may() {
        OWNERS_MOVED.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
}

/// Whether the pages `[first, last)` lie in one range that is [`own`]ed.
fn owned(first: usize, last: usize) -> bool {
    let owned = OWNED.read().unwrap_or_else(|e| e.into_inner());
    owned_in(&owned, first, last)
}

#[inline]
fn owned_in(owned: &[(usize, usize)], first: usize, last: usize) -> bool {
    owned.iter().any(|&(a, b)| a <= first && last <= b)
}

fn owned_snapshot() -> Vec<(usize, usize)> {
    OWNED.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The owner of memory wrote `[at, at + len)` of it: noted as a write found
/// by an asking of its own, so the refreshes that follow copy it. For memory
/// that is not [`own`]ed this is [`wrote`].
///
/// Called after the bytes are in. A copy that began before them took its
/// asking's number before this one was counted, so it finds the pages
/// written since and takes them again; one that began after has the bytes.
pub(crate) fn owner_wrote(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let (first, last) = (at / PAGE, (at + len).div_ceil(PAGE));
    if !owned(first, last) {
        return wrote(at, len);
    }
    let mut j = journal_mut();
    let now = next_asking();
    // As in `wrote`: what is copied from now on is copied after this write.
    if j.kept {
        j.ahead_asked = now;
    }
    for page in first..last {
        let (from, to) = (at.max(page * PAGE) - page * PAGE, (at + len).min((page + 1) * PAGE) - page * PAGE);
        let (a, b) = (from / KERNEL_PAGE, to.div_ceil(KERNEL_PAGE));
        let parts = if b - a >= PARTS { WHOLE } else { (((1u32 << (b - a)) - 1) << a) as u16 };
        j.note(page, parts, now);
    }
}

/// A title-memory range whose changed pages another subsystem needs to read.
pub(crate) struct Tracked {
    start: usize,
    end: usize,
    seen: Mutex<BTreeMap<usize, u64>>,
}

/// Tracks a runtime GPU-memory range, including physical-page views when
/// `views` is true. Other process memory is not tracked.
pub(crate) fn track(start: usize, len: usize, views: bool) -> Option<Tracked> {
    let end = start.checked_add(len)?;
    if len == 0 || writes(start, end, views).is_none() {
        return None;
    }
    Some(Tracked {
        start,
        end,
        seen: Mutex::default(),
    })
}

struct Journal {
    /// Page number → the asking that last found it written.
    written: BTreeMap<usize, u64>,
    /// The same for each of a page's sixteen parts ([`KERNEL_PAGE`]), where
    /// the parts are known ([`parts_on`]); a page that is not here was
    /// written whole, as far as anyone knows.
    parts: std::collections::HashMap<usize, [u64; PARTS], std::hash::BuildHasherDefault<PageHash>>,
    /// Page ranges asked ahead for a submission's refreshes ([`ask_ahead`])
    /// and the asking that did: `writes` answers for a range inside one
    /// from the journal, without another kernel call.
    ahead: Vec<(usize, usize)>,
    ahead_asked: u64,
    /// The ahead asking stands for a whole submission ([`ask_once`]): no
    /// other ahead asking is made, and `ahead` stays, until
    /// [`ask_once_end`].
    kept: bool,
    /// Mirror writes into lock-free [`WRITTEN_EPOCHS`] (true for global `JOURNAL`, false for isolated unit tests).
    sync_epochs: bool,
}

/// Lock-free mirror of [`Journal::kept`] so callers can skip redundant `ask_ahead`/`ask_ahead_done` locks.
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the submission's one asking ([`ask_once`]) currently stands.
pub(crate) fn is_kept() -> bool {
    KEPT.load(std::sync::atomic::Ordering::Acquire)
}

/// Snapshot of the current `ahead` page ranges into a reusable buffer so
/// batched `nothing_new_with` checks avoid locking [`JOURNAL`] or allocating.
pub(crate) fn ahead_snapshot_into(out: &mut Vec<(usize, usize)>) {
    out.clear();
    out.extend_from_slice(&journal().ahead);
}

/// 3-level lock-free page-write epoch table mirroring [`Journal::written`] for 128 TiB of 64 KiB pages.
/// Level 0: 32,768 × 4 GiB; Level 1: 64 × 64 MiB; Level 2: 1,024 × 64 KiB.
struct PageEpochs([std::sync::atomic::AtomicPtr<EpochMid>; PageEpochs::L0_LEN]);

type EpochLeaf = [std::sync::atomic::AtomicU64; PageEpochs::L2_LEN];
type EpochMid = [std::sync::atomic::AtomicPtr<EpochLeaf>; PageEpochs::L1_LEN];

impl PageEpochs {
    const L0_LEN: usize = 1 << 15;
    const L1_LEN: usize = 1 << 6;
    const L2_LEN: usize = 1 << 10;
    const L1_SHIFT: usize = 10;
    const L0_SHIFT: usize = 16;
    const MAX_PAGES: usize = Self::L0_LEN * Self::L1_LEN * Self::L2_LEN;

    const fn new() -> Self {
        Self([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Self::L0_LEN])
    }

    fn set(&self, page: usize, now: u64) {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Release};
        let l0 = page >> Self::L0_SHIFT;
        let Some(slot0) = self.0.get(l0) else {
            return;
        };
        let mut mid_ptr = slot0.load(Acquire);
        if mid_ptr.is_null() {
            let fresh = Box::into_raw(Box::new([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Self::L1_LEN]));
            match slot0.compare_exchange(std::ptr::null_mut(), fresh, AcqRel, Acquire) {
                Ok(_) => mid_ptr = fresh,
                Err(existing) => {
                    // SAFETY: allocated just above, lost race and not shared.
                    drop(unsafe { Box::from_raw(fresh) });
                    mid_ptr = existing;
                }
            }
        }
        // SAFETY: `mid_ptr` is non-null and permanently allocated.
        let mid = unsafe { &*mid_ptr };
        let l1 = (page >> Self::L1_SHIFT) & (Self::L1_LEN - 1);
        let slot1 = &mid[l1];
        let mut leaf_ptr = slot1.load(Acquire);
        if leaf_ptr.is_null() {
            let fresh = Box::into_raw(Box::new([const { std::sync::atomic::AtomicU64::new(0) }; Self::L2_LEN]));
            match slot1.compare_exchange(std::ptr::null_mut(), fresh, AcqRel, Acquire) {
                Ok(_) => leaf_ptr = fresh,
                Err(existing) => {
                    // SAFETY: allocated just above, lost race and not shared.
                    drop(unsafe { Box::from_raw(fresh) });
                    leaf_ptr = existing;
                }
            }
        }
        // SAFETY: `leaf_ptr` is non-null and permanently allocated.
        // Exclusive `JOURNAL` write lock serializes writers; plain Release store avoids x86 CAS loop.
        let leaf = unsafe { &*leaf_ptr };
        leaf[page & (Self::L2_LEN - 1)].store(now, Release);
    }

    fn all_within(&self, first: usize, last: usize, taken: &[std::sync::atomic::AtomicU64], ranged: u64) -> bool {
        use std::sync::atomic::Ordering::Acquire;
        if last > Self::MAX_PAGES {
            return false;
        }
        // Ultra-common fast path (~95% of buffers): single 64 KiB page.
        if last == first + 1 {
            let t = taken[0].load(Acquire).max(ranged);
            if t == 0 {
                return false;
            }
            let l0 = first >> Self::L0_SHIFT;
            let mid_ptr = self.0[l0].load(Acquire);
            if mid_ptr.is_null() {
                return true;
            }
            // SAFETY: non-null and permanently allocated.
            let mid = unsafe { &*mid_ptr };
            let leaf_ptr = mid[(first >> Self::L1_SHIFT) & (Self::L1_LEN - 1)].load(Acquire);
            if leaf_ptr.is_null() {
                return true;
            }
            // SAFETY: non-null and permanently allocated.
            let leaf = unsafe { &*leaf_ptr };
            let w = leaf[first & (Self::L2_LEN - 1)].load(Acquire);
            return w <= t;
        }
        if ranged == 0 && taken.iter().any(|at| at.load(Acquire) == 0) {
            return false;
        }
        let mut page = first;
        while page < last {
            let l0 = page >> Self::L0_SHIFT;
            let mid_ptr = self.0[l0].load(Acquire);
            if mid_ptr.is_null() {
                page = ((l0 + 1) << Self::L0_SHIFT).min(last);
                continue;
            }
            // SAFETY: non-null and permanently allocated.
            let mid = unsafe { &*mid_ptr };
            let l0_end = ((l0 + 1) << Self::L0_SHIFT).min(last);
            while page < l0_end {
                let l1 = (page >> Self::L1_SHIFT) & (Self::L1_LEN - 1);
                let l1_end = (((page >> Self::L1_SHIFT) + 1) << Self::L1_SHIFT).min(l0_end);
                let leaf_ptr = mid[l1].load(Acquire);
                if leaf_ptr.is_null() {
                    page = l1_end;
                    continue;
                }
                // SAFETY: non-null and permanently allocated.
                let leaf = unsafe { &*leaf_ptr };
                while page < l1_end {
                    let w = leaf[page & (Self::L2_LEN - 1)].load(Acquire);
                    if w != 0 {
                        let t = taken[page - first].load(Acquire).max(ranged);
                        if w > t {
                            return false;
                        }
                    }
                    page += 1;
                }
            }
        }
        true
    }

    fn collect_range(&self, first: usize, last: usize) -> Vec<(usize, u64)> {
        use std::sync::atomic::Ordering::Acquire;
        if first >= last || last > Self::MAX_PAGES {
            return Vec::new();
        }
        if last == first + 1 {
            let l0 = first >> Self::L0_SHIFT;
            let mid_ptr = self.0[l0].load(Acquire);
            if mid_ptr.is_null() {
                return Vec::new();
            }
            // SAFETY: non-null and permanently allocated.
            let mid = unsafe { &*mid_ptr };
            let leaf_ptr = mid[(first >> Self::L1_SHIFT) & (Self::L1_LEN - 1)].load(Acquire);
            if leaf_ptr.is_null() {
                return Vec::new();
            }
            // SAFETY: non-null and permanently allocated.
            let leaf = unsafe { &*leaf_ptr };
            let w = leaf[first & (Self::L2_LEN - 1)].load(Acquire);
            return if w != 0 { vec![(first, w)] } else { Vec::new() };
        }
        let mut out = Vec::new();
        let mut page = first;
        while page < last {
            let l0 = page >> Self::L0_SHIFT;
            let mid_ptr = self.0[l0].load(Acquire);
            if mid_ptr.is_null() {
                page = ((l0 + 1) << Self::L0_SHIFT).min(last);
                continue;
            }
            // SAFETY: non-null and permanently allocated.
            let mid = unsafe { &*mid_ptr };
            let l0_end = ((l0 + 1) << Self::L0_SHIFT).min(last);
            while page < l0_end {
                let l1 = (page >> Self::L1_SHIFT) & (Self::L1_LEN - 1);
                let l1_end = (((page >> Self::L1_SHIFT) + 1) << Self::L1_SHIFT).min(l0_end);
                let leaf_ptr = mid[l1].load(Acquire);
                if leaf_ptr.is_null() {
                    page = l1_end;
                    continue;
                }
                // SAFETY: non-null and permanently allocated.
                let leaf = unsafe { &*leaf_ptr };
                while page < l1_end {
                    let w = leaf[page & (Self::L2_LEN - 1)].load(Acquire);
                    if w != 0 {
                        out.push((page, w));
                    }
                    page += 1;
                }
            }
        }
        out
    }

    fn any_after(&self, first: usize, last: usize, since: u64) -> bool {
        use std::sync::atomic::Ordering::Acquire;
        if first >= last || last > Self::MAX_PAGES {
            return false;
        }
        if last == first + 1 {
            let l0 = first >> Self::L0_SHIFT;
            let mid_ptr = self.0[l0].load(Acquire);
            if mid_ptr.is_null() {
                return false;
            }
            // SAFETY: non-null and permanently allocated.
            let mid = unsafe { &*mid_ptr };
            let leaf_ptr = mid[(first >> Self::L1_SHIFT) & (Self::L1_LEN - 1)].load(Acquire);
            if leaf_ptr.is_null() {
                return false;
            }
            // SAFETY: non-null and permanently allocated.
            let leaf = unsafe { &*leaf_ptr };
            return leaf[first & (Self::L2_LEN - 1)].load(Acquire) > since;
        }
        let mut page = first;
        while page < last {
            let l0 = page >> Self::L0_SHIFT;
            let mid_ptr = self.0[l0].load(Acquire);
            if mid_ptr.is_null() {
                page = ((l0 + 1) << Self::L0_SHIFT).min(last);
                continue;
            }
            // SAFETY: non-null and permanently allocated.
            let mid = unsafe { &*mid_ptr };
            let l0_end = ((l0 + 1) << Self::L0_SHIFT).min(last);
            while page < l0_end {
                let l1 = (page >> Self::L1_SHIFT) & (Self::L1_LEN - 1);
                let l1_end = (((page >> Self::L1_SHIFT) + 1) << Self::L1_SHIFT).min(l0_end);
                let leaf_ptr = mid[l1].load(Acquire);
                if leaf_ptr.is_null() {
                    page = l1_end;
                    continue;
                }
                // SAFETY: non-null and permanently allocated.
                let leaf = unsafe { &*leaf_ptr };
                while page < l1_end {
                    if leaf[page & (Self::L2_LEN - 1)].load(Acquire) > since {
                        return true;
                    }
                    page += 1;
                }
            }
        }
        false
    }
}

static WRITTEN_EPOCHS: PageEpochs = PageEpochs::new();

/// Read by many threads at once (a submission's refreshes run on several),
/// written only to note an answer: the kernel is asked, and view memory
/// guarded, with the range held in [`ASKING`] and not under this lock. Under
/// one lock for all of it those threads ran one at a time: 22 of 96 looks at
/// the submitting thread, and one in six of those at the six threads beside
/// it, found it waiting for that lock (run pooloff1).
static JOURNAL: RwLock<Journal> = RwLock::new(Journal {
    written: BTreeMap::new(),
    parts: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
    ahead: Vec::new(),
    ahead_asked: 0,
    kept: false,
    sync_epochs: true,
});

fn journal() -> std::sync::RwLockReadGuard<'static, Journal> {
    if let Ok(j) = JOURNAL.try_read() {
        return j;
    }
    waited(1, || JOURNAL.read().unwrap_or_else(|e| e.into_inner()))
}

fn journal_mut() -> std::sync::RwLockWriteGuard<'static, Journal> {
    if let Ok(j) = JOURNAL.try_write() {
        return j;
    }
    waited(2, || JOURNAL.write().unwrap_or_else(|e| e.into_inner()))
}

/// Since the last line: waits and nanoseconds of waiting, of all threads, for
/// the ranges held ([`ASKING`]), the journal to read it, the journal to note
/// in it, and the guards (faults of the title's among them).
#[cfg(feature = "diagnostics")]
static WAITS: [[std::sync::atomic::AtomicU64; 2]; 4] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 4];

#[cfg(feature = "diagnostics")]
fn waited<T>(what: usize, f: impl FnOnce() -> T) -> T {
    use std::sync::atomic::Ordering::Relaxed;
    let began = std::time::Instant::now();
    let got = f();
    WAITS[what][0].fetch_add(1, Relaxed);
    WAITS[what][1].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    got
}

#[cfg(not(feature = "diagnostics"))]
fn waited<T>(_: usize, f: impl FnOnce() -> T) -> T {
    f()
}

/// [`WAITS`], taken, for the log: per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn lock_waits(frames: f64) -> String {
    let of = |what: usize| {
        let [n, ns] = [0, 1].map(|i| WAITS[what][i].swap(0, std::sync::atomic::Ordering::Relaxed));
        format!("{:.0} {:.2} ms", n as f64 / frames, ns as f64 / 1e6 / frames)
    };
    let [locked, waiting, holding, unlocked, opening, fell] =
        std::array::from_fn(|i| FAULTS[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    let [helpers, submitting] = [0, 1].map(|i| GUARDS_WAITED[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / 1e6 / frames);
    format!(
        "ranges held {}, journal read {}, journal noted in {}, guards {} (the refresh helpers {helpers:.2} ms summed, the \
         submitting thread {submitting:.2} ms; TIDEWALK_ARM_SOFT_OUTSIDE); write faults opened under the guards' lock {locked:.0} \
         ({:.2} ms waiting for it, {:.2} ms holding it), without it {unlocked:.0} ({:.2} ms), going the locked way after all \
         {fell:.0} (TIDEWALK_FAULT_UNLOCKED)",
        of(0),
        of(1),
        of(2),
        of(3),
        waiting / 1e6,
        holding / 1e6,
        opening / 1e6
    )
}

/// The page ranges some thread is asking about: asking forgets what it
/// answers, so until the answer is in the journal no other thread may ask
/// about any of the same pages (it would be told they were not written).
/// Taken before the journal's lock, never under it.
static ASKING: (Mutex<Vec<(usize, usize)>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());

/// Pages `[first, last)` held in [`ASKING`] until dropped.
struct Asking(usize, usize);

impl Asking {
    fn hold(first: usize, last: usize) -> Asking {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if held.iter().any(|&(a, b)| a < last && first < b) {
            held = waited(0, || {
                let mut held = held;
                while held.iter().any(|&(a, b)| a < last && first < b) {
                    held = ASKING.1.wait(held).unwrap_or_else(|e| e.into_inner());
                }
                held
            });
        }
        held.push((first, last));
        Asking(first, last)
    }

    /// Everything: an asking for a whole submission.
    fn hold_all() -> Asking {
        Asking::hold(0, usize::MAX)
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = held.iter().position(|&r| r == (self.0, self.1)) {
            held.swap_remove(i);
        }
        drop(held);
        ASKING.1.notify_all();
    }
}

/// Whether a submission's askings ([`ask_ahead`], [`ask_rest`]) hold only
/// the pages they ask about ([`Askings`]). On by default;
/// `TIDEWALK_ASK_HOLD_ALL=1`: they hold all memory, as before.
///
/// Holding all memory, each waited for every other asking to end and made
/// every other wait for it: the descriptor heaps' thread, which holds a
/// heap's pages through its asking and through guarding them again, began
/// its round just before the submission's asking (the log of 2026-11-28:
/// 5.1-6.4 ms of its asking a frame, in some 16 rounds), and texture
/// refreshes on the helpers ask too. Neither asks about the submission's
/// pages more often than before: only about others, at the same time.
fn hold_pages() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TIDEWALK_ASK_HOLD_ALL").is_none_or(|v| v != "1"))
}

/// Page ranges held in [`ASKING`] together until dropped: all of them or
/// none, so that two threads that each hold several never wait for each
/// other in a circle.
struct Askings(Vec<(usize, usize)>);

impl Askings {
    /// `ranges`: page ranges in order, none touching another ([`merged`]).
    fn hold(ranges: Vec<(usize, usize)>) -> Askings {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if held.iter().any(|&(a, b)| overlaps(&ranges, a, b)) {
            held = waited(0, || {
                let mut held = held;
                while held.iter().any(|&(a, b)| overlaps(&ranges, a, b)) {
                    held = ASKING.1.wait(held).unwrap_or_else(|e| e.into_inner());
                }
                held
            });
        }
        held.extend_from_slice(&ranges);
        Askings(ranges)
    }

    /// Those of `ranges` (in order, none touching another) if
    /// [`hold_pages`], else all memory.
    fn hold_or_all(ranges: Vec<(usize, usize)>) -> Result<Askings, Asking> {
        if hold_pages() { Ok(Askings::hold(ranges)) } else { Err(Asking::hold_all()) }
    }
}

impl Drop for Askings {
    fn drop(&mut self) {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        for range in &self.0 {
            if let Some(i) = held.iter().position(|r| r == range) {
                held.swap_remove(i);
            }
        }
        drop(held);
        ASKING.1.notify_all();
    }
}

/// Whether `[a, b)` overlaps one of `ranges` (in order, none touching
/// another).
fn overlaps(ranges: &[(usize, usize)], a: usize, b: usize) -> bool {
    // The first that ends after `a`: it overlaps if it begins before `b`.
    let i = ranges.partition_point(|&(_, end)| end <= a);
    ranges.get(i).is_some_and(|&(start, _)| start < b)
}

/// `ranges` in order, those that overlap or touch made one, empty ones
/// left out.
fn merged(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.retain(|r| r.0 < r.1);
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

thread_local! {
    /// Room for the kernel's answer.
    static FOUND: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

thread_local! {
    /// Ranges (first page, past the last) the kernel refused this thread,
    /// the [`refusals_stand`] they stand under, and how many of the ranges
    /// in [`GIVEN`] it has looked at.
    static REFUSED: std::cell::RefCell<(u64, u64, std::collections::HashSet<(usize, usize)>)> =
        std::cell::RefCell::new((u64::MAX, 0, Default::default()));
}

/// Memory the title was given near a refused range (pages, first and past
/// the last), the last [`GIVEN_KEPT`] of it, and how many were ever put in.
static GIVEN: Mutex<(u64, std::collections::VecDeque<(usize, usize)>)> = Mutex::new((0, std::collections::VecDeque::new()));
/// [`GIVEN`]'s count, read with no lock.
static GIVEN_TOLD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const GIVEN_KEPT: usize = 256;

/// The MiB of address space a refused range touched, hashed to one bit
/// each: memory given anywhere else is not put in [`GIVEN`].
static NEAR: [std::sync::atomic::AtomicU64; 128] = [const { std::sync::atomic::AtomicU64::new(0) }; 128];

/// The bits of [`NEAR`] for the MiB of `[at, end)`, `f` called on each
/// (word, bit) until it says to stop; all of them past 8,192 MiB.
fn near_bits(at: usize, end: usize, mut f: impl FnMut(usize, u64) -> bool) {
    let (from, to) = (at >> 20, end.saturating_sub(1).max(at) >> 20);
    if to - from >= 8192 {
        for word in 0..NEAR.len() {
            if !f(word, u64::MAX) {
                return;
            }
        }
        return;
    }
    for mib in from..=to {
        let hash = (mib as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 51;
        if !f(hash as usize / 64, 1 << (hash % 64)) {
            return;
        }
    }
}

/// Whether a range the kernel refused is left unasked for a while
/// (`TIDEWALK_REFUSED_KEEP=0`: every asking goes to the kernel, as before;
/// flipped while the title runs by `TIDEWALK_AB`: refusals kept while it was
/// off may stand up to 64 frames after, which costs time, not correctness).
fn keep_refusals() -> bool {
    crate::toggled!("TIDEWALK_REFUSED_KEEP")
}

/// What a refusal stands under: the 64 frames it was made in. Inside that
/// it stands until the title is given memory over it ([`refusals_given`]):
/// only memory allocated write-watched turns a refusal into an answer.
/// Freed memory, and views mapped or unmapped, stay refused.
///
/// In a 20 s stretch of a title's intro, 65 askings a frame were refused
/// (ranges across reservations, and views), the same ranges again every
/// frame though nothing about them changed, 2.6 ms of kernel calls a
/// frame. Each thread keeps its own, so asking takes no lock all threads
/// share. A refusal kept by mistake costs time, not correctness: the range
/// is guarded, as any range the kernel refuses, and the asking after
/// finds every page written since. Every 64 frames all are asked again, in
/// case memory changed with nobody telling.
fn refusals_stand() -> u64 {
    crate::frame::current() / 64
}

/// The title was given memory at `[at, at + len)`: refusals of ranges that
/// overlap it are asked again.
fn refusals_given(at: usize, len: usize) {
    use std::sync::atomic::Ordering::{Relaxed, Release};
    if len == 0 || !keep_refusals() {
        return;
    }
    let mut near = false;
    near_bits(at, at.saturating_add(len), |word, bit| {
        near = NEAR[word].load(Relaxed) & bit != 0;
        !near
    });
    if !near {
        return;
    }
    let mut g = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
    g.1.push_back((at / PAGE, at.saturating_add(len).div_ceil(PAGE)));
    if g.1.len() > GIVEN_KEPT {
        g.1.pop_front();
    }
    g.0 += 1;
    GIVEN_TOLD.store(g.0, Release);
}

/// This thread's refusals as they stand now: all gone with a new
/// [`refusals_stand`], those the title was given memory over since gone.
fn refusals<T>(f: impl FnOnce(&mut std::collections::HashSet<(usize, usize)>) -> T) -> T {
    use std::sync::atomic::Ordering::Acquire;
    let stand = refusals_stand();
    REFUSED.with(|r| {
        let mut r = r.borrow_mut();
        let (at, seen, ranges) = &mut *r;
        if *at != stand {
            *at = stand;
            *seen = GIVEN_TOLD.load(Acquire);
            ranges.clear();
        } else if GIVEN_TOLD.load(Acquire) != *seen {
            let g = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
            let new = (g.0 - *seen) as usize;
            if new > g.1.len() {
                ranges.clear();
            } else {
                for &(a, b) in g.1.iter().skip(g.1.len() - new) {
                    ranges.retain(|&(first, last)| b <= first || last <= a);
                }
            }
            *seen = g.0;
        }
        f(ranges)
    })
}

/// The pages of `[first, last)` the kernel says were written since it was
/// last asked, in order, each once, with their written parts; `None` if the range is not write-watched
/// memory of one reservation (or of the heap's watched pieces side by side,
/// [`heap_pieces`], or of our allocations, [`alloc_pieces`]). The caller holds the range ([`Asking`]).
fn kernel_written(first: usize, last: usize) -> Option<Vec<(usize, u16)>> {
    // A refusal kept: the kernel is not asked about the whole range again;
    // the heap's and our allocations' pieces still are (told after it).
    let kept = keep_refusals() && refusals(|r| r.contains(&(first, last)));
    FOUND.with(|found| {
        let mut found = found.borrow_mut();
        let all = (last - first) * PAGE / KERNEL_PAGE;
        if found.len() < all {
            found.resize(all, 0);
        }
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let (start, end) = (first * PAGE, last * PAGE);
        // Before the kernel is asked ([`frame_asks`]).
        let began = tick();
        // Our allocation of which the title gave up a part: what the kernel
        // says of it is not all there is ([`alloc_given_up`]).
        let lost = alloc_lost(start, end);
        // [`heap_cold`]: the heap asked part by part, its cold chunks left out.
        let cold = if lost { None } else { cold_cut(start, end) };
        let mut count = if let Some((parts, armed)) = &cold {
            let mut n = 0;
            for &(a, e) in parts {
                match ask_watch(a, e, &mut found[n..]) {
                    Some(k) => n += k,
                    // As a piece given back below: all of it counts as written.
                    None => {
                        for (slot, at) in found[n..].iter_mut().zip((a..e).step_by(KERNEL_PAGE)) {
                            *slot = at;
                        }
                        n += (e - a) / KERNEL_PAGE;
                    }
                }
            }
            cold_asked(armed, &found[..n]);
            Some(n)
        } else if lost || kept {
            None
        } else {
            ask_watch(start, end, &mut found[..])
        };
        // The kernel answers for one allocation; the heap under the write
        // watch is one a mapping call: asked piece by piece, the answers
        // joined (without, a buffer over three pieces was copied whole at
        // every refresh). So are our allocations side by side
        // ([`alloc_watched`]), which a title's allocator may join.
        #[cfg(feature = "diagnostics")]
        let mut split = false;
        if count.is_none()
            && let Some(pieces) = heap_pieces(start, end).or_else(|| alloc_pieces(start, end))
        {
            #[cfg(feature = "diagnostics")]
            {
                split = true;
                if in_alloc(start, end) {
                    ALLOC_COUNTS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
            let mut n = 0;
            for (a, e) in pieces {
                match ask_watch(a, e, &mut found[n..]) {
                    Some(k) => n += k,
                    // Given back meanwhile (a view now): all of it counts as
                    // written, the others' answers are kept.
                    None => {
                        for (slot, at) in found[n..].iter_mut().zip((a..e).step_by(KERNEL_PAGE)) {
                            *slot = at;
                        }
                        n += (e - a) / KERNEL_PAGE;
                    }
                }
            }
            count = Some(n);
        }
        #[cfg(feature = "diagnostics")]
        {
            tally(10, u64::from(count.is_none()));
            tally(11, started.elapsed().as_nanos() as u64);
            heap_split(start, end, split, count.is_none());
            if ask_what() {
                ask_what_note(start, end, count, &found, if kept { 0 } else if lost { 1 } else { 2 }, started.elapsed().as_nanos() as u64);
            }
        }
        if count.is_none() && keep_refusals() && !kept {
            near_bits(start, end, |word, bit| {
                NEAR[word].fetch_or(bit, std::sync::atomic::Ordering::Relaxed);
                true
            });
            refusals(|r| r.insert((first, last)));
        }
        let count = count?;
        if began != 0 {
            asked_from(first, last, began);
        }
        #[cfg(feature = "diagnostics")]
        {
            tally(12, count as u64);
            use crate::copystat::{C, add};
            add(C::Watches, 1);
            add(C::WatchUs, started.elapsed().as_micros() as u64);
            slow(started.elapsed().as_micros() as u64);
            tally(0, 1);
            tally(1, ((last - first) * (PAGE >> 10)) as u64);
            heap_asked(first * PAGE, last * PAGE, &found[..count], started.elapsed().as_nanos() as u64);
        }
        let mut pages: Vec<(usize, u16)> = Vec::new();
        for &at in &found[..count] {
            let (page, part) = (at / PAGE, 1u16 << (at % PAGE / KERNEL_PAGE));
            match pages.last_mut() {
                Some((last, parts)) if *last == page => *parts |= part,
                _ => pages.push((page, part)),
            }
        }
        Some(pages)
    })
}

/// One kernel asking, with reset, of `[start, end)`: how many 4 KiB pages
/// written it put in `found`; `None` if the kernel refuses (not
/// write-watched memory of one allocation).
fn ask_watch(start: usize, end: usize, found: &mut [usize]) -> Option<usize> {
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    let (mut count, mut granularity) = ((end - start) / KERNEL_PAGE, 0);
    assert!(found.len() >= count);
    // SAFETY: the answer buffer holds `count` entries.
    let failed = unsafe {
        GetWriteWatch(WRITE_WATCH_FLAG_RESET, start as *const _, end - start, found.as_mut_ptr().cast(), &mut count, &mut granularity)
    } != 0;
    (!failed).then_some(count)
}

/// Ranges of one submission closer than this are asked about together:
/// walking the pages between them costs less than another kernel call (a
/// call that resets written pages costs 30-70 microseconds whatever the
/// range).
const AHEAD_GAP: usize = (8 << 20) / PAGE;

/// The most one asking covers (its answer needs 8 bytes per 4 KiB page).
const AHEAD_MAX: usize = (1 << 30) / PAGE;

/// [`AHEAD_GAP`], or `TIDEWALK_AHEAD_GAP_KB` to try another: an asking also resets the pages the title wrote
/// between its ranges (at 512, "asking the write watch" 2.0 ms against 2.3 on a 9950X3D, the frame rate the same).
fn ahead_gap() -> usize {
    static GAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *GAP.get_or_init(|| {
        let asked = std::env::var("TIDEWALK_AHEAD_GAP_KB").ok().and_then(|v| v.trim().parse::<usize>().ok());
        let gap = asked.map_or(AHEAD_GAP, gap_pages);
        if asked.is_some() {
            tracing::info!(kb = gap * (PAGE >> 10), "ranges asked ahead are joined over this gap (TIDEWALK_AHEAD_GAP_KB)");
        }
        gap
    })
}

/// A gap of `kb` KiB in pages.
fn gap_pages(kb: usize) -> usize {
    kb.saturating_mul(1 << 10) / PAGE
}

/// The runs [`ask_ahead`] asks about: of sorted `pieces` (first page, last), those no further than
/// `gap` pages apart, [`AHEAD_MAX`] at most together; each run its pieces `[i, k)` and its pages.
fn ahead_runs(pieces: &[(usize, usize)], gap: usize) -> Vec<(usize, usize, usize, usize)> {
    let mut runs = Vec::new();
    let mut i = 0;
    while i < pieces.len() {
        let first = pieces[i].0;
        let mut last = pieces[i].1;
        let mut k = i + 1;
        while k < pieces.len() && pieces[k].0 <= last + gap && last.max(pieces[k].1) - first <= AHEAD_MAX {
            last = last.max(pieces[k].1);
            k += 1;
        }
        runs.push((i, k, first, last));
        i = k;
    }
    runs
}

/// Asks the kernel about many ranges `(start, end)` at once, before the
/// [`writes`] of each: ranges close together are one asking, and `writes`
/// then answers from the journal until [`ask_ahead_done`]. The world's
/// submissions refresh thousands of host copies (6,664 askings a frame,
/// 456 ms, in run 14). Ranges that are not write-watched, or lie alone, are
/// left to `writes`.
pub(crate) fn ask_ahead(ranges: &[(usize, usize)]) {
    ask_ahead_from(ranges, 0, false);
}

/// [`ask_ahead`] for a submission handed over at mark `handed` ([`tick`];
/// 0: not known): what kernel askings begun after it asked is not asked
/// again ([`frame_asks`]). `all` ([`one_pass`]): lone ranges are asked too,
/// and the asking stands ([`ask_once`]).
fn ask_ahead_from(ranges: &[(usize, usize)], handed: u64, all: bool) {
    // The submission's one asking stands ([`ask_once`]): what it does not
    // hold is left to `writes`.
    if !all && is_kept() {
        return;
    }
    crate::heap_hooks::tell_watch();
    let owned_ranges = owned_snapshot();
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        // Not view memory known by its bits: the kernel would refuse the
        // asking (and, asked together with others, theirs).
        .filter(|r| r.0 < r.1 && !published_after_tell(r.0, r.1))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        // Nor memory whose owner tells its writes, or known view/placeholder
        // memory that `GetWriteWatch` would always refuse.
        .filter(|&(first, last)| !owned_in(&owned_ranges, first, last))
        .collect();
    if pieces.len() < if all { 1 } else { 2 } {
        return;
    }
    pieces.sort_unstable();
    if all {
        pieces.dedup();
    }
    // The runs asked about: pieces close together, with the pages between
    // them, which the kernel's asking walks and resets too.
    let runs = ahead_runs(&pieces, ahead_gap());
    // Those pages held ([`hold_pages`]) until the answers are in the journal.
    let _held = Askings::hold_or_all(merged(runs.iter().map(|&(.., first, last)| (first, last)).collect()));
    let ask = |share: std::ops::Range<usize>| {
        let (mut asked, mut written) = (Vec::new(), Vec::new());
        for &(i, k, ..) in &runs[share] {
            ask_run(&pieces[i..k], &mut asked, &mut written, handed, all);
        }
        (asked, written)
    };
    let (asked, written) = if wide() > 1 && runs.len() > 1 {
        // A run cut short by `AHEAD_MAX` may overlap the next: cut only before
        // a run that begins after all before it end, so no page is asked by
        // two threads at once.
        let ends: Vec<usize> = runs.iter().scan(0, |e, r| { *e = (*e).max(r.3); Some(*e) }).collect();
        let weights: Vec<usize> = runs.iter().map(|r| r.3 - r.2).collect();
        let (mut asked, mut written) = (Vec::new(), Vec::new());
        for (a, w) in on_wide(shares(&weights, wide(), |i| runs[i].2 >= ends[i - 1]), &ask) {
            asked.extend(a);
            written.extend(w);
        }
        (asked, written)
    } else {
        ask(0..runs.len())
    };
    note_hot(&written);
    let mut j = journal_mut();
    j.ahead_asked = next_asking();
    j.ahead = merged(asked);
    ahead_moved();
    let now = j.ahead_asked;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
    if all {
        j.kept = !j.ahead.is_empty();
        KEPT.store(j.kept, std::sync::atomic::Ordering::Release);
    }
}

/// Since the last frame line: the kernel askings that took a millisecond
/// or more, their microseconds, and the longest asking's. An asking walks
/// page tables, some ten microseconds for most ranges; in run 75 the 2,644
/// askings of a frame took 219 ms in the lines where the pass over the
/// heap's views ran long, 25-50 ms in the others. These numbers say
/// whether a few askings wait for something or all of them are slow.
#[cfg(feature = "diagnostics")]
static SLOW: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
fn slow(us: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if us >= 1000 {
        SLOW[0].fetch_add(1, Relaxed);
        SLOW[1].fetch_add(us, Relaxed);
    }
    SLOW[2].fetch_max(us, Relaxed);
}

/// [`SLOW`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn slow_asks() -> [u64; 3] {
    [0, 1, 2].map(|i| SLOW[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// Whether a thread asks, between a submission's askings, about the memory
/// they found written (`TIDEWALK_ASK_EARLY=<ms>` between its rounds; off
/// unless given: in run cpu-2 the submissions' own askings were none the
/// cheaper for its 650 a frame, 12 to 18 ms where 9 were).
///
/// An asking's cost is the pages it finds written and resets, some 1.4
/// microseconds each, and the title writes 7,000 a frame: the first
/// submission that refreshes its 174 MB heap stood 8 to 10 ms in one call
/// (session play-1125-0203). Asked a little at a time while the title
/// records, the same pages are in the journal when the submission comes, and
/// its own asking finds those written since.
///
/// Nothing is seen later than before: a page goes into the journal as found
/// written by an asking of its own number, as from any thread that asks, and
/// the submission still asks for itself. A page the title writes again after
/// such a round faults once more.
fn early() -> Option<std::time::Duration> {
    static EVERY: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| {
        let ms = match std::env::var("TIDEWALK_ASK_EARLY") {
            Ok(v) => v.trim().parse::<f64>().unwrap_or(2.0),
            Err(_) => 0.0,
        };
        std::time::Duration::try_from_secs_f64(ms / 1000.0).ok().filter(|d| !d.is_zero())
    })
}

/// The pieces of memory (by [`EARLY_PIECE`] pages) that submissions' askings
/// found written lately: how many pages each, halved every round of 64.
static HOT: Mutex<BTreeMap<usize, u32>> = Mutex::new(BTreeMap::new());
/// The pieces asked in a round, at most.
const EARLY_MOST: usize = 24;
/// The pages of a piece: 2 MiB.
const EARLY_PIECE: usize = (2 << 20) / PAGE;
/// Told when a submission asked.
static HOT_MOVED: Condvar = Condvar::new();

/// Since the last frame line: pieces asked early, the microseconds of it.
static EARLY: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// [`EARLY`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn early_asks() -> [u64; 2] {
    [0, 1].map(|i| EARLY[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// A submission's asking found `written` (pages).
fn note_hot(written: &[(usize, u16)]) {
    let Some(every) = early() else {
        return;
    };
    let mut hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
    for (page, _) in written {
        let n = hot.entry(page / EARLY_PIECE).or_default();
        *n = (*n + 1).min(1 << 10);
    }
    HOT_MOVED.notify_one();
    drop(hot);
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("tidewalk-ask-early".into()).spawn(move || {
            crate::own_cpus::place_own_thread("tidewalk-ask-early");
            ask_early(every)
        });
    });
}

fn ask_early(every: std::time::Duration) {
    use std::sync::atomic::Ordering::Relaxed;
    // So many rounds without a submission's asking: wait for one.
    const IDLE: u32 = 100;
    let mut round = 0u32;
    let mut idle = 0;
    let mut last = 0u64;
    loop {
        std::thread::sleep(every);
        let pieces: Vec<usize> = {
            let mut hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
            let now = ASKED.load(Relaxed);
            idle = if now == last { idle + 1 } else { 0 };
            while idle > IDLE {
                hot = HOT_MOVED.wait(hot).unwrap_or_else(|e| e.into_inner());
                idle = 0;
            }
            round += 1;
            if round.is_multiple_of(64) {
                hot.retain(|_, n| {
                    *n /= 2;
                    *n > 0
                });
            }
            // The most written: a piece with a few pages is as dear to ask as
            // one with many.
            let mut most: Vec<(u32, usize)> = hot.iter().filter(|h| *h.1 >= 16).map(|(&p, &n)| (n, p)).collect();
            most.sort_unstable_by(|a, b| b.cmp(a));
            most.into_iter().take(EARLY_MOST).map(|(_, p)| p).collect()
        };
        let began = std::time::Instant::now();
        let mut asked = 0;
        for piece in pieces {
            // (A submission's asking stands: what it holds is answered from
            // the journal, and costs nothing here.)
            if published(piece * EARLY_PIECE * PAGE, (piece + 1) * EARLY_PIECE * PAGE) {
                continue;
            }
            asked += 1;
            let _ = writes(piece * EARLY_PIECE * PAGE, (piece + 1) * EARLY_PIECE * PAGE, false);
        }
        EARLY[0].fetch_add(asked, Relaxed);
        EARLY[1].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        last = ASKED.load(Relaxed);
    }
}

/// The submission's refreshes are done: `writes` asks the kernel again.
pub(crate) fn ask_ahead_done() {
    if is_kept() {
        return;
    }
    let mut j = journal_mut();
    if !j.kept {
        j.ahead.clear();
        ahead_moved();
    }
}

/// Whether a submission asks the kernel once, before its first refresh,
/// about every range its lists refresh (`TIDEWALK_ASK_ONCE`; on by
/// default, `0` turns it off).
///
/// A submission's refreshes are done in groups, between the title's own
/// buffer copies (each copy flushes the refreshes recorded before it), and
/// every group asked the kernel again: 2,644 askings a frame, 70 a
/// submission. With the switch the journal answers all of them from one
/// asking made when the submission starts.
///
/// What changes: memory the title's other threads write while the
/// submission is being prepared is seen by the next submission's asking,
/// not by this one's later groups. What this submission's lists read was
/// written before they were submitted, so before the asking. Our own
/// writes into title memory while preparing are told to the journal
/// ([`wrote`]) or end the asking ([`ask_once_end`]).
pub(crate) fn once() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // On by default since run 81 (with card buffers: 375-450 ms a frame
    // against 573-647, the picture unchanged over four minutes);
    // `TIDEWALK_ASK_ONCE=0` asks per range, as before.
    *ON.get_or_init(|| std::env::var_os("TIDEWALK_ASK_ONCE").is_none_or(|v| v != "0"))
}

/// Whether [`ask_once`] asks in a single pass, lone ranges with the runs
/// (upstream PR #2604; on by default, `TIDEWALK_ASK_ONE_PASS=0`: an
/// [`ask_ahead`] pass and an [`ask_rest`] pass, as before; flipped while the
/// title runs by `TIDEWALK_AB`).
fn one_pass() -> bool {
    crate::toggled!("TIDEWALK_ASK_ONE_PASS")
}

/// With [`once`]: asks about `ranges` (everything a submission's lists
/// refresh) in a single pass, including lone ranges, and lets that asking
/// stand until [`ask_once_end`].
pub(crate) fn ask_once(ranges: &[(usize, usize)]) {
    ask_once_from(ranges, 0);
}

/// [`ask_once`] for a submission handed over at mark `handed` (as
/// [`ask_ahead_from`]).
fn ask_once_from(ranges: &[(usize, usize)], handed: u64) {
    if !once() {
        return;
    }
    ask_once_end();
    if one_pass() {
        ask_ahead_from(ranges, handed, true);
    } else {
        ask_ahead_from(ranges, handed, false);
        ask_rest(ranges, handed);
    }
}

/// `TIDEWALK_ASK_FIRST=1` (off by default; with [`once`]): a submission's one
/// asking is begun as soon as the submission has the lock, on a thread kept
/// for it ([`ask_first`]), beside the planning of the steps done on the card
/// and the look at the flights in the air; the submission waits for it where
/// it asked before, and asks for more there if it has to ([`ask_more`]).
///
/// Why: the asking is the kernel resetting the pages found written, 4 to 5
/// ms a frame on the thread a frame waits for, and it reads nothing the
/// steps before it make (session 2026-11-28 00:45: 4.3 to 5.4 ms of asking,
/// 5.8 to 18.5 ms of planning ahead of it, a frame).
///
/// What changes: the asking is made a few hundred microseconds earlier in
/// the submission. Memory the title's other threads write in that time is
/// seen by the next submission's asking, as what they write while the
/// refreshes run is today ([`once`]); what this submission's lists read was
/// written before they were submitted. What does not change: after a wait
/// for flights (what they landed is title memory written) the asking is made
/// again, whole, where it was made before; and the ranges of the list of
/// steps done on the card, which is made after the asking was begun, are
/// asked there.
pub(crate) fn first() -> bool {
    // (Named in `TIDEWALK_AB`: on and off, unless `TIDEWALK_ASK_FRAME`, which
    // builds on it and is read once, is on: then as its own variable says.)
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if let Some(on) = crate::ab_on!("TIDEWALK_ASK_FIRST")
        && !crate::switch::on("TIDEWALK_ASK_FRAME")
    {
        return on && once();
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| once() && std::env::var_os("TIDEWALK_ASK_FIRST").is_some_and(|v| v == "1"))
}

/// A submission's one asking, begun by [`ask_first`]: whether it is made.
pub(crate) struct AskedFirst(std::sync::Arc<(Mutex<bool>, Condvar)>);

impl AskedFirst {
    /// Until that asking is made (or has given up: [`ask_more`] finds out).
    pub(crate) fn wait(self) {
        let done = &*self.0;
        let mut made = done.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*made {
            made = done.1.wait(made).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// `TIDEWALK_ASK_FRAME=1` (off by default; with [`first`]): a submission's
/// one asking leaves out what kernel askings begun after the submission was
/// handed over have asked already, of any thread ([`ask_unasked`]).
///
/// Why: an asking's cost is the length of the range the kernel walks, some
/// 0.7 microseconds a MiB whatever it finds (100 MiB: 70-100 us; 174 MiB:
/// 120-160 us; 4,000 pages found add 0.2-0.4 ms: measured 2026-11-29), and
/// every submission walked the same heap again: 34 askings of it a frame,
/// 4.1-4.25 ms (run mw-tl3), which the submitting thread waited for. That is
/// why `TIDEWALK_ASK_EARLY` did not help: it takes found pages out of the
/// submission's asking, not the walk. The title hands a frame's submissions
/// over well before they are prepared (12-15 are in the line when one is
/// added, `crate::heap_marks`), so for most of them some asking began after
/// their hand-over.
///
/// Why nothing written before the hand-over is missed: the mark ([`tick`])
/// is taken after the title's writes for the submission (when it is put in
/// the line, or when a wait of its queue goes: `queue/behind.rs`), and an
/// asking's mark before the kernel is asked, in one order: an asking whose
/// mark is higher began after those writes, so each of them is in its
/// answer or in an earlier one, all in the journal before the range is let
/// go ([`Asking`]); the submission holds the range before it looks. Our own
/// writes into title memory after such an asking (landings of flights
/// before the submission) are in the journal as they are made ([`wrote`],
/// always with the switch); ours of which nobody knows where end every
/// asking's standing ([`written_untold`]). What changes: what the title
/// writes after the hand-over may be seen by a later submission than now.
pub(crate) fn frame_asks() -> bool {
    #[cfg(test)]
    if FRAME_IN_TEST.get() {
        return true;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| first() && crate::switch::on("TIDEWALK_ASK_FRAME"))
}

#[cfg(test)]
thread_local! {
    /// [`frame_asks`], for this thread.
    static FRAME_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Hand-overs and the beginnings of kernel askings, in one order
/// ([`frame_asks`]).
static TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A mark of now in [`TICK`]'s order; 0 without [`frame_asks`].
pub(crate) fn tick() -> u64 {
    if !frame_asks() {
        return 0;
    }
    TICK.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1
}

thread_local! {
    /// On the submitting thread: the mark the submission being prepared was
    /// handed over at (0: not known).
    static HANDED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The line is about to do a submission handed over at `mark` ([`tick`]).
pub(crate) fn set_handed(mark: u64) {
    HANDED.set(mark);
}

/// [`set_handed`]'s mark, on this thread.
pub(crate) fn handed() -> u64 {
    HANDED.get()
}

/// Kernel askings with [`frame_asks`]: pages `[first, last)` and the mark
/// taken before the kernel was asked; the newest last, at most
/// [`ASKED_KEPT`].
static ASKED_FROM: Mutex<Vec<(usize, usize, u64)>> = Mutex::new(Vec::new());
const ASKED_KEPT: usize = 256;

/// Since the last frame line: askings answered whole by askings begun after
/// the submission's hand-over, those answered in part, the pages of 64 KiB
/// left out, those asked in their place, submissions with no mark, and times
/// all askings were forgotten ([`forget_asked`]).
#[cfg(feature = "diagnostics")]
static FRAME_ASKS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// [`FRAME_ASKS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn frame_asks_taken() -> [u64; 6] {
    [0, 1, 2, 3, 4, 5].map(|i| FRAME_ASKS[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// The kernel was asked about `[first, last)` from mark `began` on.
fn asked_from(first: usize, last: usize, began: u64) {
    let mut a = ASKED_FROM.lock().unwrap_or_else(|e| e.into_inner());
    a.retain(|&(f, l, b)| !(first <= f && l <= last && b <= began));
    if a.len() >= ASKED_KEPT {
        a.remove(0);
    }
    a.push((first, last, began));
}

/// What [`ASKED_FROM`] says of `[at, at + len)` (no length: of everything)
/// is no longer true of the memory there: freed, unmapped, given back.
pub(crate) fn forget_asked(at: usize, len: usize) {
    if !frame_asks() {
        return;
    }
    let mut a = ASKED_FROM.lock().unwrap_or_else(|e| e.into_inner());
    if len == 0 {
        a.clear();
        #[cfg(feature = "diagnostics")]
        FRAME_ASKS[5].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return;
    }
    let (first, last) = (at / PAGE, at.saturating_add(len).div_ceil(PAGE));
    a.retain(|&(f, l, _)| l <= first || last <= f);
}

/// We wrote title memory where nobody knows: a submission's one asking
/// stands no longer ([`ask_once_end`]), and no asking made so far answers
/// for a submission ([`frame_asks`]).
pub(crate) fn written_untold() {
    ask_once_end();
    forget_asked(0, 0);
}

/// The parts of `[first, last)` (pages) no kernel asking begun after mark
/// `handed` asked about, in order.
fn unasked_since(first: usize, last: usize, handed: u64) -> Vec<(usize, usize)> {
    let over: Vec<(usize, usize)> = ASKED_FROM
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|&&(f, l, b)| b > handed && f < last && first < l)
        .map(|&(f, l, _)| (f.max(first), l.min(last)))
        .collect();
    let mut gaps = Vec::new();
    let mut at = first;
    for (a, b) in merged(over) {
        if a > at {
            gaps.push((at, a));
        }
        at = at.max(b);
    }
    if at < last {
        gaps.push((at, last));
    }
    gaps
}

/// For a submission handed over at mark `handed` ([`frame_asks`]; the caller
/// holds the range): asks the kernel about what of `[first, last)` no asking
/// begun after `handed` did, adding the pages found written to `written`.
/// Whether all of it is answered so; `false` (the caller asks as before) if
/// nothing was left out or the kernel refused a part.
fn ask_unasked(first: usize, last: usize, handed: u64, written: &mut Vec<(usize, u16)>) -> bool {
    if handed == 0 {
        return false;
    }
    let gaps = unasked_since(first, last, handed);
    let unasked: usize = gaps.iter().map(|g| g.1 - g.0).sum();
    if unasked == last - first {
        return false;
    }
    for &(a, b) in &gaps {
        match kernel_written(a, b) {
            Some(pages) => written.extend(pages),
            None => return false,
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        use std::sync::atomic::Ordering::Relaxed;
        FRAME_ASKS[usize::from(!gaps.is_empty())].fetch_add(1, Relaxed);
        FRAME_ASKS[2].fetch_add((last - first - unasked) as u64, Relaxed);
        FRAME_ASKS[3].fetch_add(unasked as u64, Relaxed);
    }
    true
}

/// [`ask_once`] of `ranges`, begun on the thread kept for it ([`first`]);
/// here and now if there is no such thread. `handed`: the mark the
/// submission was handed over at ([`handed`]; 0: not known).
pub(crate) fn ask_first(ranges: Vec<(usize, usize)>, handed: u64) -> AskedFirst {
    type Job = Box<dyn FnOnce() + Send>;
    static THREAD: std::sync::OnceLock<Option<Mutex<std::sync::mpsc::Sender<Job>>>> = std::sync::OnceLock::new();
    #[cfg(feature = "diagnostics")]
    if handed == 0 && frame_asks() {
        FRAME_ASKS[4].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let done = std::sync::Arc::new((Mutex::new(false), Condvar::new()));
    let told = done.clone();
    let job: Job = Box::new(move || {
        // (However it ends, the submission that waits goes on: where no
        // asking stands it makes its own.)
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ask_once_from(&ranges, handed)));
        *told.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        told.1.notify_all();
    });
    let thread = THREAD.get_or_init(|| {
        let (send, jobs) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("tidewalk-ask".into())
            .spawn(move || {
                crate::cores::keep_on_fast_cores("tidewalk-ask");
                // (The submitting thread waits for it.)
                let mut priority = crate::cores::Priority::new();
                jobs.into_iter().for_each(|job| {
                    priority.keep();
                    crate::delay::once_per_frame(crate::delay::Place::Ask);
                    crate::delay::spin(crate::delay::Place::AskEach);
                    job()
                })
            })
            .ok()
            .map(|_| Mutex::new(send))
    });
    match thread {
        Some(send) => {
            if let Err(job) = send.lock().unwrap_or_else(|e| e.into_inner()).send(job) {
                (job.0)();
            }
        }
        None => job(),
    }
    AskedFirst(done)
}

/// `TIDEWALK_ASK_WIDE=<n>` (2 to 8; unset, 0, 1 or anything else: one
/// thread as before): a submission's asking ([`ask_ahead_from`],
/// [`ask_rest`]) split by bytes over the thread that asks and n-1 threads
/// kept for it ([`on_wide`]), the answers joined in the order one thread
/// gives them. Why: one thread made all 276 kernel askings of a frame (8 ms),
/// which the submitting thread waited 5.19 ms for. The kernel asks about
/// different reservations side by side, in part: 276 askings over 4.3 GB
/// took 8.3 ms on one thread, 8.5 on two, 5.4 on four, 3.7 on eight (a
/// standalone bench, 2026-11-29); shares by bytes did as well as by calls or
/// by both.
pub(crate) fn wide() -> usize {
    // (Named in `TIDEWALK_AB`: eight threads in the phases it is on.)
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if let Some(on) = crate::ab::pick("TIDEWALK_ASK_WIDE") {
        return if on { 8 } else { 1 };
    }
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("TIDEWALK_ASK_WIDE").ok().and_then(|v| v.trim().parse().ok()).filter(|n| (2..=8).contains(n)).unwrap_or(1)
    })
}

/// `0..weights.len()` cut into at most `n` runs in order, of about equal
/// weight; cut only before an item `cut` allows.
fn shares(weights: &[usize], n: usize, cut: impl Fn(usize) -> bool) -> Vec<std::ops::Range<usize>> {
    let total: usize = weights.iter().sum();
    let (mut out, mut from, mut sum) = (Vec::new(), 0, 0);
    for (i, &w) in weights.iter().enumerate() {
        // (Cut before `i` if its middle lies past the share's end.)
        if i > from && out.len() + 1 < n && (2 * sum + w) * n >= 2 * total * (out.len() + 1) && cut(i) {
            out.push(from..i);
            from = i;
        }
        sum += w;
    }
    out.push(from..weights.len());
    out
}

/// `ask` of each of `shares`: the first on this thread, the others on the
/// threads kept for it ([`wide`]); the answers in the order of `shares`, once
/// all are in. A panic in any is raised here after that.
fn on_wide<T: Send + 'static>(shares: Vec<std::ops::Range<usize>>, ask: &(dyn Fn(std::ops::Range<usize>) -> T + Sync)) -> Vec<T> {
    type Job = Box<dyn FnOnce() + Send>;
    static THREADS: std::sync::OnceLock<Vec<Mutex<std::sync::mpsc::Sender<Job>>>> = std::sync::OnceLock::new();
    let threads = THREADS.get_or_init(|| {
        // (Tests use the threads with the switch off.)
        (1..if cfg!(test) { 8 } else { wide() })
            .filter_map(|i| {
                let (send, jobs) = std::sync::mpsc::channel::<Job>();
                std::thread::Builder::new()
                    .name(format!("tidewalk-ask-wide-{i}"))
                    .spawn(move || {
                        crate::own_cpus::place_own_thread("tidewalk-ask-wide");
                        crate::cores::keep_helper_on_fast_cores("tidewalk-ask-wide");
                        // (The submitting thread waits for it.)
                        let mut priority = crate::cores::Priority::new();
                        jobs.into_iter().for_each(|job| {
                            priority.keep();
                            job()
                        })
                    })
                    .ok()
                    .map(|_| Mutex::new(send))
            })
            .collect()
    });
    // SAFETY: every job sent either runs and answers on `told`, or is dropped
    // unrun; this waits for all answers (or the channel to close) before it
    // returns, so `ask` outlives every use.
    let ask_kept: &'static (dyn Fn(std::ops::Range<usize>) -> T + Sync) = unsafe { std::mem::transmute(ask) };
    let (tell, told) = std::sync::mpsc::channel();
    for (i, share) in shares.iter().cloned().enumerate().skip(1) {
        let tell = tell.clone();
        let job: Job = Box::new(move || {
            let _ = tell.send((i, std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ask_kept(share)))));
        });
        match threads.get(i - 1) {
            Some(send) => {
                if let Err(job) = send.lock().unwrap_or_else(|e| e.into_inner()).send(job) {
                    (job.0)();
                }
            }
            None => job(),
        }
    }
    drop(tell);
    let mut out: Vec<Option<std::thread::Result<T>>> = (0..shares.len()).map(|_| None).collect();
    out[0] = Some(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ask(shares[0].clone()))));
    for (i, got) in told.iter() {
        out[i] = Some(got);
    }
    out.into_iter()
        .map(|got| match got {
            Some(Ok(t)) => t,
            Some(Err(panic)) => std::panic::resume_unwind(panic),
            None => panic!("a share of the asking was not answered"),
        })
        .collect()
}

/// After [`ask_first`] was waited for: asks about what of `ranges` the
/// asking that stands does not hold, and it stands on; all of them, as
/// [`ask_once`] does, if none stands (the first found nothing to hold, or
/// gave up). Whether anything was asked.
pub(crate) fn ask_more(ranges: &[(usize, usize)]) -> bool {
    if !once() {
        return false;
    }
    let held = {
        let j = journal();
        j.kept.then(|| j.ahead.clone())
    };
    let Some(held) = held else {
        ask_once(ranges);
        return true;
    };
    // (Outside the journal's lock: `published` has locks of its own.)
    let all_held = ranges.iter().all(|&(start, end)| {
        let (first, last) = (start / PAGE, end.div_ceil(PAGE));
        start >= end
            || published(start, end)
            || owned(first, last)
            || ahead_contains(&held, first, last)
    });
    if all_held {
        return false;
    }
    ask_rest(ranges, 0);
    true
}

/// [`ask_once`] after its [`ask_ahead`]: what that left to `writes`, and the
/// asking stands. `handed` as in [`ask_ahead_from`].
fn ask_rest(ranges: &[(usize, usize)], handed: u64) {
    // (Read, not taken: holding only its own pages ([`hold_pages`]), this
    // asking lets other threads ask meanwhile, and the journal goes on
    // answering them for what `ask_ahead` asked.)
    let mut ahead = journal().ahead.clone();
    // The ranges it asks about: those `ask_ahead` left, held until the
    // answers are in the journal.
    crate::heap_hooks::tell_watch();
    let owned_ranges = owned_snapshot();
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|&&(start, end)| start < end && !published_after_tell(start, end))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .filter(|&(first, last)| !ahead_contains(&ahead, first, last) && !owned_in(&owned_ranges, first, last))
        .collect();
    pieces.sort_unstable();
    pieces.dedup();
    let alone = merged(pieces.clone());
    let _held = Askings::hold_or_all(alone.clone());
    // `ask_ahead` leaves a range that lies alone to `writes`, which asks
    // once per flush: with one asking for the submission that was every
    // such range asked again at each of its 70 flushes (run 76: 2,300
    // askings a frame with the switch on, as without it). They are asked
    // here, once; what is not write-watched stays with `writes`.
    // (Those held, and no others: a range's bits found since are no reason
    // to ask about a range not held.)
    // (The ranges of `alone` touch none of each other, so what one asks adds
    // to `ahead` nothing another looks for: they may be asked on several
    // threads ([`wide`]), the answers joined in their order.)
    let ask = |share: std::ops::Range<usize>| {
        let (mut pushed, mut written, mut added) = (Vec::new(), Vec::new(), Vec::new());
        for &(first, last) in &alone[share] {
            if ahead.iter().chain(&pushed).any(|&(a, b)| a <= first && last <= b) {
                continue;
            }
            if ask_unasked(first, last, handed, &mut written) {
                pushed.push((first, last));
            } else if let Some(pages) = kernel_written(first, last) {
                written.extend(pages);
                added.push((first, last));
                continue;
            }
            // Not one write-watched reservation: ask each piece on its own.
            for &(a, b) in pieces.iter().filter(|&&(a, b)| first <= a && b <= last) {
                if !added.iter().any(|&(x, y)| x <= a && b <= y)
                    && let Some(pages) = kernel_written(a, b)
                {
                    written.extend(pages);
                    added.push((a, b));
                }
            }
        }
        (pushed, written, added)
    };
    let parts = if wide() > 1 && alone.len() > 1 {
        let weights: Vec<usize> = alone.iter().map(|r| r.1 - r.0).collect();
        on_wide(shares(&weights, wide(), |_| true), &ask)
    } else {
        vec![ask(0..alone.len())]
    };
    let (mut written, mut added) = (Vec::new(), Vec::new());
    for (p, w, a) in parts {
        ahead.extend(p);
        written.extend(w);
        added.extend(a);
    }
    if !added.is_empty() {
        ahead.extend(added);
        ahead = merged(ahead);
    }
    note_hot(&written);
    let mut j = journal_mut();
    // A number of its own, and the one this asking stands under: between
    // the two parts another thread may have asked about a range of the
    // second, copied it, and the title written it since. Under the first
    // part's number that write was older than the copy, and never copied.
    let now = next_asking();
    j.ahead_asked = now;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
    j.kept = !ahead.is_empty();
    KEPT.store(j.kept, std::sync::atomic::Ordering::Release);
    j.ahead = ahead;
    ahead_moved();
}

/// The submission's one asking stands no longer: its refreshes are done,
/// or title memory was written in a way the journal was not told.
pub(crate) fn ask_once_end() {
    if !is_kept() {
        return;
    }
    let mut j = journal_mut();
    if j.kept {
        j.kept = false;
        KEPT.store(false, std::sync::atomic::Ordering::Release);
        j.ahead.clear();
        ahead_moved();
    }
}

/// We wrote title memory `[at, at + len)` while a submission's one asking
/// stands (the title's buffer copies, done at submission): its pages count
/// as written after that asking, so the refreshes that follow copy them.
pub(crate) fn wrote(at: usize, len: usize) {
    // With [`frame_asks`] always: a submission handed over before these
    // writes may be answered by an asking made before them.
    if len == 0 || !(is_kept() || frame_asks()) {
        return;
    }
    let mut j = journal_mut();
    if !(j.kept || frame_asks()) {
        return;
    }
    let now = next_asking();
    // What is copied from now on counts as copied after these writes (fork
    // PR 410): answers older than the writes in them made every refresh
    // until the next asking copy the pages again.
    if j.kept {
        j.ahead_asked = now;
    }
    for page in at / PAGE..at.saturating_add(len).div_ceil(PAGE) {
        j.note(page, WHOLE, now);
    }
    for (_, others) in elsewhere(at, len) {
        for other in others {
            j.note(other / PAGE, WHOLE, now);
        }
    }
}

/// The blocks of `[at, at + len)` whose pages the title shows at other
/// addresses too, and there.
fn elsewhere(at: usize, len: usize) -> Vec<(usize, Vec<usize>)> {
    elsewhere_in([(at, len)])
}

fn elsewhere_in(spans: impl IntoIterator<Item = (usize, usize)>) -> Vec<(usize, Vec<usize>)> {
    if !view_guard() {
        return Vec::new();
    }
    let mut spans = spans.into_iter()
        .filter(|&(_, len)| len != 0)
        .map(|(at, len)| (at / BLOCK * BLOCK, at.saturating_add(len)))
        .peekable();
    if spans.peek().is_none() {
        return Vec::new();
    }
    crate::inplace::shown_elsewhere_in(spans)
}

/// One kernel asking for `pieces` (page ranges in order); by halves if it
/// fails, as a run across two reservations or into memory that is not
/// write-watched does. A piece alone is left to [`writes`], unless `all`
/// (single-pass [`ask_once`], [`one_pass`]): then it is asked too. Adds what
/// was asked to `asked` and the pages found written to `written`.
fn ask_run(pieces: &[(usize, usize)], asked: &mut Vec<(usize, usize)>, written: &mut Vec<(usize, u16)>, handed: u64, all: bool) {
    if pieces.len() < if all { 1 } else { 2 } {
        return;
    }
    let first = pieces[0].0;
    let last = pieces.iter().map(|p| p.1).max().unwrap_or(first);
    if all && asked.iter().rev().take(4).any(|&(x, y)| x <= first && last <= y) {
        return;
    }
    if ask_unasked(first, last, handed, written) {
        asked.push((first, last));
        return;
    }
    if let Some(pages) = kernel_written(first, last) {
        written.extend(pages);
        asked.push((first, last));
        return;
    }
    if pieces.len() == 1 {
        return;
    }
    let (a, b) = pieces.split_at(pieces.len() / 2);
    ask_run(a, asked, written, handed, all);
    ask_run(b, asked, written, handed, all);
}

/// As [`ask_run`], but also asks single write-watched pieces directly when
/// `pieces.len() == 1` (used by single-pass [`ask_once`]).
fn ask_run_all(pieces: &[(usize, usize)], asked: &mut Vec<(usize, usize)>, written: &mut Vec<(usize, u16)>) {
    if pieces.is_empty() {
        return;
    }
    let first = pieces[0].0;
    let last = pieces.iter().map(|p| p.1).max().unwrap_or(first);
    if asked.iter().rev().take(4).any(|&(x, y)| x <= first && last <= y) {
        return;
    }
    if let Some(pages) = kernel_written(first, last) {
        written.extend(pages);
        asked.push((first, last));
        return;
    }
    if pieces.len() == 1 {
        return;
    }
    let (a, b) = pieces.split_at(pieces.len() / 2);
    ask_run_all(a, asked, written);
    ask_run_all(b, asked, written);
}

/// Whether `[first, last)` lies inside a sorted, non-touching `ahead` slice.
#[inline]
fn ahead_contains(ahead: &[(usize, usize)], first: usize, last: usize) -> bool {
    debug_assert!(ahead.windows(2).all(|w| w[0].1 < w[1].0));
    if ahead.len() <= 8 {
        ahead.iter().any(|&(a, b)| a <= first && last <= b)
    } else {
        let i = ahead.partition_point(|&(a, _)| a <= first);
        i > 0 && ahead[i - 1].1 >= last
    }
}

/// What [`writes`] would say of `[start, end)` from the journal alone, if
/// the range lies in one asked ahead ([`ask_ahead`], [`ask_once`]): the
/// pages written since tracking began and the asking that last found each
/// written, with the number of the asking that stands (as [`writes`] gives
/// it). `None` if the kernel would have to be asked.
pub(crate) fn asked(start: usize, end: usize) -> Option<(u64, Vec<(usize, u64)>)> {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let j = journal();
    let of = |j: &Journal| {
        if j.sync_epochs {
            WRITTEN_EPOCHS.collect_range(first, last)
        } else {
            j.written.range(first..last).map(|(&p, &w)| (p, w)).collect()
        }
    };
    if ahead_contains(&j.ahead, first, last) {
        return Some((j.ahead_asked, of(&j)));
    }
    // Its owner tells its writes: an asking of its own, with nothing asked.
    owned(first, last).then(|| (next_asking(), of(&j)))
}

/// Whether [`writes`] of `[start, end)` would wait for another thread's
/// asking of some of it (a submission's holds everything).
pub(crate) fn would_wait(start: usize, end: usize, guarded: bool) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let ahead = ahead_contains(&journal().ahead, first, last);
    if ahead || guarded && published(start, end) {
        return false;
    }
    ASKING.0.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, b)| a < last && first < b)
}

/// The pages of `[start, end)` (whole pages) as last written, for pages
/// written since tracking began: `(page number, asking)` in page order, and
/// this asking's number, which is higher than any in the list but those the
/// kernel just reported. `None` if the memory is not write-watched (nor,
/// with `guarded`, view memory, which is then guarded).
pub(crate) fn writes(start: usize, end: usize, guarded: bool) -> Option<(u64, Vec<(usize, u64)>)> {
    writes_with(start, end, guarded, |j, first, last| {
        if j.sync_epochs {
            WRITTEN_EPOCHS.collect_range(first, last)
        } else {
            j.written.range(first..last).map(|(&p, &w)| (p, w)).collect()
        }
    })
}

/// Asks the same journal as [`writes`] when only the presence of a newer
/// write matters. Texture refreshes avoid collecting the page records.
pub(crate) fn writes_since(start: usize, end: usize, guarded: bool, since: u64) -> Option<(u64, bool)> {
    writes_with(start, end, guarded, |j, first, last| {
        if j.sync_epochs {
            WRITTEN_EPOCHS.any_after(first, last, since)
        } else {
            j.written.range(first..last).any(|(_, &w)| w > since)
        }
    })
}

fn writes_with<T>(
    start: usize,
    end: usize,
    guarded: bool,
    project: impl Fn(&Journal, usize, usize) -> T,
) -> Option<(u64, T)> {
    // Guarding asks Windows about the pages and protects them: a lazy view
    // is none to it yet. (Not so a view in the books alone, which is
    // guarded there: [`use_soft_views`].)
    if guarded && soft().is_none() {
        materialize(start, end.saturating_sub(start));
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let of = |j: &Journal| project(j, first, last);
    // Asked ahead with the submission's other ranges: the journal has it.
    let ahead = |j: &Journal| ahead_contains(&j.ahead, first, last).then(|| (j.ahead_asked, of(j)));
    if let Some(known) = ahead(&journal()) {
        return Some(known);
    }
    // Memory of ours whose owner tells its writes: the journal has them.
    if owned(first, last) {
        let j = journal();
        return Some((next_asking(), of(&j)));
    }
    // Read-only since an asking noted it: the bits first, then the journal.
    if guarded && published(start, end) {
        #[cfg(feature = "diagnostics")]
        {
            tally(2, 1);
            crate::faultbook::note(crate::faultbook::What::Known, first, last, 0);
        }
        let j = journal();
        return Some((next_asking(), of(&j)));
    }
    // Asked unguarded, view memory read-only by our hand keeps no written
    // pages: the kernel refuses the asking, and the answer is `None` without
    // it. Textures in view memory ask so before asking guarded: 361 refused
    // askings a frame in a Linux run's gameplay (2026-11-29).
    if !guarded && light() && PROTECTED.any(first, last) {
        return None;
    }
    // Asked, and the answer noted, with the range held: nothing else asks
    // about any of it in between.
    let _range = Asking::hold(first, last);
    if let Some(known) = ahead(&journal()) {
        return Some(known);
    }
    let mut guards_asked = false;
    // (View memory read-only by our hand: the kernel would refuse. Not
    // upstream's `not_write_watched`: the title's graphics heap is a runtime
    // placeholder that `TIDEWALK_HEAP_WRITE_WATCH` asks piece by piece.)
    let refused = guarded && light() && PROTECTED.any(first, last);
    let pages = match if refused { None } else { kernel_written(first, last) } {
        Some(pages) => pages,
        None => {
            guards_asked = true;
            if !guarded {
                return None;
            }
            #[cfg(feature = "diagnostics")]
            let guarding = std::time::Instant::now();
            let written = guard(first * PAGE, last * PAGE).map(|pages| pages.into_iter().map(|p| (p, WHOLE)).collect::<Vec<_>>());
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                let us = guarding.elapsed().as_micros() as u64;
                add(C::GuardUs, us);
                if written.is_some() {
                    add(C::Watches, 1);
                    add(C::WatchUs, us);
                    slow(us);
                }
            }
            written?
        }
    };
    if pages.is_empty() {
        // Nothing to note: the others may go on reading. Still publish clean
        // and known-hole blocks so subsequent refreshes take the lock-free
        // `published()` fast path instead of re-entering `guard()`.
        if guards_asked && light() {
            publish_range(first, last);
        }
        let j = journal();
        return Some((next_asking(), of(&j)));
    }
    let answer = {
        let mut j = journal_mut();
        let now = next_asking();
        for &(page, parts) in &pages {
            j.note(page, parts, now);
        }
        (now, of(&j))
    };
    // Noted: what the guards made clean (or know to be placeholder holes) of
    // `[first, last)` is known by its bits from now on. (The range is still
    // held: no other asking of any of it came between.)
    if guards_asked && light() {
        publish_range(first, last);
    }
    Some(answer)
}

/// Whether nothing of `[start, end)` was written that a copy with the notes
/// `copied_at` (the asking after which each page from page `base` on was taken)
/// and `ranged` (the asking after which a range that holds this one was taken
/// whole, or 0) does not hold, using a pre-snapshotted `ahead` list and
/// [`WRITTEN_EPOCHS`]. Acquires zero locks; `false` if something would have to
/// be asked.
#[allow(dead_code)] // the lock-free ask, not wired into the sweep yet
pub(crate) fn nothing_new_with(
    ahead: &[(usize, usize)],
    start: usize,
    end: usize,
    base: usize,
    copied_at: &[std::sync::atomic::AtomicU64],
    ranged: u64,
) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let known = published(start, end);
    #[cfg(feature = "diagnostics")]
    if known {
        crate::faultbook::note(crate::faultbook::What::Known, first, last, 1);
    }
    let known = known || owned(first, last);
    if !known && !ahead_contains(ahead, first, last) {
        return false;
    }
    let Some(taken) = first.checked_sub(base).and_then(|from| copied_at.get(from..last - base)) else {
        return false;
    };
    WRITTEN_EPOCHS.all_within(first, last, taken, ranged)
}

/// Zero-allocation single-range lock-free [`nothing_new_with`]: skips [`JOURNAL`]
/// entirely when `published(start, end)` is true, otherwise borrows `j.ahead`
/// without cloning.
/// With it, whether the range was known without the asking ahead (by its
/// bits, or its owner).
pub(crate) fn nothing_new_single_by(
    start: usize,
    end: usize,
    base: usize,
    copied_at: &[std::sync::atomic::AtomicU64],
    ranged: u64,
) -> (bool, bool) {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let known = published(start, end);
    #[cfg(feature = "diagnostics")]
    if known {
        crate::faultbook::note(crate::faultbook::What::Known, first, last, 1);
    }
    let known = known || owned(first, last);
    if !known && !ahead_contains(&journal().ahead, first, last) {
        return (false, known);
    }
    let Some(taken) = first.checked_sub(base).and_then(|from| copied_at.get(from..last - base)) else {
        return (false, known);
    };
    (WRITTEN_EPOCHS.all_within(first, last, taken, ranged), known)
}

/// [`nothing_new_all`]'s test of one range past the bits, `taken` cut to pages `first..last`.
fn new_in(j: &Journal, known: bool, first: usize, last: usize, taken: &[u64], ranged: u64) -> bool {
    if !known && !ahead_contains(&j.ahead, first, last) {
        return false;
    }
    (ranged != 0 || taken.iter().all(|&at| at != 0))
        && j.written.range(first..last).all(|(&page, &write)| write <= taken[page - first].max(ranged))
}

/// [`nothing_new`] of many ranges, each `(start, end, taken, ranged)` with
/// `taken` the asking after which each of its pages was taken: the bits of
/// all of them first, then the journal read once for all.
pub(crate) fn nothing_new_all(looks: &[(usize, usize, Vec<u64>, u64)]) -> Vec<bool> {
    let known: Vec<bool> = looks
        .iter()
        .map(|&(start, end, ..)| {
            let known = published(start, end);
            #[cfg(feature = "diagnostics")]
            if known {
                crate::faultbook::note(crate::faultbook::What::Known, start / PAGE, end.div_ceil(PAGE), 1);
            }
            known || owned(start / PAGE, end.div_ceil(PAGE))
        })
        .collect();
    let j = journal();
    looks
        .iter()
        .zip(known)
        .map(|((start, end, taken, ranged), known)| new_in(&j, known, start / PAGE, end.div_ceil(PAGE), taken, *ranged))
        .collect()
}

impl Tracked {
    /// Takes changed pages of `[from, to)`, cut to the tracked range. A
    /// partial page stays changed so a later take can read its other bytes.
    pub(crate) fn take(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        let (from, to) = (from.max(self.start), to.min(self.end));
        if from >= to {
            return Vec::new();
        }
        let Some((_, pages)) = writes(from, to, true) else {
            return Vec::new();
        };
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let mut new: Vec<(usize, u64)> = Vec::new();
        for (page, write) in pages {
            let last = seen.get(&page).copied();
            if last.is_some_and(|last| last >= write) || (page * PAGE).max(from) >= ((page + 1) * PAGE).min(to) {
                continue;
            }
            // Keep partial pages dirty: the caller has not taken the rest.
            if (page * PAGE).max(self.start) >= from
                && ((page + 1) * PAGE).min(self.end) <= to
            {
                seen.insert(page, write);
            }
            new.push((page, last.unwrap_or(0)));
        }
        // Of a page taken before, the parts written since, where they are
        // known (`TIDEWALK_TAKE_PARTS=0`: the page).
        let parts = if crate::toggled!("TIDEWALK_TAKE_PARTS") { parts_written(&new) } else { vec![WHOLE; new.len()] };
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for (&(page, last), &parts) in new.iter().zip(&parts) {
            for (first, past) in part_runs(if last == 0 { WHOLE } else { parts }) {
                let (start, end) = ((page * PAGE + first * KERNEL_PAGE).max(from), (page * PAGE + past * KERNEL_PAGE).min(to));
                if start >= end {
                    continue;
                }
                match ranges.last_mut() {
                    Some((_, last)) if *last == start => *last = end,
                    _ => ranges.push((start, end)),
                }
            }
        }
        ranges
    }
}

/// Guarded blocks of view memory.
const BLOCK: usize = PAGE;

/// Whether the refreshes of host copies go the light way
/// (`TIDEWALK_LIGHT_REFRESH=0`: as before): view memory nothing wrote since
/// it was last asked about is known by its bits ([`PUBLISHED`]), a copy
/// nothing of whose range changed is told so before any thread is woken
/// for it (`crate::host`, `Shadow::nothing_new`), and the ends of a range,
/// pages the range holds in part, are not copied again at every refresh
/// (`Shadow::copy_stale`).
///
/// A frame asked about view memory some 1,500 times, for nearly all of it
/// to hear that nothing was written, on up to seven threads at once, each
/// asking under the guards' one lock and behind [`ASKING`]'s: 94 ms a frame
/// of all threads' time (run record-1), most of it waiting.
pub(crate) fn light() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TIDEWALK_LIGHT_REFRESH").is_none_or(|v| v != "0"))
}

/// A bit per block of the address space, in pieces made when first needed
/// and never let go.
struct Bits([std::sync::atomic::AtomicPtr<BitsPiece>; Bits::PIECES]);

/// The bits of 4 GiB.
type BitsPiece = [std::sync::atomic::AtomicU64; Bits::WORDS];

impl Bits {
    const WORDS: usize = 1 << 10;
    /// 128 TiB, what a process has.
    const PIECES: usize = 1 << 15;

    const fn new() -> Bits {
        Bits([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Bits::PIECES])
    }

    fn piece(&self, word: usize) -> Option<&BitsPiece> {
        let piece = self.0.get(word / Bits::WORDS)?.load(std::sync::atomic::Ordering::Acquire);
        // SAFETY: null, or a piece made by `set`, which is never freed.
        unsafe { piece.as_ref() }
    }

    fn set(&self, block: usize) {
        self.swap_on(block);
    }

    /// Sets it; whether it was set already (so too of a block outside the
    /// address space, which has no bit).
    fn swap_on(&self, block: usize) -> bool {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, SeqCst};
        let word = block / 64;
        let Some(place) = self.0.get(word / Bits::WORDS) else {
            return true;
        };
        if place.load(Acquire).is_null() {
            let piece: Box<BitsPiece> = Box::new([const { std::sync::atomic::AtomicU64::new(0) }; Bits::WORDS]);
            let piece = Box::into_raw(piece);
            if place.compare_exchange(std::ptr::null_mut(), piece, AcqRel, Acquire).is_err() {
                // SAFETY: made just now, and another thread's is there.
                drop(unsafe { Box::from_raw(piece) });
            }
        }
        let bit = 1 << (block % 64);
        let was = self.piece(word).is_none_or(|piece| piece[word % Bits::WORDS].fetch_or(bit, SeqCst) & bit != 0);
        if !was && std::ptr::eq(self, &BESIDE) {
            moved(block * BLOCK, (block + 1) * BLOCK);
        }
        was
    }

    /// [`moved`] of the blocks `[first, last)` of [`PUBLISHED`], after they were unset.
    fn unset(&self, first: usize, last: usize) {
        if std::ptr::eq(self, &PUBLISHED) {
            moved(first * BLOCK, last * BLOCK);
        }
    }

    /// Sixty-four of them.
    fn word(&self, word: usize) -> u64 {
        self.piece(word).map_or(0, |piece| piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Whether it was set, and is no more.
    fn take(&self, block: usize) -> bool {
        let taken = self.any(block, block + 1) && {
            let (word, bit) = (block / 64, 1 << (block % 64));
            self.piece(word)
                .is_some_and(|piece| piece[word % Bits::WORDS].fetch_and(!bit, std::sync::atomic::Ordering::SeqCst) & bit != 0)
        };
        if taken {
            self.unset(block, block + 1);
        }
        taken
    }

    fn clear(&self, block: usize) {
        let word = block / 64;
        if let Some(piece) = self.piece(word) {
            // Ahead of the protection's change, and seen by whoever the
            // writer tells of its write.
            piece[word % Bits::WORDS].fetch_and(!(1 << (block % 64)), std::sync::atomic::Ordering::SeqCst);
            self.unset(block, block + 1);
        }
    }

    /// Clears those of `[first, last)`.
    fn clear_all(&self, first: usize, last: usize) {
        // (No bit past the address space's end.)
        let last = last.min(Bits::PIECES * Bits::WORDS * 64);
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            match self.piece(word) {
                Some(piece) => {
                    piece[word % Bits::WORDS].fetch_and(!mask, std::sync::atomic::Ordering::SeqCst);
                    block = until;
                }
                // None of the piece's.
                None => block = (word / Bits::WORDS + 1) * Bits::WORDS * 64,
            }
        }
        self.unset(first, last);
    }

    /// Whether a bit of `[first, last)` is set.
    fn any(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            match self.piece(word) {
                Some(piece) => {
                    if piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::SeqCst) & mask != 0 {
                        return true;
                    }
                    block = until;
                }
                // None of the piece's.
                None => block = (word / Bits::WORDS + 1) * Bits::WORDS * 64,
            }
        }
        false
    }

    /// Whether the bits of all of `[first, last)` are set (not so of none).
    fn all(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            let Some(piece) = self.piece(word) else {
                return false;
            };
            if piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::Acquire) & mask != mask {
                return false;
            }
            block = until;
        }
        first < last
    }
}

/// The blocks that are read-only by our hand, not written since, and of
/// which the journal holds every write from before that: for those, what
/// [`writes`] answers is in the journal, and neither the kernel, nor the
/// guards' lock, nor [`ASKING`] need be asked.
///
/// Why that is so: a block's bit is set under the guards' lock while the
/// block is clean, by the asking that made it clean, after that asking noted
/// in the journal what it found ([`publish`]). It is cleared under the same
/// lock, before the block becomes writable again ([`open`]) or is forgotten
/// ([`title_memory_remapped`]). So while the bit is set nothing can have
/// written the block through this address, and who sees the bit and looks
/// at the journal after that finds every earlier write in it. A write that
/// comes while the bit is looked at is no different from one that comes just
/// after an asking: the next asking finds the block open.
///
/// So too for the blocks of placeholders that were copied as zeros
/// (`Guards::held`): nothing can be there before the runtime maps it, and
/// it tells of that ([`title_memory_remapped`]) before the title is.
static PUBLISHED: Bits = Bits::new();

/// The blocks read-only by our hand, or about to be: set under the guards'
/// lock ahead of the protection, cleared under it when the block is open
/// again. Who finds none set has no guard to open and need not wait for the
/// lock ([`writing`]): some 700 pieces a frame are landed in memory that is
/// no view.
static PROTECTED: Bits = Bits::new();

/// The blocks the title's bytes were put in beside their guards
/// ([`put_beside`]) and that no asking has told as written since. Such a
/// block is as it was else: read-only, clean, and an asking that finds its
/// bit here takes the bit and tells it as written.
///
/// The bit is set when the bytes are in, at every view of the page, and
/// [`PUBLISHED`]'s is cleared after that. So an asking either finds the bit
/// or came before the title's thread went on from its write; and who takes
/// the bit reads the bytes after.
///
/// A write fault that opens a block without the guards' lock
/// ([`open_unlocked`]) sets it as well, for the block and for every other
/// view of its page, before the block can be written: those are told as
/// written by the next asking that finds them, as these are, whatever the
/// guards' notes of them still say. A change of what the address shows
/// ([`title_memory_remapped`], [`title_memory_unmapping`]) forgets the bit:
/// the block is told as written then anyway.
static BESIDE: Bits = Bits::new();

/// The blocks a write fault is opening, or has opened, without the guards'
/// lock ([`open_unlocked`]), until the next holder of the lock has brought
/// the guards' notes of them up to date ([`settle`]); the fault that sets a
/// block's bit owns it, and a fault that finds it set goes the locked way.
/// Such a block is told as written at every asking and left as it is: it is
/// not made read-only, nor noted clean or published, nor counted read-only
/// for another view of its page ([`protect_alias`]).
///
/// Why no write is missed: the fault sets this bit and [`BESIDE`]'s, and
/// clears [`PUBLISHED`]'s, all before the block is writable. Until the notes
/// are settled the guards may still have the block read-only and clean: who
/// relies on those notes under the lock (an asking, [`publish`], a guard of
/// another view) looks at this bit first, and who notes the block published
/// looks at it after, and takes the note back if it is set, as for
/// `BESIDE`. Whoever asks by the bits alone finds `PUBLISHED`'s cleared or
/// `BESIDE`'s set, as for bytes put in beside the guard. The fault is
/// settled under the lock by whoever takes it next, before anything else
/// (`guards`): a write the title makes after the fault, and before it asks
/// for anything to be taken, is in the guards' notes when the asking is.
static OPENING: Bits = Bits::new();

/// Of the blocks in [`OPENING`], those whose protection the fault has
/// changed: read-write from here until the fault is settled (nothing makes a
/// block of `OPENING` read-only). Set after the change, cleared by
/// [`settle`] before `OPENING`'s bit is.
///
/// For the other faults on the same block: they waited for it by asking
/// Windows whether the address was writable (`VirtualQuery`), which in a
/// cutscene took 0.3 to 0.4 ms a call on the title's threads, 35 to 46 calls
/// a frame, 11 to 15 ms a frame (CREDITS.md#p13 timelines opt8
/// tl.55 and tl.70: the query waits for the address space lock behind the
/// opening fault's change of protection). The bit answers it.
///
/// Ported from CREDITS.md#p14 (GPL-3.0-or-later).
static OPEN_DONE: Bits = Bits::new();

/// Whether a write fault that waits for another's opening of its block, or
/// finds the block guarded no more, asks Windows whether the address is
/// writable before the write is made again (`TIDEWALK_FAULT_ASK=1`: as
/// before; off by default: [`OPEN_DONE`] and [`again`]).
fn fault_asks() -> bool {
    crate::asked_for!("TIDEWALK_FAULT_ASK")
}

thread_local! {
    /// The address this thread's last write fault was sent back to without
    /// a question to Windows ([`again`]), how often in a row, and when last.
    static AGAIN: std::cell::Cell<(usize, u32, Option<std::time::Instant>)> =
        const { std::cell::Cell::new((0, 0, None)) };
}

/// Whether this thread's write to `at`, which faulted, is made again with no
/// question asked: the block is open by what our bits say, so the write goes
/// through. `most` times in a row for one address (each within a millisecond
/// of the one before); after that `false`, and the caller asks Windows, as
/// before: what is read-only for another reason than ours faults `most`
/// times more and is then looked at as it always was.
fn again(at: usize, most: u32) -> bool {
    again_at(at, most, std::time::Instant::now())
}

fn again_at(at: usize, most: u32, now: std::time::Instant) -> bool {
    const NEAR: std::time::Duration = std::time::Duration::from_millis(1);
    let (last, times, when) = AGAIN.get();
    let recent = last == at && when.is_some_and(|w| now.saturating_duration_since(w) < NEAR);
    let times = if recent { times } else { 0 };
    if times >= most {
        AGAIN.set((at, times, Some(now)));
        return false;
    }
    AGAIN.set((at, times + 1, Some(now)));
    true
}

/// The other views of the pages of the blocks in [`OPENING`]: written by way
/// of a view a fault opened, and read-only still. Told as written at every
/// asking, and not noted clean or published, until the fault is settled,
/// which takes their clean notes.
static TOLD: Bits = Bits::new();

/// The blocks being made read-only outside the guards' lock ([`arm`],
/// `TIDEWALK_ARM_OUTSIDE=1` or `TIDEWALK_ARM_SOFT_OUTSIDE=1`): noted guarded but not clean, the protection call
/// under way. Whoever would open them, forget them, count them read-only or
/// note them clean waits until their bit is clear ([`wait_armed`]); the
/// arming thread clears it without the lock, so a holder may wait.
static ARMING: Bits = Bits::new();

/// Runs in [`ARMING`] now: the waits' quick way out.
static ARMING_RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Diagnostics, since the last line: runs armed outside the lock, their
/// blocks, and runs armed under it.
#[cfg(feature = "diagnostics")]
static ARMED: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// [`ARMED`], taken, per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn armed(frames: f64) -> [f64; 3] {
    std::array::from_fn(|i| ARMED[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames)
}

/// Waits until no block of `[first, last)` is being armed outside the lock.
fn wait_armed(first: usize, last: usize) {
    use std::sync::atomic::Ordering::SeqCst;
    if ARMING_RUNS.load(SeqCst) == 0 {
        return;
    }
    // (No bit past the address space's end: a write's range can be huge.)
    let last = last.min(Bits::PIECES * Bits::WORDS * 64);
    // This thread's own (`cover_pending`): made now, or it would wait for itself.
    if LATER.try_with(|later| later.borrow().iter().any(|block| (first..last).contains(block))).unwrap_or(false) {
        cover_pending(true);
    }
    let mut spins = 0u32;
    while ARMING.any(first, last) {
        spins += 1;
        if spins < 64 {
            std::hint::spin_loop();
        } else {
            std::thread::yield_now();
        }
    }
}

/// Whether guards are armed outside the guards' lock (`TIDEWALK_ARM_OUTSIDE=1`).
fn arm_outside() -> bool {
    #[cfg(test)]
    if OUTSIDE_IN_TEST.get() {
        return true;
    }
    crate::asked_for!("TIDEWALK_ARM_OUTSIDE")
}

/// Whether runs with views in the runtime's books alone are armed outside
/// the guards' lock too (`TIDEWALK_ARM_SOFT_OUTSIDE=1`, which arms the others
/// there as `TIDEWALK_ARM_OUTSIDE=1` does): their blocks in the books are
/// guarded there under the lock, the rest of the run outside it ([`arm`]).
fn arm_soft_outside() -> bool {
    #[cfg(test)]
    if SOFT_OUTSIDE_IN_TEST.get() {
        return true;
    }
    crate::asked_for!("TIDEWALK_ARM_SOFT_OUTSIDE")
}

/// Whether [`guard`] reads the runtime's books of its range only once it
/// arms a run (`TIDEWALK_GUARDS_LEAN=1`; flipped while the title runs by
/// `TIDEWALK_AB`).
fn guards_lean() -> bool {
    #[cfg(test)]
    if LEAN_IN_TEST.get() {
        return true;
    }
    crate::asked_for!("TIDEWALK_GUARDS_LEAN")
}

/// Whether [`protect_alias`] leaves its protection call to when this thread
/// lets the guards' lock go (`TIDEWALK_COVER_LATER=1`; flipped while the
/// title runs by `TIDEWALK_AB`; [`cover_pending`]).
fn cover_later() -> bool {
    #[cfg(test)]
    if LATER_IN_TEST.get() {
        return true;
    }
    crate::asked_for!("TIDEWALK_COVER_LATER")
}

thread_local! {
    /// The blocks [`protect_alias`] noted guarded, and put in [`ARMING`],
    /// whose protection calls this thread makes when it lets the guards'
    /// lock go ([`cover_pending`]).
    static LATER: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Diagnostics, since the last line: [`cover_pending`]'s protection calls
/// made after the guards' lock was let go, their nanoseconds, those made
/// under it after all (this thread waited for one of its own), and those
/// refused.
#[cfg(feature = "diagnostics")]
static COVERED_LATER: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Makes read-only the blocks [`protect_alias`] left to this thread
/// ([`LATER`]); `held`: with the guards' lock held.
///
/// Why no write is missed. Such a block is another view of a page whose
/// guarded block the asking noted clean, under the lock, as if this one were
/// read-only; that asking reports the guarded block as written to its
/// caller, who copies it after the asking returns, and the asking returns
/// only after these calls ([`GuardsHeld`] makes them as it lets the lock go).
/// A write through this view before its call is in memory before that copy.
/// One after its call faults; the fault waits for the block's [`ARMING`] bit
/// ([`wait_armed`]), cleared after the call, and opens the view, which is in
/// [`ALIASED`] (set under the lock before), so the guarded block is told as
/// written, as for a view made read-only under the lock. Until the bit is
/// clear, nobody else counts the block read-only, opens it, forgets it or
/// notes it clean: they wait, without this thread, which needs no lock for
/// the calls. A call refused leaves the block writable: it is settled as one
/// a fault opened without the lock ([`cover_refused`]), before its bit is
/// cleared, so the guarded block is told as written at the next asking.
fn cover_pending(held: bool) {
    use std::sync::atomic::Ordering::SeqCst;
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    // (Read by the diagnostics and the tests alone.)
    let _ = held;
    let Ok(blocks) = LATER.try_with(|later| std::mem::take(&mut *later.borrow_mut())) else {
        return;
    };
    if blocks.is_empty() {
        return;
    }
    #[cfg(test)]
    if !held && let Some(hook) = COVER_HOOK.get() {
        hook();
    }
    for &block in &blocks {
        let mut old = 0;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        // SAFETY: title view memory; only its protection changes.
        let mut done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READONLY, &mut old) } != 0;
        if done && !matches!(old, PAGE_READWRITE | PAGE_READONLY) {
            // Not for us to guard: as it was.
            // SAFETY: as above.
            unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
            done = false;
        }
        #[cfg(feature = "diagnostics")]
        {
            use std::sync::atomic::Ordering::Relaxed;
            let ns = started.elapsed().as_nanos() as u64;
            tally(5, 1);
            tally(8, ns);
            if held {
                protected_held(1, ns);
                COVERED_LATER[2].fetch_add(1, Relaxed);
            } else {
                COVERED_LATER[0].fetch_add(1, Relaxed);
                COVERED_LATER[1].fetch_add(ns, Relaxed);
            }
            if done {
                crate::faultbook::note(crate::faultbook::What::Alias, block, 0, 0);
            } else {
                COVERED_LATER[3].fetch_add(1, Relaxed);
            }
        }
        if !done {
            cover_refused(block);
        }
        ARMING.clear(block);
    }
    ARMING_RUNS.fetch_sub(1, SeqCst);
}

/// A block [`cover_pending`] could not make read-only, noted guarded: taken
/// as one a write fault opened without the guards' lock ([`open_unlocked`],
/// whose bits these are): it and every other view of its page are told as
/// written, and the next holder of the lock takes its notes back ([`settle`]).
fn cover_refused(block: usize) {
    use std::sync::atomic::Ordering::SeqCst;
    let others: Vec<usize> =
        crate::inplace::pages_of(block * BLOCK).into_iter().map(|page| page / BLOCK).filter(|&other| other != block).collect();
    // (Set already: a fault opens it, and settles its notes.)
    let mine = !OPENING.swap_on(block);
    for &other in &others {
        if mine {
            TOLD.set(other);
        }
        BESIDE.set(other);
        PUBLISHED.clear(other);
    }
    BESIDE.set(block);
    PUBLISHED.clear(block);
    if mine {
        let mut opened = OPENED.lock().unwrap_or_else(|e| e.into_inner());
        opened.push(Opened { block, at: std::time::Instant::now(), others, hot: None, took: true });
        TO_SETTLE.store(opened.len(), SeqCst);
    }
}

/// Makes [`LATER`]'s calls as its [`GuardsHeld`] lets the guards' lock go:
/// dropped after the lock's own guard.
struct CoverLater;

impl Drop for CoverLater {
    fn drop(&mut self) {
        cover_pending(false);
    }
}

#[cfg(test)]
thread_local! {
    /// [`cover_later`], for this thread's askings.
    static LATER_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Called by [`cover_pending`] after the lock is let go, before its calls.
    static COVER_HOOK: std::cell::Cell<Option<fn()>> = const { std::cell::Cell::new(None) };
    /// [`guards_lean`], for this thread's askings.
    static LEAN_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// [`arm_outside`], for this thread's askings.
    static OUTSIDE_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// [`arm_soft_outside`], for this thread's askings.
    static SOFT_OUTSIDE_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Called by [`arm`] outside the lock: before the protection call
    /// (`false`) and after it, its bits clear (`true`).
    static ARM_HOOK: std::cell::Cell<Option<fn(bool)>> = const { std::cell::Cell::new(None) };
}

/// The blocks in `Guards::aliased`, for a fault that takes no lock: one that
/// finds its block's bit here tells the other views of its page as written,
/// as [`open`] does; one that does not, opens its block alone. The bit is
/// set before [`protect_alias`] looks at [`OPENING`]'s, and a fault sets that
/// before it looks here: of a fault and a guard that counts the block
/// read-only for another view, one sees the other.
static ALIASED: Bits = Bits::new();

/// A block a write fault opened without the guards' lock, when, the other
/// views of its page it told as written ([`TOLD`]), and [`hot`] as the
/// faulting thread found it; `took`: the fault made it writable. (Not when
/// another opened it, and it was settled, between this fault and its look:
/// the guards may have taken it again since, and keep it.)
struct Opened {
    block: usize,
    at: std::time::Instant,
    others: Vec<usize>,
    hot: Option<std::time::Duration>,
    /// The fault made the block writable; false when another fault opened it
    /// and it was settled in between, so a newer guard must be kept.
    took: bool,
}

/// Those whose notes are not settled yet ([`settle`]), and how many.
static OPENED: Mutex<Vec<Opened>> = Mutex::new(Vec::new());
static TO_SETTLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether a write fault opens a guarded block without the guards' lock
/// (`TIDEWALK_FAULT_UNLOCKED=0` turns it off; on by default, or flipped while
/// the title runs by `TIDEWALK_AB`).
///
/// Under the lock the title's threads waited for it more than they did
/// anything else in a fault: of 281 ms in the handler in 14 frames of play
/// (2,729 faults), 252 ms were waits for the guards' lock, up to 5 ms at a
/// time, most of them behind other faults that were waiting too, the rest
/// behind refreshes guarding; the faults themselves took 8 microseconds at
/// the median (timeline tl.190; tl.130 and tl2's tl.185 the same). Here the
/// fault changes the protection and the bits itself, and the guards' notes
/// of the block are brought up to date by the next holder of the lock
/// ([`settle`]); [`OPENING`] says why that misses nothing. A fault on a
/// block another thread is opening waits for that one (100 microseconds at
/// most), and one with every view of its page to open
/// (`TIDEWALK_OPEN_ONE_VIEW=0`) goes the locked way.
fn unlocked() -> bool {
    #[cfg(test)]
    if UNLOCKED_IN_TEST.get() {
        return true;
    }
    crate::toggled!("TIDEWALK_FAULT_UNLOCKED")
}

#[cfg(test)]
thread_local! {
    /// [`unlocked`], for this thread's faults.
    static UNLOCKED_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Held by every test that maps, guards or asks about views of its own: the
/// guards, the views and the askings are global, so tests beside each other
/// see each other's. A view one test maps beside another's guarded block
/// makes that block be told as written again (a range a test expects clean
/// came back with its page), and one test's asking can take a write another
/// waits for. (After CREDITS.md#p88.) A test that runs others as part
/// of it (`faults_that_take_no_lock_tell_the_same`) holds it for them: on the
/// thread that holds it, it is not taken again.
#[cfg(test)]
pub(crate) fn one_view_test() -> ViewTest {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if VIEW_TEST_HELD.get() {
        return ViewTest(None);
    }
    let held = ONE.lock().unwrap_or_else(|e| e.into_inner());
    VIEW_TEST_HELD.set(true);
    ViewTest(Some(held))
}

#[cfg(test)]
thread_local! {
    /// Whether this thread holds [`one_view_test`]'s lock.
    static VIEW_TEST_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`one_view_test`]'s hold: the lock, unless this thread had it already.
#[cfg(test)]
pub(crate) struct ViewTest(Option<std::sync::MutexGuard<'static, ()>>);

#[cfg(test)]
impl Drop for ViewTest {
    fn drop(&mut self) {
        if self.0.take().is_some() {
            VIEW_TEST_HELD.set(false);
        }
    }
}

/// Diagnostics, since the last line: write faults opened under the lock,
/// nanoseconds waiting for it, nanoseconds holding it; opened without it,
/// nanoseconds of that; and those that went the locked way after all.
#[cfg(feature = "diagnostics")]
static FAULTS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// Opens guarded block `block` for a write fault without the guards' lock
/// ([`unlocked`]); whether it is writable now. `false`: the caller opens it
/// under the lock, as before, with nothing changed here but what that does
/// again (another thread is opening it, every view is to be opened, or its
/// protection could not be changed).
fn open_unlocked(block: usize) -> bool {
    use std::sync::atomic::Ordering::{Relaxed, SeqCst};
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    if OPENING.swap_on(block) {
        return false;
    }
    // (Looked at after the bit above is set: see `ALIASED`.)
    let others: Vec<usize> = if ALIASED.any(block, block + 1) {
        if !open_one_view() {
            // Nothing done yet: as if the bit had never been set.
            OPENING.clear(block);
            return false;
        }
        crate::inplace::pages_of(block * BLOCK).into_iter().map(|page| page / BLOCK).filter(|&other| other != block).collect()
    } else {
        Vec::new()
    };
    // All told as written before the first can be.
    for &other in &others {
        TOLD.set(other);
        BESIDE.set(other);
    }
    BESIDE.set(block);
    for &other in &others {
        PUBLISHED.clear(other);
    }
    PUBLISHED.clear(block);
    put_count(block).store(0, Relaxed);
    let at = std::time::Instant::now();
    let mut old = 0;
    // SAFETY: a block we made read-only.
    let mut done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READWRITE, &mut old) } != 0;
    // `old == PAGE_READWRITE`: another fault had already made it writable,
    // and this one found it so; a guard taken since must be kept.
    let took = !(done && old == PAGE_READWRITE);
    if done && !matches!(old, PAGE_READONLY | PAGE_READWRITE) {
        // Not what we left there (as in `unguard`): other memory's, which
        // keeps its protection.
        // SAFETY: as above.
        unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
        done = false;
    }
    if done {
        OPEN_DONE.set(block);
    }
    #[cfg(feature = "diagnostics")]
    let told = others.len();
    // After the protection: who settles it may let the block be guarded again.
    {
        let mut opened = OPENED.lock().unwrap_or_else(|e| e.into_inner());
        opened.push(Opened { block, at, others, hot: hot(), took });
        TO_SETTLE.store(opened.len(), SeqCst);
    }
    #[cfg(feature = "diagnostics")]
    {
        tally(8, at.elapsed().as_nanos() as u64);
        if done {
            let ns = began.elapsed().as_nanos() as u64;
            FAULTS[3].fetch_add(1, Relaxed);
            FAULTS[4].fetch_add(ns, Relaxed);
            crate::faultbook::note(crate::faultbook::What::Unlocked, block, told, ns);
        }
    }
    done
}

/// Brings into the guards' notes the blocks faults opened without their lock
/// ([`open_unlocked`]): as [`open`] and [`unguard`] do for a block a write
/// fault opened, but for the protection, which is changed already. Done by
/// whoever takes the lock, before anything else ([`guards`]).
fn settle(g: &mut Guards) {
    use std::sync::atomic::Ordering::SeqCst;
    if TO_SETTLE.load(SeqCst) == 0 {
        return;
    }
    let opened = {
        let mut opened = OPENED.lock().unwrap_or_else(|e| e.into_inner());
        TO_SETTLE.store(0, SeqCst);
        std::mem::take(&mut *opened)
    };
    for Opened { block, at, mut others, hot, took } in opened {
        if !took {
            // Writable already: what guards it now came after. Undone, the
            // block stayed read-only with no guard, and the next write was
            // an access violation nobody took.
            // Another fault opened this block and was settled in between, so
            // a guard taken since is still the one that owns the memory.
            // Leave it, its notes and PUBLISHED alone: clear only this
            // entry's bits, or `unsettled` would stay true for ever.
            for &other in &others {
                TOLD.clear(other);
            }
            OPEN_DONE.clear(block);
            OPENING.clear(block);
            continue;
        }
        if g.aliased.contains(block) {
            if others.is_empty() {
                // Guarded with its other views after the fault looked: they
                // were not clean then (one is made so only with every other
                // view read-only and none being opened), and are not now.
                others = crate::inplace::pages_of(block * BLOCK)
                    .into_iter()
                    .map(|page| page / BLOCK)
                    .filter(|&other| other != block)
                    .collect();
            }
            g.unalias(block);
        }
        for &other in &others {
            g.clean.remove(other);
            PUBLISHED.clear(other);
        }
        if g.protected.remove(block) {
            g.clean.remove(block);
            g.soft.remove(block);
            PUBLISHED.clear(block);
            PROTECTED.clear(block);
        }
        g.opened_at(block, at, hot);
        // (Another fault may have told the same views: they are not clean
        // now, and its own block keeps them so, `protect_alias`.)
        for &other in &others {
            TOLD.clear(other);
        }
        OPEN_DONE.clear(block);
        OPENING.clear(block);
    }
}

/// Whether a block of `[first, last)` is being opened by a fault without the
/// guards' lock, or is another view of such a block's page, and the guards'
/// notes of it are not settled yet.
fn unsettled(first: usize, last: usize) -> bool {
    OPENING.any(first, last) || TOLD.any(first, last)
}

/// How much was put into a block beside its guard since it was last told as
/// written (`crate::titlewrite::MOST`), by a few bits of its number.
static PUT: [std::sync::atomic::AtomicU32; 1 << 13] = [const { std::sync::atomic::AtomicU32::new(0) }; 1 << 13];

fn put_count(block: usize) -> &'static std::sync::atomic::AtomicU32 {
    &PUT[block % PUT.len()]
}

/// Whether [`put_beside`] put it there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Beside {
    Done,
    /// The block has had its share.
    Full,
    /// Not guarded, or there is no other way to its page, or the runtime is
    /// changing a mapping.
    Cannot,
}

/// Whether a block of `[at, at + len)` is (or is about to be) read-only by
/// our hand. `len` is not 0.
#[inline]
pub(crate) fn guards_any(at: usize, len: usize) -> bool {
    PROTECTED.any(at / BLOCK, (at.saturating_add(len) - 1) / BLOCK + 1)
}

/// The title's bytes for a guarded block, put in by `put` at our own view of
/// the same page: it is given what to add to an address of the block (as by
/// `wrapping_add`). `weight`: how much of the block's share it is.
pub(crate) fn put_beside(block: usize, weight: u32, put: impl FnOnce(usize)) -> Beside {
    use std::sync::atomic::Ordering::Relaxed;
    // (Being opened by a fault that took no lock: guarded no more.)
    if !light() || !view_guard() || !PROTECTED.any(block, block + 1) || OPENING.any(block, block + 1) {
        return Beside::Cannot;
    }
    let count = put_count(block);
    if count.load(Relaxed) + weight > crate::titlewrite::MOST {
        return Beside::Full;
    }
    // No mapping changes until all is told: a view of the page that came
    // after the look at them would not be.
    let Some(_reading) = title_memory_reading_now() else {
        return Beside::Cannot;
    };
    let Some((page, shown)) = crate::inplace::beside_page(block * BLOCK) else {
        return Beside::Cannot;
    };
    put(page.wrapping_sub(block * BLOCK));
    count.fetch_add(weight, Relaxed);
    for view in shown.iter().filter(|&&view| view != 0) {
        BESIDE.set(view / BLOCK);
    }
    for view in shown.iter().filter(|&&view| view != 0) {
        PUBLISHED.clear(view / BLOCK);
    }
    Beside::Done
}

/// A faulting store of the title's leaves `block` as it is: whether it may be
/// left out (until that has been so often, since the block was taken, that
/// the faults cost more than opening it).
pub(crate) fn nothing_put(block: usize) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let count = put_count(block);
    count.load(Relaxed) < crate::titlewrite::MOST && count.fetch_add(1, Relaxed) < crate::titlewrite::MOST
}

/// Descriptor heap hooks (`crate::heap_hooks`): the 64 KiB block of title
/// memory at `at` was written through our own view of its page, with no
/// fault. It is told as written at every address the title shows the page
/// at, as [`put_beside`] tells it: the guard stays, the block is no longer
/// known by its bit, and the next asking takes it.
pub(crate) fn written_beside(at: usize) {
    let page = at / BLOCK * BLOCK;
    let mut views = crate::inplace::pages_of(page);
    if views.is_empty() {
        views.push(page);
    }
    for &view in &views {
        BESIDE.set(view / BLOCK);
    }
    for view in views {
        PUBLISHED.clear(view / BLOCK);
    }
}

/// Descriptor heap hooks: the blocks of `[first, last)` that are neither
/// guarded nor known to be unmapped (memory that is to stay guarded, and was
/// opened by a change of mapping or by a write of ours).
pub(crate) fn unguarded(first: usize, last: usize) -> Vec<usize> {
    let g = guards();
    (first..last)
        .filter(|&block| !g.protected.contains(block) && !g.absent.contains(block))
        .collect()
}

/// The title is about to write block by block around `at`: as by a fault.
pub(crate) fn opened_for_writing(at: usize) {
    let mut g = guards();
    if open(&mut g, at, at + 1) != 0 {
        g.opened(at / BLOCK);
    }
}

/// An asking made blocks in `[first, last)` clean (or confirmed known
/// placeholder holes) and noted any writes in the journal.
fn publish_range(first: usize, last: usize) {
    let g = guards();
    for word in first / 64..last.div_ceil(64) {
        let mask = in_word(word * 64, first, last);
        let ok = (g.clean.word(word) | g.held.word(word)) & mask;
        for bit in BitsOf(ok) {
            let page = word * 64 + bit;
            if !unsettled(page, page + 1) {
                PUBLISHED.set(page);
                if BESIDE.any(page, page + 1) || unsettled(page, page + 1) {
                    PUBLISHED.clear(page);
                }
            }
        }
    }
}

fn clean_or_held(g: &Guards, first: usize, last: usize) -> bool {
    for word in first / 64..last.div_ceil(64) {
        let mask = in_word(word * 64, first, last);
        if (g.clean.word(word) | g.held.word(word)) & mask != mask {
            return false;
        }
    }
    true
}

/// Whether placeholders are known for what they are (`TIDEWALK_KNOWN_HOLES=0`:
/// every hole is looked at at every asking, as before).
///
/// Most ranges asked about have holes, reservations the title maps its pages
/// into as it streams (231,000 regions, 1,125 of a frame's 1,530 asked view
/// ranges, run next1-1). Such a range was never known whole: each asking put
/// a question to Windows for each of its holes, under the guards' lock, and
/// 111 ms a frame of all threads' time went into waiting for that lock.
fn known_holes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TIDEWALK_KNOWN_HOLES").is_none_or(|v| v != "0") && light())
}

/// Whether `block` lies in a placeholder: a reservation in which pages come
/// to be only by mapping a view (or an allocation) in its place, which an
/// ordinary commit cannot do.
fn placeholder(block: usize) -> bool {
    /// `MEMORY_REGION_INFORMATION` (ntddk).
    #[repr(C)]
    #[derive(Default)]
    struct Region {
        allocation_base: usize,
        allocation_protect: u32,
        region_type: u32,
        region_size: usize,
        commit_size: usize,
        partition_id: usize,
        node_preference: usize,
    }
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQueryVirtualMemory(
            process: *mut std::ffi::c_void,
            at: *const std::ffi::c_void,
            class: u32,
            out: *mut std::ffi::c_void,
            len: usize,
            returned: *mut usize,
        ) -> i32;
    }
    // (Class 3 answers with the kind of memory in that word, not the flags.)
    const MEMORY_REGION_INFORMATION_EX: u32 = 7;
    const PLACEHOLDER_RESERVATION: u32 = 1 << 8;
    // `STATUS_INVALID_INFO_CLASS`: a host that does not know the class
    // (Wine and Proton). There the runtime's own placeholders tell
    // ([`title_placeholder_reserved`]); else no hole was ever known and each
    // asking put a question to the host for each of them (16,000 a frame
    // under the guards' lock on Proton, 50 ms a frame of all threads' time
    // waiting for it).
    const STATUS_INVALID_INFO_CLASS: i32 = 0xC000_0003_u32 as i32;
    static UNKNOWN_CLASS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if reserved_placeholder(block) {
        return true;
    }
    if UNKNOWN_CLASS.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    let mut region = Region::default();
    // SAFETY: the answer's room and its size.
    let status = unsafe {
        NtQueryVirtualMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            (block * BLOCK) as *const _,
            MEMORY_REGION_INFORMATION_EX,
            (&raw mut region).cast(),
            size_of::<Region>(),
            std::ptr::null_mut(),
        )
    };
    if status == STATUS_INVALID_INFO_CLASS {
        if !UNKNOWN_CLASS.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::info!(
                "the host does not tell placeholders (MemoryRegionInformationEx): the runtime's own reservations are taken instead"
            );
        }
        return reserved_placeholder(block);
    }
    status >= 0 && region.region_type & PLACEHOLDER_RESERVATION != 0
}

/// The title's placeholder reservations as the runtime made them: start to
/// end, in bytes. Asked only where the host cannot tell placeholders
/// ([`placeholder`]).
static PLACEHOLDERS: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

/// The runtime reserved `[at, at + len)` for the title as a placeholder,
/// into which pages come only by mapping a view (or an allocation) in its
/// place. Splitting it later keeps every part a placeholder.
pub fn title_placeholder_reserved(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    PLACEHOLDERS.lock().unwrap_or_else(|e| e.into_inner()).insert(at, at.saturating_add(len));
}

/// Whether `block` lies in a placeholder the runtime reserved.
fn reserved_placeholder(block: usize) -> bool {
    let at = block * BLOCK;
    let held = PLACEHOLDERS.lock().unwrap_or_else(|e| e.into_inner());
    held.range(..=at).next_back().is_some_and(|(_, &end)| at + BLOCK <= end)
}

/// The reservations of [`PLACEHOLDERS`] that `[at, at + len)` frees (with no
/// length: the one beginning at `at`) are none any more.
fn placeholders_freed(at: usize, len: usize) {
    let mut held = PLACEHOLDERS.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_empty() {
        return;
    }
    if len == 0 {
        held.remove(&at);
        return;
    }
    let end = at.saturating_add(len);
    let gone: Vec<usize> = held.range(..end).filter(|&(_, &e)| e > at).map(|(&s, _)| s).collect();
    for start in gone {
        held.remove(&start);
    }
}

/// The runtime gave the title memory at `[at, at + len)`, allocated or
/// committed: what was known of holes there is asked again.
pub fn title_memory_allocated(at: usize, len: usize) {
    refusals_given(at, len);
    cold_open_range(at, len);
    if len == 0 || !known_holes() {
        return;
    }
    let mut g = guards();
    let blocks: Vec<usize> = g.held.range(at / BLOCK..at.saturating_add(len).div_ceil(BLOCK)).collect();
    for block in blocks {
        g.held.remove(block);
        PUBLISHED.clear(block);
    }
}

/// Whether the runtime backs the title's 32-bit graphics heap with private
/// memory under the write watch instead of views of its pages
/// (`TIDEWALK_HEAP_WRITE_WATCH=1`; off unless asked for; `xmem`'s
/// `map_private`). Its changes are then asked of the kernel, as other
/// private title memory's are: no guards, no faults, no guards' lock there.
pub fn heap_write_watch() -> bool {
    // (Read once, `TIDEWALK_AB` or not: the heap is mapped one way or the other, and given back the same way.)
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TIDEWALK_HEAP_WRITE_WATCH").is_some_and(|v| v == "1"))
}

/// The heap's reservations, told by the runtime with [`heap_write_watch`]
/// on: for the line that says what asking about them costs and whether
/// faults still land there ([`heap_line`]). None with it off.
static HEAP: RwLock<Vec<(usize, usize)>> = RwLock::new(Vec::new());
static HEAP_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Since the last line: kernel askings that touched the heap, 4 KiB pages
/// they found written in it, their nanoseconds, write faults in it. Then,
/// since the start: its views given back to their pages ([`heap_given_back`]).
/// Then, since the last line: askings asked piece by piece
/// ([`heap_pieces`]), askings of the heap the kernel still refused.
static HEAP_ASKS: [std::sync::atomic::AtomicU64; 7] = [const { std::sync::atomic::AtomicU64::new(0) }; 7];

/// The heap's pieces that are private memory under the write watch, one a
/// mapping call (`xmem`'s `map_private`), by address: bytes. Told by the
/// runtime ([`heap_watched`]).
static PIECES: RwLock<BTreeMap<usize, usize>> = RwLock::new(BTreeMap::new());

/// The runtime made `[at, at + len)` private memory under the write watch
/// (`watched`), or gives it back to its pages (before it does).
pub fn heap_watched(at: usize, len: usize, watched: bool) {
    forget_asked(at, len);
    cold_open_range(at, len);
    let mut pieces = PIECES.write().unwrap_or_else(|e| e.into_inner());
    if watched {
        pieces.insert(at, len);
    } else {
        pieces.remove(&at);
    }
}

/// `[start, end)` cut at the edges of the heap's watched pieces ([`PIECES`])
/// that cover it all, if it takes two or more of them; else `None` (the
/// kernel's refusal stands).
fn heap_pieces(start: usize, end: usize) -> Option<Vec<(usize, usize)>> {
    if HEAP_N.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return None;
    }
    pieces_over(&PIECES.read().unwrap_or_else(|e| e.into_inner()), start, end)
}

/// [`heap_pieces`] of `pieces`.
fn pieces_over(pieces: &BTreeMap<usize, usize>, start: usize, end: usize) -> Option<Vec<(usize, usize)>> {
    pieces_cut(pieces, start, end).filter(|cut| cut.len() > 1)
}

/// `[start, end)` cut at the edges of `pieces`, if they cover it all.
fn pieces_cut(pieces: &BTreeMap<usize, usize>, start: usize, end: usize) -> Option<Vec<(usize, usize)>> {
    let mut cut = Vec::new();
    let mut at = start;
    while at < end {
        let (&a, &n) = pieces.range(..=at).next_back().filter(|&(&a, &n)| at < a + n)?;
        let to = (a + n).min(end);
        cut.push((at, to));
        at = to;
    }
    Some(cut)
}

/// `TIDEWALK_HEAP_COLD=1` (off unless asked for; on and off while the title
/// runs with `TIDEWALK_AB`): MiB of the heap's watched pieces that no asking
/// found written for [`COLD_AFTER`] frames are made read-only and left out
/// of the kernel's askings; the first write to one faults, opens it, and it
/// is asked again ([`cold_cut`]).
///
/// Why: an asking costs the length of the range the kernel walks. The
/// submissions asked 3,300 MB of the heap a frame in 32 askings, 4.4 ms
/// the submitting thread mostly waited for, and 56% of the MiB asked had
/// nothing written in the last 8 frames (run k0-walk-count).
///
/// Why nothing is missed: a chunk is left out only once it is read-only
/// and an asking begun after it was made so has reset its pages (those
/// found are in the journal as from any asking). From then on every write
/// to it faults; the fault marks it open before it makes it writable, so
/// an asking that reads the mark after the write asks about it, and the
/// write watch has the write. The kernel's own writes do not fault: the
/// runtime's word before them ([`kernel_writing`], [`writing`]) opens the
/// chunks and none is made read-only while a kernel write lasts. Memory
/// given, freed or given back opens them too.
fn heap_cold() -> bool {
    #[cfg(test)]
    if COLD_IN_TEST.get() {
        return true;
    }
    // (Not with writers the fault does not see: the card in place, unbuffered DirectStorage.)
    if !crate::asked_for!("TIDEWALK_HEAP_COLD") || unseen_writers() {
        return false;
    }
    // Nor with those that save and restore protections inside its chunks.
    #[cfg(feature = "diagnostics")]
    let probe = crate::probe::on();
    #[cfg(not(feature = "diagnostics"))]
    let probe = false;
    if probe || crate::land::reads::on() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!("TIDEWALK_HEAP_COLD=1 refused: TIDEWALK_LAND_READS and TIDEWALK_BACK_PROBE save and restore protections inside its chunks"));
        return false;
    }
    true
}

#[cfg(test)]
thread_local! {
    /// [`heap_cold`], for this thread.
    static COLD_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The unit [`heap_cold`] tracks; 32-bit memory has [`CHUNKS`] of them.
const CHUNK: usize = 1 << 20;
const CHUNKS: usize = 4096;
/// Frames with nothing found written before a chunk is made read-only.
const COLD_AFTER: u64 = 8;
/// Chunks side by side made read-only together, at the least.
const COLD_RUN: usize = 4;
/// A chunk's state: open; read-only, still asked about; cold.
const CHUNK_OPEN: u8 = 0;
const CHUNK_ARMED: u8 = 1;
const CHUNK_COLD: u8 = 2;
/// Being opened, under its lock: asked about, not yet writable ([`cold_open`]).
const CHUNK_OPENING: u8 = 3;
static CHUNK_STATE: [std::sync::atomic::AtomicU8; CHUNKS] = [const { std::sync::atomic::AtomicU8::new(CHUNK_OPEN) }; CHUNKS];
/// The frame (plus one) a chunk was last found written, opened, or first asked about.
static CHUNK_HOT: [std::sync::atomic::AtomicU64; CHUNKS] = [const { std::sync::atomic::AtomicU64::new(0) }; CHUNKS];
/// Held over a chunk's change of state and protection (by chunk number).
static CHUNK_LOCKS: [Mutex<()>; 64] = [const { Mutex::new(()) }; 64];
/// Kernel writes of title memory under way ([`kernel_writing`]): none is armed meanwhile.
static KERNEL_WRITES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Whether any chunk was ever made read-only (the fault handler's first look).
static ANY_COLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Since the last line: chunks made read-only, made cold, opened by a
/// fault, opened otherwise; bytes left out of askings; then the kernel
/// calls of [`cold_cut`] askings and the bytes they walked; then chunks due
/// to be made read-only but not, by why ([`cold_refused`]); then MiB at the
/// ends of an asking's parts, never made read-only; then chunks that could
/// not be made writable again, the title's `VirtualProtect` calls and
/// `VirtualQuery` calls that opened chunks ([`title_memory_protecting`]).
#[cfg(feature = "diagnostics")]
static COLD_COUNTS: [std::sync::atomic::AtomicU64; 18] = [const { std::sync::atomic::AtomicU64::new(0) }; 18];

/// Why a chunk due was not made read-only: in a run under [`COLD_RUN`];
/// not open any more; a kernel write under way; hot when looked at again;
/// not committed plain read-write memory; under a chunk's length of one
/// region; the protection call failed.
const REFUSED_RUN: usize = 0;
const REFUSED_STATE: usize = 1;
const REFUSED_KERNEL: usize = 2;
const REFUSED_HOT: usize = 3;
const REFUSED_PROTECTION: usize = 4;
const REFUSED_REGION: usize = 5;
const REFUSED_CALL: usize = 6;

/// Counts a refusal ([`REFUSED_RUN`] and the others) in diagnostics builds.
fn cold_refused(_why: usize, _n: usize) {
    #[cfg(feature = "diagnostics")]
    COLD_COUNTS[7 + _why].fetch_add(_n as u64, std::sync::atomic::Ordering::Relaxed);
}

/// Makes `chunk` read-only and [`CHUNK_ARMED`], if it is plain read-write memory
/// all of one region and no kernel write is under way.
fn cold_arm(chunk: usize) -> bool {
    use std::sync::atomic::Ordering::{Acquire, Release, SeqCst};
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READONLY, PAGE_READWRITE, VirtualProtect, VirtualQuery};
    let _lock = CHUNK_LOCKS[chunk % 64].lock().unwrap_or_else(|e| e.into_inner());
    // (Looked at again under the lock: a word of a write to come raised it, [`cold_open_range`].)
    let hot = CHUNK_HOT[chunk].load(SeqCst);
    let why = if CHUNK_STATE[chunk].load(Acquire) != CHUNK_OPEN {
        REFUSED_STATE
    } else if KERNEL_WRITES.load(SeqCst) != 0 {
        REFUSED_KERNEL
    } else if hot == 0 || hot + COLD_AFTER >= crate::frame::current() + 1 {
        REFUSED_HOT
    } else {
        usize::MAX
    };
    if why != usize::MAX {
        cold_refused(why, 1);
        return false;
    }
    let at = chunk * CHUNK;
    // SAFETY: plain data, filled by the call.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of that size.
    let known = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) } != 0;
    if !known || info.State != MEM_COMMIT || info.Protect != PAGE_READWRITE {
        cold_refused(REFUSED_PROTECTION, 1);
        return false;
    }
    if info.RegionSize < CHUNK {
        cold_refused(REFUSED_REGION, 1);
        return false;
    }
    install();
    // (Marked first, and the handler told to look: a fault on it from now on is ours, even one during the call.)
    CHUNK_STATE[chunk].store(CHUNK_ARMED, SeqCst);
    ANY_COLD.store(true, SeqCst);
    let mut old = 0;
    // SAFETY: a chunk of the heap's read-write memory, read-only until we open it.
    if unsafe { VirtualProtect(at as *const _, CHUNK, PAGE_READONLY, &mut old) } == 0 {
        CHUNK_STATE[chunk].store(CHUNK_OPEN, Release);
        cold_refused(REFUSED_CALL, 1);
        return false;
    }
    #[cfg(feature = "diagnostics")]
    COLD_COUNTS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    true
}

/// Opens `chunk` if we made it read-only: marked open first, then writable.
/// Whether it was ours (open, under its lock: no read-only page there is).
/// `touch`: hot from now on, even if open (not made read-only for
/// [`COLD_AFTER`] frames).
fn cold_open(chunk: usize, touch: bool) -> bool {
    use std::sync::atomic::Ordering::{Acquire, Release, SeqCst};
    if chunk >= CHUNKS {
        return false;
    }
    // (Open, its protection call over: nothing to do, no lock taken; the fault handler's usual case.)
    if !touch && CHUNK_STATE[chunk].load(Acquire) == CHUNK_OPEN {
        return false;
    }
    let _lock = CHUNK_LOCKS[chunk % 64].lock().unwrap_or_else(|e| e.into_inner());
    if touch {
        CHUNK_HOT[chunk].fetch_max(crate::frame::current() + 1, SeqCst);
    }
    let was = CHUNK_STATE[chunk].load(Acquire);
    if was == CHUNK_OPEN {
        return false;
    }
    // (Asked about from now on; open to the handler's look only once writable.)
    CHUNK_STATE[chunk].store(CHUNK_OPENING, SeqCst);
    CHUNK_HOT[chunk].fetch_max(crate::frame::current() + 1, SeqCst);
    if !cold_writable(chunk * CHUNK) {
        // Never marked open while read-only; asked about (not left out) until a fault opens it.
        CHUNK_STATE[chunk].store(CHUNK_ARMED, SeqCst);
        #[cfg(feature = "diagnostics")]
        COLD_COUNTS[15].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        // SAFETY: a plain call.
        let error = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        SAID.call_once(|| tracing::warn!(chunk = format_args!("{:#x}", chunk * CHUNK), error, was, "TIDEWALK_HEAP_COLD: a read-only chunk could not be made writable again"));
        return false;
    }
    CHUNK_STATE[chunk].store(CHUNK_OPEN, Release);
    true
}

/// Makes the chunk at `at` read-write where [`cold_arm`] made it read-only:
/// whole, or else region by region. Whether all of it is.
fn cold_writable(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READONLY, PAGE_READWRITE, VirtualProtect, VirtualQuery};
    let mut old = 0;
    // SAFETY: a chunk we made read-only; anything else there keeps its protection.
    unsafe {
        if VirtualProtect(at as *const _, CHUNK, PAGE_READWRITE, &mut old) != 0 {
            if old != PAGE_READONLY {
                VirtualProtect(at as *const _, CHUNK, old, &mut old);
            }
            return true;
        }
    }
    let (mut p, end, mut all) = (at, at + CHUNK, true);
    while p < end {
        // SAFETY: plain data, filled by the call.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of that size.
        if unsafe { VirtualQuery(p as *const _, &mut info, size_of_val(&info)) } == 0 {
            return false;
        }
        let to = (info.BaseAddress as usize + info.RegionSize).min(end);
        // SAFETY: committed read-only pages of the chunk, ours.
        if info.State == MEM_COMMIT && info.Protect == PAGE_READONLY && unsafe { VirtualProtect(p as *const _, to - p, PAGE_READWRITE, &mut old) } == 0 {
            all = false;
        }
        p = to;
    }
    all
}

/// Opens the chunks of `[at, at + len)` [`heap_cold`] made read-only, and
/// none of them is made so for [`COLD_AFTER`] frames: a write the kernel
/// makes there soon would fail. (Whether the switch is on or not: it may be
/// turned on meanwhile.)
fn cold_open_range(at: usize, len: usize) -> usize {
    if len == 0 || HEAP_N.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return 0;
    }
    let opened = (at / CHUNK..at.saturating_add(len).div_ceil(CHUNK).min(CHUNKS)).filter(|&chunk| cold_open(chunk, true)).count();
    #[cfg(feature = "diagnostics")]
    COLD_COUNTS[3].fetch_add(opened as u64, std::sync::atomic::Ordering::Relaxed);
    opened
}

/// The title's own `VirtualProtect` of `[at, at + len)` (`query`: its
/// `VirtualQuery` at `at`): the chunks [`heap_cold`] made read-only there
/// are opened first, so the title sees, and changes, the protection it gave
/// (else it is told read-only, and makes the chunk writable while still
/// left out of askings).
pub fn title_memory_protecting(at: usize, len: usize, query: bool) {
    let opened = if query {
        ANY_COLD.load(std::sync::atomic::Ordering::Acquire) && cold_open(at / CHUNK, false)
    } else {
        cold_open_range(at, len) != 0
    };
    #[cfg(feature = "diagnostics")]
    COLD_COUNTS[16 + usize::from(query)].fetch_add(u64::from(opened), std::sync::atomic::Ordering::Relaxed);
    let _ = opened;
}

/// A kernel read into `[at, at + len)` goes on after the call (overlapped):
/// its chunks are not made read-only for an hour of frames, the write lands
/// whenever it does.
pub fn kernel_writes_later(at: usize, len: usize) {
    let later = crate::frame::current() + 1 + 3600;
    for hot in CHUNK_HOT.iter().take(at.saturating_add(len).div_ceil(CHUNK)).skip(at / CHUNK) {
        hot.fetch_max(later, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The fault handler's look: a write to a chunk [`heap_cold`] made
/// read-only opens it, and the write is made again. (An open chunk is
/// looked at without its lock: a write faulting there is not ours, or
/// another thread opened it since, which the rest of the handler makes
/// again once writable.)
fn cold_fault(at: usize) -> bool {
    if !ANY_COLD.load(std::sync::atomic::Ordering::Acquire) || !cold_open(at / CHUNK, false) {
        return false;
    }
    #[cfg(feature = "diagnostics")]
    COLD_COUNTS[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    true
}

/// With [`heap_cold`], for a kernel asking of `[start, end)` that the
/// heap's watched pieces cover: the parts to ask about, cut at the pieces'
/// edges, cold chunks left out; and the chunks made read-only for this
/// asking, made cold once it is made ([`cold_asked`]). `None`: asked as
/// before.
fn cold_cut(start: usize, end: usize) -> Option<(Vec<(usize, usize)>, Vec<usize>)> {
    use std::sync::atomic::Ordering::{Acquire, Relaxed};
    if !heap_cold() || HEAP_N.load(Acquire) == 0 {
        return None;
    }
    let pieces = PIECES.read().unwrap_or_else(|e| e.into_inner());
    let cut = pieces_cut(&pieces, start, end)?;
    let now = crate::frame::current() + 1;
    // The chunks wholly inside one piece of the range: those left out, and those to make read-only.
    let (mut cold, mut due) = (Vec::new(), Vec::new());
    for &(a, e) in &cut {
        #[cfg(feature = "diagnostics")]
        COLD_COUNTS[14].fetch_add((e.div_ceil(CHUNK) - a / CHUNK).saturating_sub((e / CHUNK).saturating_sub(a.div_ceil(CHUNK))) as u64, Relaxed);
        for chunk in a.div_ceil(CHUNK)..(e / CHUNK).min(CHUNKS) {
            match CHUNK_STATE[chunk].load(Acquire) {
                CHUNK_COLD => cold.push(chunk),
                CHUNK_OPEN => {
                    let hot = CHUNK_HOT[chunk].load(Relaxed);
                    if hot == 0 {
                        CHUNK_HOT[chunk].fetch_max(now, Relaxed);
                    } else if hot + COLD_AFTER < now {
                        due.push(chunk);
                    }
                }
                _ => {}
            }
        }
    }
    drop(pieces);
    // Only runs of [`COLD_RUN`]: a lone chunk left out saves less than the asking it splits off.
    let mut armed = Vec::new();
    for run in due.chunk_by(|a, b| a + 1 == *b) {
        if run.len() < COLD_RUN {
            cold_refused(REFUSED_RUN, run.len());
            continue;
        }
        // (From the top down: each chunk's query walks only to the one above, read-only by then, not to the end of the read-write run.)
        armed.extend(run.iter().rev().copied().filter(|&chunk| cold_arm(chunk)));
    }
    let mut parts = Vec::new();
    for (a, e) in cut {
        let mut at = a;
        for chunk in cold.iter().copied().filter(|&c| a <= c * CHUNK && (c + 1) * CHUNK <= e) {
            if at < chunk * CHUNK {
                parts.push((at, chunk * CHUNK));
            }
            at = (chunk + 1) * CHUNK;
        }
        if at < e {
            parts.push((at, e));
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        COLD_COUNTS[4].fetch_add((cold.len() * CHUNK) as u64, Relaxed);
        COLD_COUNTS[5].fetch_add(parts.len() as u64, Relaxed);
        COLD_COUNTS[6].fetch_add(parts.iter().map(|p| (p.1 - p.0) as u64).sum(), Relaxed);
    }
    Some((parts, armed))
}

/// A [`cold_cut`] asking was made, and found `found` (addresses): the
/// chunks it armed are cold if no fault opened them meanwhile.
fn cold_asked(armed: &[usize], found: &[usize]) {
    use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed};
    let now = crate::frame::current() + 1;
    for &at in found {
        if let Some(hot) = CHUNK_HOT.get(at / CHUNK) {
            hot.fetch_max(now, Relaxed);
        }
    }
    for &chunk in armed {
        // Found written by its own arming asking: written lately, opened again.
        if CHUNK_HOT[chunk].load(Relaxed) >= now {
            cold_open(chunk, false);
            continue;
        }
        let _made = CHUNK_STATE[chunk].compare_exchange(CHUNK_ARMED, CHUNK_COLD, AcqRel, Acquire).is_ok();
        #[cfg(feature = "diagnostics")]
        COLD_COUNTS[1].fetch_add(u64::from(_made), Relaxed);
    }
}

/// The frame line's words on [`heap_cold`], per frame; `None` with nothing made read-only yet.
#[cfg(feature = "diagnostics")]
pub(crate) fn cold_line(frames: f64) -> Option<String> {
    use std::sync::atomic::Ordering::Relaxed;
    if !ANY_COLD.load(Relaxed) {
        return None;
    }
    let c: Vec<f64> = COLD_COUNTS.iter().map(|c| c.swap(0, Relaxed) as f64 / frames).collect();
    // Now, of the chunks ever asked: cold, read-only and still asked, open with nothing found written for [`COLD_AFTER`] frames.
    let now = crate::frame::current() + 1;
    let (mut seen, mut cold, mut armed, mut stale) = (0, 0, 0, 0);
    for (state, hot) in CHUNK_STATE.iter().zip(&CHUNK_HOT) {
        let hot = hot.load(Relaxed);
        if hot == 0 {
            continue;
        }
        seen += 1;
        match state.load(Relaxed) {
            CHUNK_COLD => cold += 1,
            CHUNK_ARMED => armed += 1,
            _ => stale += usize::from(hot + COLD_AFTER < now),
        }
    }
    Some(format!(
        "cold chunks of the heap (TIDEWALK_HEAP_COLD=1): now, of {seen} MiB ever asked, {cold} cold, {armed} read-only \
         and still asked, {stale} open with nothing found written for {COLD_AFTER} frames; per frame {:.1} MiB made \
         read-only, {:.1} made cold, {:.2} opened by a fault, {:.2} opened otherwise; askings cut so: {:.1} kernel calls \
         walking {:.0} MB, {:.0} MB left out; chunks due not made read-only: {:.1} in runs under {COLD_RUN}, {:.1} not \
         open, {:.1} a kernel write under way, {:.1} hot when looked at again, {:.1} not plain read-write, {:.1} in a \
         region under a MiB, {:.1} the call failed; {:.1} MiB asked at the ends of parts (never made read-only); \
         since the last line: {:.0} chunks not made writable again (left read-only, asked), title calls that opened \
         chunks: {:.0} VirtualProtect, {:.0} VirtualQuery",
        c[0], c[1], c[2], c[3], c[5], c[6] / 1e6, c[4] / 1e6, c[7], c[8], c[9], c[10], c[11], c[12], c[13], c[14],
        c[15] * frames, c[16] * frames, c[17] * frames
    ))
}

/// An asking of `[start, end)` went piece by piece (`split`), or was refused.
#[cfg(feature = "diagnostics")]
fn heap_split(start: usize, end: usize, split: bool, refused: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    if split {
        HEAP_ASKS[5].fetch_add(1, Relaxed);
    }
    // (Only refusals wholly inside the heap: those reaching past it are other
    // memory's.)
    if refused
        && HEAP_N.load(Relaxed) != 0
        && HEAP.read().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, n)| a <= start && end <= a + n)
    {
        HEAP_ASKS[6].fetch_add(1, Relaxed);
    }
}

/// The runtime reserved `[at, at + len)` for the heap, with
/// [`heap_write_watch`] on.
pub fn heap_reserved(at: usize, len: usize) {
    HEAP.write().unwrap_or_else(|e| e.into_inner()).push((at, len));
    HEAP_N.fetch_add(1, std::sync::atomic::Ordering::Release);
}

/// The runtime gave a view of the heap back to its pages (another view of
/// them, a write to them by page, an unmapping): guarded from now on.
pub fn heap_given_back() {
    forget_asked(0, 0);
    HEAP_ASKS[4].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Whether `[at, end)` touches the heap ([`heap_reserved`]).
fn in_heap(at: usize, end: usize) -> bool {
    HEAP_N.load(std::sync::atomic::Ordering::Acquire) != 0
        && HEAP.read().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, n)| a < end && at < a + n)
}

/// A kernel asking of `[at, end)` took `ns` and found `found` written.
#[cfg(feature = "diagnostics")]
fn heap_asked(at: usize, end: usize, found: &[usize], ns: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if !in_heap(at, end) {
        return;
    }
    let heap = HEAP.read().unwrap_or_else(|e| e.into_inner());
    HEAP_ASKS[0].fetch_add(1, Relaxed);
    HEAP_ASKS[1].fetch_add(found.iter().filter(|&&p| heap.iter().any(|&(a, n)| (a..a + n).contains(&p))).count() as u64, Relaxed);
    HEAP_ASKS[2].fetch_add(ns, Relaxed);
}

/// The frame line's words on the heap under the write watch, per frame;
/// `None` with [`heap_write_watch`] off.
#[cfg(feature = "diagnostics")]
pub(crate) fn heap_line(frames: f64) -> Option<String> {
    use std::sync::atomic::Ordering::Relaxed;
    if HEAP_N.load(Relaxed) == 0 {
        return None;
    }
    let [asked, pages, ns, faults, _, split, refused] =
        [0, 1, 2, 3, 4, 5, 6].map(|i| if i == 4 { 0.0 } else { HEAP_ASKS[i].swap(0, Relaxed) as f64 / frames });
    let [late, taken, never] = [0, 1, 2].map(|i| STALE[i].swap(0, Relaxed));
    Some(format!(
        "the graphics heap under the write watch per frame (TIDEWALK_HEAP_WRITE_WATCH=1): {asked:.1} kernel askings of it \
         ({split:.1} asked piece by piece, {refused:.1} refused), {pages:.0} pages of 4 KiB found written in it, {:.2} ms; \
         {faults:.1} write faults in its range; {} of its views given back to their pages since the start; since the last \
         line, blocks the refresh check found stale (TIDEWALK_REFRESH_CHECK=1): {late} told late (the kernel has them written \
         since its last asking), {taken} told late through another asking (in the journal after the refresh's answer), \
         {never} never told",
        ns / 1e6,
        HEAP_ASKS[4].load(Relaxed)
    ))
}

/// `TIDEWALK_ASK_WHAT=1` (diagnostics builds): the kernel askings per frame
/// by what they asked about, and the refused ones by why ([`ask_what_line`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn ask_what() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("TIDEWALK_ASK_WHAT"))
}

/// With [`ask_what`]: the title ranges of the host copies, `(start, copy
/// number)` to (end, whether the copy is in the card's memory); and the
/// longest copy, so a lookup knows how far back to start.
#[cfg(feature = "diagnostics")]
static COPIES: RwLock<BTreeMap<(usize, u64), (usize, bool)>> = RwLock::new(BTreeMap::new());
#[cfg(feature = "diagnostics")]
static COPY_LONGEST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A host copy of title memory `[start, start + len)` was made (`card`: or
/// given a side in the card's memory).
#[cfg(feature = "diagnostics")]
pub(crate) fn copy_made(start: u64, len: u64, id: u64, card: bool) {
    if !ask_what() {
        return;
    }
    let (start, end) = (start as usize, (start + len) as usize);
    COPY_LONGEST.fetch_max(end - start, std::sync::atomic::Ordering::Relaxed);
    COPIES.write().unwrap_or_else(|e| e.into_inner()).insert((start, id), (end, card));
}

/// The host copy [`copy_made`] told of is gone (or was none).
#[cfg(feature = "diagnostics")]
pub(crate) fn copy_gone(start: u64, id: u64) {
    if !ask_what() {
        return;
    }
    COPIES.write().unwrap_or_else(|e| e.into_inner()).remove(&(start as usize, id));
}

/// Since the last [`ask_what_line`], per class of asked range (the graphics
/// heap; host copies in the card's memory; other host copies; the rest):
/// bytes asked, askings, nanoseconds, 4 KiB pages found written, askings
/// that found nothing written. Answered askings only.
#[cfg(feature = "diagnostics")]
static ASK_WHAT: [[std::sync::atomic::AtomicU64; 5]; 4] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 5] }; 4];

/// Since the last [`ask_what_line`], refused askings: the whole range not
/// asked, a refusal kept ([`keep_refusals`]), nor answered by pieces; our allocation the title gave part of up
/// ([`alloc_lost`]); a view at either end; across two allocations; one
/// allocation the kernel does not watch (or not all committed). Then the
/// nanoseconds of those that went to the kernel.
#[cfg(feature = "diagnostics")]
static ASK_REFUSED: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// The class of `[start, end)` for [`ASK_WHAT`]: the first it touches of
/// the heap, a copy in the card's memory, another host copy; else the rest.
#[cfg(feature = "diagnostics")]
fn ask_class(start: usize, end: usize) -> usize {
    if in_heap(start, end) {
        return 0;
    }
    let back = start.saturating_sub(COPY_LONGEST.load(std::sync::atomic::Ordering::Relaxed));
    let mut host = false;
    for (_, &(e, card)) in COPIES.read().unwrap_or_else(|e| e.into_inner()).range((back, 0)..(end, 0)) {
        if e > start {
            if card {
                return 1;
            }
            host = true;
        }
    }
    if host { 2 } else { 3 }
}

/// A kernel asking of `[start, end)` took `ns`: `count` pages found
/// written, or refused (`why`: 0 a refusal kept, 1 [`alloc_lost`], 2 ask
/// Windows, [`refusal_why`]).
#[cfg(feature = "diagnostics")]
fn ask_what_note(start: usize, end: usize, count: Option<usize>, found: &[usize], why: usize, ns: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let Some(count) = count else {
        let why = if why < 2 { why } else { refusal_why(start, end) };
        ASK_REFUSED[why].fetch_add(1, Relaxed);
        ASK_REFUSED[5].fetch_add(ns, Relaxed);
        return;
    };
    let class = ask_class(start, end);
    if class == 0 {
        heap_cold_note(start, end, &found[..count]);
    }
    let c = &ASK_WHAT[class];
    c[0].fetch_add((end - start) as u64, Relaxed);
    c[1].fetch_add(1, Relaxed);
    c[2].fetch_add(ns, Relaxed);
    c[3].fetch_add(count as u64, Relaxed);
    c[4].fetch_add(u64::from(count == 0), Relaxed);
}

/// With [`ask_what`], since the last line, over the graphics heap: 64 KiB
/// pages of a submission's asked ranges joined as [`ask_ahead_from`] joins
/// them, of its refresh steps joined so, of its refresh steps alone; then
/// MiB asked of the heap with no page found written in the last
/// [`COLD_FRAMES`] frames, and all MiB asked of it.
#[cfg(feature = "diagnostics")]
static HEAP_SPANS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];
#[cfg(feature = "diagnostics")]
const COLD_FRAMES: u64 = 8;
/// The frame (plus one) each MiB of 32-bit memory was last found written in.
#[cfg(feature = "diagnostics")]
static MIB_WRITTEN: [std::sync::atomic::AtomicU64; 4096] = [const { std::sync::atomic::AtomicU64::new(0) }; 4096];

/// Pages of `ranges` (bytes) inside the heap, joined over gaps of `gap` pages.
#[cfg(feature = "diagnostics")]
fn heap_joined(ranges: &[(usize, usize)], gap: usize) -> u64 {
    let pages: Vec<(usize, usize)> =
        merged(ranges.iter().filter(|r| in_heap(r.0, r.1)).map(|&(a, b)| (a / PAGE, b.div_ceil(PAGE))).collect());
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (a, b) in pages {
        match out.last_mut() {
            Some(last) if a <= last.1 + gap => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out.iter().map(|r| (r.1 - r.0) as u64).sum()
}

/// A submission's asked ranges and its refresh steps (bytes), for [`HEAP_SPANS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn heap_spans_note(ranges: &[(usize, usize)], steps: &[(usize, usize)]) {
    use std::sync::atomic::Ordering::Relaxed;
    if HEAP_N.load(Relaxed) == 0 {
        return;
    }
    HEAP_SPANS[0].fetch_add(heap_joined(ranges, AHEAD_GAP), Relaxed);
    HEAP_SPANS[1].fetch_add(heap_joined(steps, AHEAD_GAP), Relaxed);
    HEAP_SPANS[2].fetch_add(heap_joined(steps, 0), Relaxed);
}

/// A heap asking of `[start, end)` found `found`: [`MIB_WRITTEN`] and the cold MiB.
#[cfg(feature = "diagnostics")]
fn heap_cold_note(start: usize, end: usize, found: &[usize]) {
    use std::sync::atomic::Ordering::Relaxed;
    let now = crate::frame::current() + 1;
    for &at in found {
        if let Some(m) = MIB_WRITTEN.get(at >> 20) {
            m.store(now, Relaxed);
        }
    }
    let (mut cold, mut all) = (0, 0);
    for m in MIB_WRITTEN.iter().take(end.div_ceil(1 << 20)).skip(start >> 20) {
        all += 1;
        cold += u64::from(m.load(Relaxed) + COLD_FRAMES < now);
    }
    HEAP_SPANS[3].fetch_add(cold, Relaxed);
    HEAP_SPANS[4].fetch_add(all, Relaxed);
}

/// Why the kernel refused `[start, end)`, as [`ASK_REFUSED`] counts it (2 to
/// 4), from what Windows says of its first and last byte.
#[cfg(feature = "diagnostics")]
fn refusal_why(start: usize, end: usize) -> usize {
    use windows_sys::Win32::System::Memory::{MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let query = |at: usize| {
        // SAFETY: plain data, filled by the call.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of that size.
        (unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) } != 0).then_some(info)
    };
    match (query(start), query(end - 1)) {
        (Some(a), Some(b)) if a.Type == MEM_MAPPED || b.Type == MEM_MAPPED => 2,
        (Some(a), Some(b)) if a.AllocationBase != b.AllocationBase => 3,
        _ => 4,
    }
}

/// The frame line on the kernel askings by what they asked ([`ask_what`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn ask_what_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    if !ask_what() {
        return;
    }
    let names = ["the graphics heap", "host copies in the card's memory", "other host copies", "the rest"];
    let classes: Vec<String> = ASK_WHAT
        .iter()
        .zip(names)
        .map(|(c, name)| {
            let [bytes, n, ns, pages, empty] = [0, 1, 2, 3, 4].map(|i| c[i].swap(0, Relaxed) as f64 / frames);
            format!("{name} {:.0} MB in {n:.1} ({empty:.1} found nothing), {:.2} ms, {pages:.0} pages found", bytes / 1e6, ns / 1e6)
        })
        .collect();
    let [kept, lost, view, across, unwatched, ns] = [0, 1, 2, 3, 4, 5].map(|i| ASK_REFUSED[i].swap(0, Relaxed) as f64 / frames);
    tracing::info!(
        "the kernel askings per frame, by what they asked (TIDEWALK_ASK_WHAT=1; answered askings, each in the first class it \
         touches): {}; refused: {kept:.1} not asked (a refusal kept), {lost:.1} our allocation partly given up, {view:.1} a \
         view, {across:.1} across two allocations, {unwatched:.1} one allocation not watched, {:.2} ms",
        classes.join(", "),
        ns / 1e6
    );
    let [hull, joined, exact, cold, all] = [0, 1, 2, 3, 4].map(|i| HEAP_SPANS[i].swap(0, Relaxed) as f64 / frames);
    let mb = |pages: f64| pages * PAGE as f64 / 1e6;
    tracing::info!(
        "the graphics heap in the submissions' askings per frame (TIDEWALK_ASK_WHAT=1): {:.0} MB of asked ranges (copies' \
         spans) joined as asked, {:.0} MB of their refresh steps joined so, {:.0} MB of the steps alone; of the MiB asked, \
         {cold:.0} of {all:.0} had nothing found written in the last {COLD_FRAMES} frames",
        mb(hull),
        mb(joined),
        mb(exact)
    );
}

/// Since the last [`heap_line`]: blocks found stale three times in a row by
/// the refresh check (`crate::shadow`) that the kernel's watch has written
/// since its last asking, those another asking took from the kernel into the
/// journal after the refresh's answer, and the rest, or of memory it does not
/// watch ([`stale_found`]).
#[cfg(feature = "diagnostics")]
static STALE: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Diagnostic for the refresh check: title memory at `at` was found stale
/// three refreshes in a row. Whether the kernel's watch has its 4 KiB page
/// written since the last asking, asked without resetting it: then the next
/// asking tells it and a refresh takes it ("told late", which a submission's
/// one asking accepts, [`once`]), else nothing will ("never told"). Counted
/// for [`heap_line`]; true if told late. With the page's range held, so that
/// no asking is between its reset and its note in the journal.
///
/// The kernel clean is not yet never told: another thread's asking may have
/// reset the page after the write and before this question (the other copies
/// of the same memory ask it too), and the write is then in the journal under
/// a number above `refreshed`, the asking the refresh's answer came under,
/// where the copy's next refresh takes it. Told late as well.
#[cfg(feature = "diagnostics")]
pub(crate) fn stale_found(at: usize, refreshed: u64) -> bool {
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    let page = at / KERNEL_PAGE * KERNEL_PAGE;
    let told = {
        let _range = Asking::hold(page / PAGE, page / PAGE + 1);
        let (mut found, mut count, mut granularity) = ([0usize; 1], 1usize, 0u32);
        // SAFETY: room for one address.
        let failed = unsafe { GetWriteWatch(0, page as *const _, KERNEL_PAGE, found.as_mut_ptr().cast(), &mut count, &mut granularity) } != 0;
        if !failed && count != 0 { 0 } else if noted_after(&journal(), at, refreshed) { 1 } else { 2 }
    };
    STALE[told].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    told != 2
}

/// Whether the journal has the 4 KiB part of title memory `at` lies in
/// written by an asking after `after`.
#[cfg(feature = "diagnostics")]
fn noted_after(j: &Journal, at: usize, after: u64) -> bool {
    let page = at / PAGE;
    j.written.get(&page).is_some_and(|&w| w > after) && j.parts_since(page, after) >> (at % PAGE / KERNEL_PAGE) & 1 != 0
}

/// For the refresh check's warning: the asking that last found the page of
/// title memory `at` written (0: none).
pub(crate) fn last_noted(at: usize) -> u64 {
    journal().written.get(&(at / PAGE)).copied().unwrap_or(0)
}

/// Whether something writes title memory with nothing that the kernel's
/// watch or a fault sees: the card in place (`TIDEWALK_INPLACE`) or
/// DirectStorage's unbuffered reads (`TIDEWALK_DSTORAGE_IO=direct`). What
/// trusts the watch alone, or makes title pages no-access, is refused then.
pub(crate) fn unseen_writers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::inplace::level() != 0 || std::env::var("TIDEWALK_DSTORAGE_IO").is_ok_and(|v| v.trim() == "direct"))
}

/// Whether the title's large plain allocations are reservations of their
/// own under the write watch ([`alloc_watched`]; `TIDEWALK_ALLOC_WRITE_WATCH=1`;
/// off unless asked for): `XMemAllocDefault`'s blocks outside 32-bit memory
/// (`xmem`; the host heap's `alloc` otherwise, and the title's allocator
/// puts committed resources there) and the heaps the title makes through
/// the device (`crate::resource`; `alloc_zeroed` otherwise). Neither asks
/// for `MEM_WRITE_WATCH`: [`writes`] had no answer for them, every refresh
/// copied them whole, and every byte went up to the card again. Refused
/// with [`unseen_writers`].
pub fn alloc_write_watch() -> bool {
    // (Read once, `TIDEWALK_AB` or not: blocks made with it stay under the watch.)
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| std::env::var_os("TIDEWALK_ALLOC_WRITE_WATCH").is_some_and(|v| v == "1"));
    if asked && unseen_writers() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!("TIDEWALK_ALLOC_WRITE_WATCH=1 refused: TIDEWALK_INPLACE or TIDEWALK_DSTORAGE_IO=direct writes title memory with nothing the write watch sees");
        });
        return false;
    }
    asked
}

/// The size from which [`alloc_watched`] takes a block: a megabyte, from
/// which a host copy counts as large elsewhere (the kept copies and the
/// shader-written classes of `crate::shadow`, the wide writes of
/// `crate::host`). Below it a reservation's 64 KiB of address space is
/// mostly waste, and a whole copy is cheap.
const ALLOC_LARGE: usize = 1 << 20;

/// What [`alloc_watched`] reserves for `size` bytes aligned to `align`, or
/// `None` for a block it leaves to the caller's allocator: small, or aligned
/// beyond the 64 KiB a reservation gives. Whole pages: a refresh asks about
/// its range rounded out to them, and an asking that runs past the end of
/// the reservation is refused (the copy is then taken whole, as before).
fn watched_len(size: usize, align: usize) -> Option<usize> {
    (size >= ALLOC_LARGE && align <= PAGE).then(|| size.next_multiple_of(PAGE))
}

/// The blocks [`alloc_watched`] gave out and [`alloc_freed`] has not had,
/// by address: bytes reserved.
static ALLOCS: RwLock<BTreeMap<usize, usize>> = RwLock::new(BTreeMap::new());
/// Those of them the title gave up a part of ([`alloc_given_up`]): no
/// longer asked about.
static LOST: RwLock<BTreeMap<usize, usize>> = RwLock::new(BTreeMap::new());
/// How many [`ALLOCS`] and [`LOST`] hold: none, and nothing looks them up
/// (so always with [`alloc_write_watch`] off).
static ALLOCS_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static LOST_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Since the start: blocks made, blocks the host refused (left to the
/// caller's allocator), blocks the title gave up a part of. Then, since the
/// last line: askings over two or more blocks, asked piece by piece.
static ALLOC_COUNTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// `size` bytes aligned to `align` (a power of two) in a reservation of
/// their own under the write watch, with [`alloc_write_watch`] on and
/// [`watched_len`] taking them; else null, and the caller allocates as
/// before. Given back by [`alloc_freed`].
pub fn alloc_watched(size: usize, align: usize) -> *mut u8 {
    match watched_len(size, align) {
        Some(len) if alloc_write_watch() => reserve_watched(len),
        _ => std::ptr::null_mut(),
    }
}

/// [`alloc_watched`] of `len` bytes (whole pages).
fn reserve_watched(len: usize) -> *mut u8 {
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
    const MEM_WRITE_WATCH: u32 = 0x20_0000;
    // SAFETY: a new reservation where the host likes.
    let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) }.cast::<u8>();
    if at.is_null() {
        ALLOC_COUNTS[1].fetch_add(1, Ordering::Relaxed);
        return at;
    }
    title_memory_allocated(at as usize, len);
    ALLOCS.write().unwrap_or_else(|e| e.into_inner()).insert(at as usize, len);
    ALLOCS_N.fetch_add(1, Ordering::Release);
    ALLOC_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    // A host copy may hold what was at this address before, and the kernel
    // never saw the zeros here written: every page counts as written now.
    written_anew(at as usize, len);
    at
}

/// Every page of `[at, at + len)` counts as written, by a number of its own
/// (and the asking that stands answers with it, as after [`wrote`]).
fn written_anew(at: usize, len: usize) {
    let mut j = journal_mut();
    let now = next_asking();
    if j.kept {
        j.ahead_asked = now;
    }
    for page in at / PAGE..at.saturating_add(len).div_ceil(PAGE) {
        j.note(page, WHOLE, now);
    }
}

/// Gives back `at` if [`alloc_watched`] gave it out; false if it did not
/// (the caller frees it as before).
pub fn alloc_freed(at: usize) -> bool {
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
    if ALLOCS_N.load(Ordering::Acquire) == 0 && LOST_N.load(Ordering::Acquire) == 0 {
        return false;
    }
    let mine = ALLOCS.write().unwrap_or_else(|e| e.into_inner()).remove(&at);
    let len = match mine {
        Some(len) => {
            ALLOCS_N.fetch_sub(1, Ordering::Release);
            len
        }
        None => match LOST.write().unwrap_or_else(|e| e.into_inner()).remove(&at) {
            Some(len) => {
                LOST_N.fetch_sub(1, Ordering::Release);
                len
            }
            None => return false,
        },
    };
    // What was noted of its blocks is not true of the next memory here.
    // (Out of the books first: this is no giving up of the title's.)
    title_memory_freed(at, len);
    // SAFETY: a whole reservation of ours (`reserve_watched`), no longer
    // the title's.
    unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    true
}

/// The blocks of `map` that overlap `[at, end)` (they do not overlap each
/// other).
fn blocks_over(map: &BTreeMap<usize, usize>, at: usize, end: usize) -> Vec<(usize, usize)> {
    map.range(..end).rev().take_while(|&(&a, &n)| a + n > at).map(|(&a, &n)| (a, n)).collect()
}

/// The title frees, decommits or releases `[at, at + len)` itself (no
/// length: the allocation at `at`). Of our blocks there the kernel's watch
/// no longer tells all (pages committed again are zeros it never saw
/// written): they are asked about no more and copied whole, as from the
/// heap, until [`alloc_freed`] has them.
/// shortcut: a block the title released itself is still given back by
/// [`alloc_freed`] at its address, which may be other memory's by then;
/// only a title freeing its block twice does that.
fn alloc_given_up(at: usize, len: usize) {
    use std::sync::atomic::Ordering;
    if ALLOCS_N.load(Ordering::Acquire) == 0 {
        return;
    }
    let end = if len == 0 { at.saturating_add(1) } else { at.saturating_add(len) };
    let mut allocs = ALLOCS.write().unwrap_or_else(|e| e.into_inner());
    let hit = blocks_over(&allocs, at, end);
    if hit.is_empty() {
        return;
    }
    let mut lost = LOST.write().unwrap_or_else(|e| e.into_inner());
    for (a, n) in hit {
        allocs.remove(&a);
        lost.insert(a, n);
        ALLOCS_N.fetch_sub(1, Ordering::Release);
        LOST_N.fetch_add(1, Ordering::Release);
        ALLOC_COUNTS[2].fetch_add(1, Ordering::Relaxed);
        tracing::info!(address = format_args!("{a:#x}"), len = n, "a block under the write watch given up in part by the title: copied whole from now on (TIDEWALK_ALLOC_WRITE_WATCH)");
    }
}

/// Whether a block of `map` overlaps `[at, end)` (the last that begins
/// before `end` does, if any does: they do not overlap each other).
fn touches(map: &BTreeMap<usize, usize>, at: usize, end: usize) -> bool {
    map.range(..end).next_back().is_some_and(|(&a, &n)| a + n > at)
}

/// Whether `[at, end)` touches one of our blocks ([`ALLOCS`]).
fn in_alloc(at: usize, end: usize) -> bool {
    ALLOCS_N.load(std::sync::atomic::Ordering::Acquire) != 0 && touches(&ALLOCS.read().unwrap_or_else(|e| e.into_inner()), at, end)
}

/// Whether `[at, end)` touches a block the title gave up a part of ([`LOST`]).
fn alloc_lost(at: usize, end: usize) -> bool {
    LOST_N.load(std::sync::atomic::Ordering::Acquire) != 0 && touches(&LOST.read().unwrap_or_else(|e| e.into_inner()), at, end)
}

/// `[start, end)` cut at the edges of our blocks that cover it all side by
/// side, if it takes two or more; else `None` (as [`heap_pieces`]).
fn alloc_pieces(start: usize, end: usize) -> Option<Vec<(usize, usize)>> {
    if ALLOCS_N.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return None;
    }
    pieces_over(&ALLOCS.read().unwrap_or_else(|e| e.into_inner()), start, end)
}

/// Write-watched memory with no guards: the heap ([`in_heap`]) and our
/// blocks ([`in_alloc`]). What we put there only the kernel sees, a
/// submission late while its one asking stands.
fn watched_unguarded(at: usize, end: usize) -> bool {
    in_heap(at, end) || in_alloc(at, end)
}

/// The copy statistics' words on [`alloc_watched`]'s blocks: how many are
/// alive and their megabytes, what was made, refused and given up since the
/// start, askings over several of them a frame, and `whole` (MB a frame of
/// memory still copied whole); `None` with the switch off and no block ever
/// asked for.
#[cfg(feature = "diagnostics")]
pub(crate) fn alloc_line(frames: f64, whole: f64) -> Option<String> {
    use std::sync::atomic::Ordering::Relaxed;
    let [made, refused, lost] = [0, 1, 2].map(|i| ALLOC_COUNTS[i].load(Relaxed));
    if made + refused == 0 && !alloc_write_watch() {
        return None;
    }
    let split = ALLOC_COUNTS[3].swap(0, Relaxed) as f64 / frames.max(1.0);
    let (n, bytes) = {
        let a = ALLOCS.read().unwrap_or_else(|e| e.into_inner());
        (a.len(), a.values().sum::<usize>())
    };
    // The refresh check's counts, which the heap's line says if there is one.
    let stale = if HEAP_N.load(Relaxed) == 0 {
        let [late, taken, never] = [0, 1, 2].map(|i| STALE[i].swap(0, Relaxed));
        format!(
            "; since the last line, blocks the refresh check found stale (TIDEWALK_REFRESH_CHECK=1): {late} told late, {taken} told \
             late through another asking, {never} never told"
        )
    } else {
        String::new()
    };
    Some(format!(
        "large allocations under the write watch (TIDEWALK_ALLOC_WRITE_WATCH=1): {n} alive, {:.1} MB under the watch; since \
         the start {made} made, {refused} refused by the host (left to the heap), {lost} given up in part by the title (copied \
         whole since); {split:.1} askings a frame over two or more of them, asked piece by piece; {whole:.2} MB a frame still \
         copied whole{stale}",
        bytes as f64 / 1e6
    ))
}

/// For the copy statistics' "copied whole" lines: why the kernel has no
/// answer for `[at, at + len)`, as the host sees it now. The kind of memory,
/// the allocation it starts in and whether it ends there, whether its 64 KiB
/// pages (what a refresh asks about) do, whether that allocation is
/// write-watched, and whether it is one we watch.
#[cfg(feature = "diagnostics")]
pub(crate) fn unwatched_why(at: usize, len: usize) -> String {
    use windows_sys::Win32::System::Memory::{GetWriteWatch, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let ask = |address: usize| {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) };
        (n != 0).then_some(info)
    };
    let end = at.saturating_add(len.max(1));
    let (Some(first), Some(last), paged) = (ask(at), ask(end - 1), ask(end.div_ceil(PAGE) * PAGE - 1)) else {
        return "not there".into();
    };
    let kind = match first.Type {
        MEM_PRIVATE => "private",
        MEM_MAPPED => "a view",
        MEM_IMAGE => "an image",
        _ => "not committed",
    };
    let base = first.AllocationBase;
    let same = |i: Option<MEMORY_BASIC_INFORMATION>| if i.is_some_and(|i| i.AllocationBase == base) { "yes" } else { "no" };
    let page = at / KERNEL_PAGE * KERNEL_PAGE;
    let (mut found, mut count, mut granularity) = ([0usize; 1], 1usize, 0u32);
    // SAFETY: room for one address; nothing reset.
    let watched = unsafe { GetWriteWatch(0, page as *const _, KERNEL_PAGE, found.as_mut_ptr().cast(), &mut count, &mut granularity) } == 0;
    format!(
        "{kind}, allocation {:#x}; ends in it {}, its 64 KiB pages do {}; write-watched {}; ours {}",
        base as usize,
        same(Some(last)),
        same(paged),
        if watched { "yes" } else { "no" },
        if watched_unguarded(at, end) { "yes" } else { "no" }
    )
}

/// Once a frame: a hundredth of the known holes are looked at, in case one
/// was filled with nobody telling ([`title_memory_allocated`],
/// [`title_memory_remapped`]), which no title we know does.
pub(crate) fn look_at_holes() {
    const PARTS: usize = 100;
    if !known_holes() {
        return;
    }
    static FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let blocks: Vec<usize> = {
        let g = guards();
        let from = FROM.load(std::sync::atomic::Ordering::Relaxed);
        let part: Vec<usize> = g.held.range(from..).take(g.held.len() / PARTS + 1).collect();
        FROM.store(part.last().map_or(0, |b| b + 1), std::sync::atomic::Ordering::Relaxed);
        part
    };
    let mut until = 0;
    for block in blocks {
        if block >= until {
            until = uncommitted_end(block);
        }
        if block >= until {
            // (Or unmapped memory was mapped since the part was taken: told
            // already, and forgotten.)
            let mut g = guards();
            if g.held.remove(block) {
                PUBLISHED.clear(block);
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::warn!(
                        address = format_args!("{:#x}", block * BLOCK),
                        "a placeholder of the title's was filled with nobody telling (TIDEWALK_KNOWN_HOLES=0 asks every time)"
                    );
                });
            }
        }
    }
}

/// Whether a block of `[start, end)` is view memory read-only by our hand:
/// the kernel keeps no written pages of it and would refuse an asking.
pub(crate) fn guarded(start: usize, end: usize) -> bool {
    PROTECTED.any(start / BLOCK, end.div_ceil(BLOCK))
}

/// Whether nothing of `[start, end)` can have been written since an asking
/// noted it in the journal ([`PUBLISHED`]).
fn published(start: usize, end: usize) -> bool {
    // (Blocks written through our view by the heap hooks are told first.)
    crate::heap_hooks::tell_watch();
    published_after_tell(start, end)
}

#[inline]
fn published_after_tell(start: usize, end: usize) -> bool {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    // (In this order: who puts something in beside a guard sets the one bit,
    // then clears the other, which an asking that is publishing the block may
    // just be setting.)
    light() && PUBLISHED.all(first, last) && !BESIDE.any(first, last)
}

/// Since the last frame line: what asking about title memory was. Kernel
/// askings and the KiB they walked; view ranges answered by their bits, by
/// the guards whole clean, and block by block; blocks made read-only; blocks
/// opened by ourselves; nanoseconds waiting for the guards' lock and
/// nanoseconds of changing protections (all threads); questions to Windows
/// about holes; kernel askings refused; nanoseconds in kernel askings; the
/// 4 KiB pages they found written.
#[cfg(feature = "diagnostics")]
static ASKS: [std::sync::atomic::AtomicU64; 13] = [const { std::sync::atomic::AtomicU64::new(0) }; 13];

#[cfg(feature = "diagnostics")]
fn tally(what: usize, n: u64) {
    ASKS[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

/// [`ASKS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn asks() -> [u64; 13] {
    std::array::from_fn(|i| ASKS[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// The guards' lock, the wait for it counted.
#[track_caller]
fn guards_timed() -> GuardsHeld {
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let g = guards();
    #[cfg(feature = "diagnostics")]
    tally(7, started.elapsed().as_nanos() as u64);
    g
}

/// A set of blocks, a bit each: a fault, or a look at a range of thousands of
/// blocks, is a few words of it and no walk through a tree of every guarded
/// block there is.
struct Blocks(BTreeMap<usize, Box<[u64; Blocks::WORDS]>>);

impl Blocks {
    /// The words of 4 GiB.
    const WORDS: usize = 1 << 10;
    const IN_PIECE: usize = Blocks::WORDS * 64;

    const fn new() -> Blocks {
        Blocks(BTreeMap::new())
    }

    fn word(&self, word: usize) -> u64 {
        self.0.get(&(word / Blocks::WORDS)).map_or(0, |piece| piece[word % Blocks::WORDS])
    }

    fn contains(&self, block: usize) -> bool {
        self.word(block / 64) >> (block % 64) & 1 != 0
    }

    /// Whether it was not there.
    fn insert(&mut self, block: usize) -> bool {
        let piece = self.0.entry(block / Blocks::IN_PIECE).or_insert_with(|| Box::new([0; Blocks::WORDS]));
        let word = &mut piece[block % Blocks::IN_PIECE / 64];
        let was = *word;
        *word |= 1 << (block % 64);
        was != *word
    }

    /// Whether it was there.
    fn remove(&mut self, block: usize) -> bool {
        let Some(piece) = self.0.get_mut(&(block / Blocks::IN_PIECE)) else {
            return false;
        };
        let word = &mut piece[block % Blocks::IN_PIECE / 64];
        let was = *word;
        *word &= !(1 << (block % 64));
        was != *word
    }

    fn insert_all(&mut self, blocks: std::ops::Range<usize>) {
        for block in blocks {
            self.insert(block);
        }
    }

    /// Those of `range`, in order.
    fn range(&self, range: impl RangeBounds<usize>) -> impl Iterator<Item = usize> + '_ {
        let first = match range.start_bound() {
            Bound::Included(&first) => first,
            Bound::Excluded(&before) => before.saturating_add(1),
            Bound::Unbounded => 0,
        };
        // (Exclusive. No block's number is near the top.)
        let last = match range.end_bound() {
            Bound::Included(&last) => last.saturating_add(1),
            Bound::Excluded(&last) => last,
            Bound::Unbounded => usize::MAX,
        }
        .max(first);
        self.0.range(first / Blocks::IN_PIECE..=last / Blocks::IN_PIECE).flat_map(move |(&piece, words)| {
            let base = piece * Blocks::IN_PIECE;
            let from = first.max(base) - base;
            let to = last.min(base + Blocks::IN_PIECE).saturating_sub(base);
            let words = if from < to { &words[from / 64..to.div_ceil(64)] } else { &[][..] };
            words.iter().enumerate().flat_map(move |(k, &bits)| {
                let at = (from / 64 + k) * 64;
                BitsOf(bits & in_word(at, from, to)).map(move |bit| base + at + bit)
            })
        })
    }

    fn len(&self) -> usize {
        self.0.values().flat_map(|piece| piece.iter()).map(|word| word.count_ones() as usize).sum()
    }

    /// Whether every block of `[first, last)` is there (`range(first..last).count() == last - first`,
    /// a word at a time instead of a block at a time). [`guard`] asks it of every range it is given,
    /// under the guards' lock, and a frame's ranges are some 150,000 blocks.
    #[allow(dead_code)] // the merged guard path no longer asks it (main's guard kept)
    fn all(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let Some(piece) = self.0.get(&(block / Blocks::IN_PIECE)) else {
                return false;
            };
            let base = block / Blocks::IN_PIECE * Blocks::IN_PIECE;
            let piece_end = (base + Blocks::IN_PIECE).min(last);
            while block < piece_end {
                let at = block / 64 * 64;
                let mask = in_word(at, block, piece_end);
                if piece[(at - base) / 64] & mask != mask {
                    return false;
                }
                block = (at + 64).min(piece_end);
            }
        }
        true
    }
}

/// Of the 64 blocks from `at` on, those in `[from, to)`, a bit each.
fn in_word(at: usize, from: usize, to: usize) -> u64 {
    let low = from.saturating_sub(at).min(64);
    let high = to.saturating_sub(at).min(64);
    if low >= high { 0 } else { (u64::MAX >> (64 - (high - low))) << low }
}

/// The bits of a word that are set, by number.
struct BitsOf(u64);

impl Iterator for BitsOf {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        let bit = (self.0 != 0).then(|| self.0.trailing_zeros() as usize)?;
        self.0 &= self.0 - 1;
        Some(bit)
    }
}

/// Whether a write fault opens the view that was written and leaves the
/// page's other views read-only, not clean any more
/// (`TIDEWALK_OPEN_ONE_VIEW=0`: opens them all, as before).
///
/// The others were opened (a change of protection each, under the guards'
/// lock, with other faults waiting) and made read-only again when the page
/// was next taken, though the title writes through one of them: 586 faults a
/// frame opened 880 blocks (run faults-1). A write through one left as it was
/// faults, and opens it.
fn open_one_view() -> bool {
    crate::toggled!("TIDEWALK_OPEN_ONE_VIEW")
}

/// How long a block the title has just opened by a write is left open by
/// those that take it (`TIDEWALK_GUARD_REST=<microseconds>`, 3,000 unless
/// given; `0`: not at all, as before).
///
/// 220 of a frame's 586 faults came within 3 ms after a refresh had taken the
/// block and made it read-only, while the title was still writing it, and
/// what a refresh takes is asked about again by the next within a millisecond
/// (run faults-1): made read-only, written, opened, up to a dozen times a
/// frame. A block that rests counts as written at each asking, so nothing is
/// missed; it is read-only at the first asking after its rest, which the
/// title's later writes are seen by.
fn rest() -> std::time::Duration {
    #[cfg(test)]
    {
        REST_IN_TEST.get()
    }
    #[cfg(not(test))]
    {
        static US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        if !crate::toggled!("TIDEWALK_GUARD_REST") {
            return std::time::Duration::ZERO;
        }
        let us = *US.get_or_init(|| {
            std::env::var("TIDEWALK_GUARD_REST").ok().and_then(|v| v.trim().parse().ok()).filter(|us| *us > 1).unwrap_or(3000)
        });
        std::time::Duration::from_micros(us)
    }
}

#[cfg(test)]
thread_local! {
    /// [`rest`], for what this thread asks.
    static REST_IN_TEST: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
    /// [`hot`], for this thread's faults.
    static HOT_IN_TEST: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

/// How long a block the title writes again and again is left open
/// (`TIDEWALK_GUARD_HOT=<milliseconds>`; off unless given, 50 when only
/// `TIDEWALK_AB` names it, which turns it on and off): a block that a write
/// fault opens within that time after its last rest ended rests that long.
///
/// Nearly every block a frame makes read-only is written again and faults:
/// 321 to 1,017 blocks made read-only and 323 to 331 guard faults a frame
/// in play (logs coolfox-20261126-155824 and -172435), each fault a change
/// of protection on a title thread and each guarding one on ours, with the
/// guards' lock held. A block that rests counts as written at every asking,
/// as for [`rest`], so nothing is missed: it is copied at each refresh that
/// takes it while it rests, with no fault and no change of protection.
fn hot() -> Option<std::time::Duration> {
    #[cfg(test)]
    {
        let keep = HOT_IN_TEST.get();
        (!keep.is_zero()).then_some(keep)
    }
    #[cfg(not(test))]
    {
        static HOT: std::sync::OnceLock<(std::time::Duration, Option<u32>)> = std::sync::OnceLock::new();
        let &(keep, _bit) = HOT.get_or_init(|| {
            let ms = std::env::var("TIDEWALK_GUARD_HOT").ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|ms| *ms > 0.0);
            #[cfg(any(feature = "diagnostics", feature = "ab"))]
            let bit = crate::ab::bit("TIDEWALK_GUARD_HOT");
            #[cfg(not(any(feature = "diagnostics", feature = "ab")))]
            let bit = None;
            let ms = ms.or(bit.map(|_| 50.0)).unwrap_or(0.0);
            (std::time::Duration::from_secs_f64(ms.min(1e6) / 1000.0), bit)
        });
        #[cfg(any(feature = "diagnostics", feature = "ab"))]
        if _bit.is_some_and(|bit| !crate::ab::on(bit)) {
            return None;
        }
        (!keep.is_zero()).then_some(keep)
    }
}

struct Guards {
    /// Blocks we made read-only.
    protected: Blocks,
    /// Of those, the ones guarded in the books alone (`SoftViews`), with no
    /// host `VirtualProtect` to undo on unguard.
    soft: Blocks,
    /// Of those, the ones not written since a copy took them.
    clean: Blocks,
    /// Blocks already copied as zeros. While they remain wholly uncommitted,
    /// the copy can skip hundreds of MB of failing kernel reads per world frame.
    absent: Blocks,
    /// Of those, the ones in placeholders ([`known_holes`]).
    held: Blocks,
    /// Blocks that were absent and turned out to be other memory than views
    /// when something was there again: never guarded, copied every time.
    foreign: BTreeSet<usize>,
    /// Blocks (first, past the last) the kernel writes now
    /// ([`kernel_writing`]), and blocks the runtime has unmapped in a change
    /// not yet done ([`title_memory_unmapping`]). Not in the sets above, and
    /// left as they are by [`guard`], which reports them written.
    kernel: Vec<(usize, usize)>,
    changing: Vec<(usize, usize)>,
    /// Blocks whose page is shown at other addresses too and that were made
    /// read-only together with those (which are in it as well): what opens
    /// one opens them all. (A write's range can be huge, `fread`'s, so only
    /// these are looked up.)
    aliased: Blocks,
    /// Blocks opened by a write fault, when ([`rest`]), and how long they
    /// rest for being written again and again ([`hot`]; zero if not).
    opened: std::collections::HashMap<usize, (std::time::Instant, std::time::Duration), std::hash::BuildHasherDefault<PageHash>>,
}

impl Guards {
    fn left_alone(&self, block: usize) -> bool {
        self.kernel.iter().chain(&self.changing).any(|&(first, last)| (first..last).contains(&block))
    }

    /// Whether `block` is left open for now: the title has just written it.
    fn rests(&self, block: usize, rest: std::time::Duration) -> bool {
        self.opened.get(&block).is_some_and(|&(at, hot)| at.elapsed() < rest.max(hot))
    }

    /// A write fault opened `block`.
    fn opened(&mut self, block: usize) {
        self.opened_at(block, std::time::Instant::now(), hot());
    }

    /// A write fault opened `block` at `at`; `hot`, as the faulting thread
    /// found [`hot`].
    fn opened_at(&mut self, block: usize, at: std::time::Instant, hot: Option<std::time::Duration>) {
        const MANY: usize = 1 << 13;
        if self.opened.len() >= MANY {
            self.opened.retain(|_, (at, hot)| at.elapsed() < (*hot).max(std::time::Duration::from_millis(50)));
            if self.opened.len() >= MANY {
                self.opened.clear();
            }
        }
        put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        // Opened again within that time after its last rest: it rests that
        // long now.
        let hot = hot
            .filter(|&keep| {
                self.opened.get(&block).is_some_and(|&(before, rested)| at.saturating_duration_since(before) < rested.max(rest()) + keep)
            })
            .unwrap_or_default();
        self.opened.insert(block, (at, hot));
    }

    /// `block`'s page is guarded together with its other views ([`ALIASED`]
    /// first).
    fn alias(&mut self, block: usize) {
        ALIASED.set(block);
        self.aliased.insert(block);
    }

    fn unalias(&mut self, block: usize) {
        if self.aliased.remove(block) {
            ALIASED.clear(block);
        }
    }
}

static GUARDS: Mutex<Guards> = Mutex::new(Guards {
    protected: Blocks::new(),
    soft: Blocks::new(),
    clean: Blocks::new(),
    absent: Blocks::new(),
    held: Blocks::new(),
    foreign: BTreeSet::new(),
    kernel: Vec::new(),
    changing: Vec::new(),
    aliased: Blocks::new(),
    opened: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
});

/// Diagnostics, since the last line: nanoseconds the refresh helpers
/// (`tidewalk-wide`) and the submitting thread (`tidewalk-submit`) waited for
/// the guards' lock.
#[cfg(feature = "diagnostics")]
static GUARDS_WAITED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Adds a wait for the guards' lock since `began` to [`GUARDS_WAITED`], if
/// this thread is one of those.
#[cfg(feature = "diagnostics")]
fn guards_waited(began: std::time::Instant) {
    if let Some(sum) = GUARDS_WAITED.get(waiter()) {
        sum.fetch_add(began.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The slot of [`GUARDS_WAITED`] this thread's waits go to, 2 for none, by
/// its name.
#[cfg(feature = "diagnostics")]
fn waiter() -> usize {
    thread_local! {
        static WHO: usize = match std::thread::current().name() {
            Some(name) if name.starts_with("tidewalk-wide") => 0,
            Some("tidewalk-submit") => 1,
            _ => 2,
        };
    }
    WHO.with(|who| *who)
}

/// Whether the guards' lock is timed by where it is taken
/// (`TIDEWALK_GUARDS_WHO=1`, diagnostics builds; [`guards_who_line`]).
#[cfg(feature = "diagnostics")]
fn guards_who() -> bool {
    #[cfg(test)]
    if WHO_IN_TEST.get() {
        return true;
    }
    crate::asked_for!("TIDEWALK_GUARDS_WHO")
}

#[cfg(all(test, feature = "diagnostics"))]
thread_local! {
    /// [`guards_who`], for this thread's takes.
    static WHO_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Places [`GUARDS_WHO`] keeps apart; the last one takes the rest, and waits
/// that began with no holder known.
#[cfg(feature = "diagnostics")]
const WHO_SITES: usize = 64;

/// Diagnostics with [`guards_who`], since the last line, by the place the
/// guards' lock was taken ([`GUARDS_WHO_AT`]): takes, nanoseconds held, waits
/// of all threads that began while a take of there held it, their
/// nanoseconds, and the nanoseconds of those of the submitting thread.
#[cfg(feature = "diagnostics")]
static GUARDS_WHO: [[std::sync::atomic::AtomicU64; 5]; WHO_SITES] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 5] }; WHO_SITES];

/// The places of [`GUARDS_WHO`]: line and column in this file (line << 32),
/// 0 free, `u64::MAX` the others.
#[cfg(feature = "diagnostics")]
static GUARDS_WHO_AT: [std::sync::atomic::AtomicU64; WHO_SITES] = [const { std::sync::atomic::AtomicU64::new(0) }; WHO_SITES];

/// The place of [`GUARDS_WHO`] of the holder of the guards' lock now, plus
/// one; 0 for none known.
#[cfg(feature = "diagnostics")]
static GUARDS_HOLDER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Diagnostics: [`guard`]'s reads of the runtime's books over its whole
/// range under the guards' lock, and their nanoseconds, since the last line.
#[cfg(feature = "diagnostics")]
static SOFT_READ: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Diagnostics, since the last line, of what was done with the guards' lock
/// held: protection calls and their nanoseconds, the nanoseconds of those of
/// them [`cover`] made, nanoseconds in [`cover`] (its calls with it), and in
/// [`settle`] (with [`guards_who`]).
#[cfg(feature = "diagnostics")]
static HELD_IN: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Diagnostics with [`guards_who`], since the last line: holds of the guards'
/// lock (0) and waits for it (1) by length ([`LENGTHS`]): how many, and their
/// nanoseconds.
#[cfg(feature = "diagnostics")]
static BY_LENGTH: [[[std::sync::atomic::AtomicU64; 2]; 4]; 2] =
    [const { [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 4] }; 2];

/// The bounds of [`BY_LENGTH`]'s lengths, in nanoseconds: under 10 us, to
/// 100 us, to 1 ms, longer.
#[cfg(feature = "diagnostics")]
const LENGTHS: [u64; 3] = [10_000, 100_000, 1_000_000];

/// Diagnostics, since the last line: takes of the guards' lock that found it
/// held and got it spinning ([`guards_spin`]), and those that blocked after.
#[cfg(feature = "diagnostics")]
static SPUN: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(feature = "diagnostics")]
thread_local! {
    /// Whether this thread is in [`cover`], for [`HELD_IN`].
    static IN_COVER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Protection calls made with the guards' lock held: `n` of them, `ns`.
#[cfg(feature = "diagnostics")]
fn protected_held(n: u64, ns: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    HELD_IN[0].fetch_add(n, Relaxed);
    HELD_IN[1].fetch_add(ns, Relaxed);
    if IN_COVER.get() {
        HELD_IN[2].fetch_add(ns, Relaxed);
    }
}

/// A hold of the guards' lock (`kind` 0) or a wait for it (1) of `ns`.
#[cfg(feature = "diagnostics")]
fn by_length(kind: usize, ns: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let at = LENGTHS.iter().position(|&bound| ns < bound).unwrap_or(LENGTHS.len());
    BY_LENGTH[kind][at][0].fetch_add(1, Relaxed);
    BY_LENGTH[kind][at][1].fetch_add(ns, Relaxed);
}

/// Microseconds a take of the guards' lock that finds it held tries again,
/// spinning, before it blocks (`TIDEWALK_GUARDS_SPIN=<micros>`, at most 500;
/// off unless set). Named in `TIDEWALK_AB`: its value, 100 if it has none, in
/// the phases it is on; none in the others.
fn guards_spin() -> std::time::Duration {
    static SPIN: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let spin = *SPIN.get_or_init(|| {
        std::env::var("TIDEWALK_GUARDS_SPIN").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0).min(500)
    });
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if let Some(on) = crate::ab_on!("TIDEWALK_GUARDS_SPIN") {
        return std::time::Duration::from_micros(if !on { 0 } else if spin == 0 { 100 } else { spin });
    }
    std::time::Duration::from_micros(spin)
}

/// `lock`, if it can be had by trying again for `spin`, spinning between the
/// tries; `None` if it is still held then (at once for no time).
fn spin_for<T>(lock: &std::sync::Mutex<T>, spin: std::time::Duration) -> Option<std::sync::MutexGuard<'_, T>> {
    if spin.is_zero() {
        return None;
    }
    let until = std::time::Instant::now() + spin;
    loop {
        match lock.try_lock() {
            Ok(g) => return Some(g),
            Err(std::sync::TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        if std::time::Instant::now() >= until {
            return None;
        }
        for _ in 0..16 {
            std::hint::spin_loop();
        }
    }
}

/// The slot of [`GUARDS_WHO`] of the place `key` ([`GUARDS_WHO_AT`]).
#[cfg(feature = "diagnostics")]
fn who_site(key: u64) -> usize {
    who_site_in(&GUARDS_WHO_AT, key)
}

/// [`who_site`] in `places`.
#[cfg(feature = "diagnostics")]
fn who_site_in(places: &[std::sync::atomic::AtomicU64; WHO_SITES], key: u64) -> usize {
    use std::sync::atomic::Ordering::Relaxed;
    for (i, slot) in places[..WHO_SITES - 1].iter().enumerate() {
        let mut was = slot.load(Relaxed);
        if was == 0 {
            was = slot.compare_exchange(0, key, Relaxed, Relaxed).unwrap_or_else(|other| other);
        }
        if was == 0 || was == key {
            return i;
        }
    }
    places[WHO_SITES - 1].store(u64::MAX, Relaxed);
    WHO_SITES - 1
}

/// A wait for the guards' lock since `began`, which began while the take
/// of [`GUARDS_WHO`]'s place `behind - 1` held it (0: none known).
#[cfg(feature = "diagnostics")]
fn who_waited(behind: usize, began: std::time::Instant) {
    use std::sync::atomic::Ordering::Relaxed;
    let site = behind.checked_sub(1).unwrap_or_else(|| {
        GUARDS_WHO_AT[WHO_SITES - 1].store(u64::MAX, Relaxed);
        WHO_SITES - 1
    });
    let ns = began.elapsed().as_nanos() as u64;
    by_length(1, ns);
    GUARDS_WHO[site][2].fetch_add(1, Relaxed);
    GUARDS_WHO[site][3].fetch_add(ns, Relaxed);
    if waiter() == 1 {
        GUARDS_WHO[site][4].fetch_add(ns, Relaxed);
    }
}

/// With [`guards_who`]: the line of the guards' lock by where it was taken,
/// per frame, the places most waited behind first; `None` with it off.
#[cfg(feature = "diagnostics")]
pub(crate) fn guards_who_line(frames: f64) -> Option<String> {
    use std::sync::atomic::Ordering::Relaxed;
    if !guards_who() {
        return None;
    }
    let mut sites: Vec<(u64, [u64; 5])> = (0..WHO_SITES)
        .map(|i| (GUARDS_WHO_AT[i].load(Relaxed), std::array::from_fn(|j| GUARDS_WHO[i][j].swap(0, Relaxed))))
        .filter(|&(at, n)| at != 0 && n.iter().any(|&n| n != 0))
        .collect();
    sites.sort_by_key(|&(_, n)| std::cmp::Reverse(n[3]));
    let per = |n: u64| n as f64 / frames;
    let ms = |ns: u64| ns as f64 / 1e6 / frames;
    let held: u64 = sites.iter().map(|&(_, n)| n[1]).sum();
    let [calls, called, covered, cover, settled] = std::array::from_fn(|i| HELD_IN[i].swap(0, Relaxed));
    let rest = held.saturating_sub(called - covered.min(called) + cover + settled);
    let lengths = |kind: usize| {
        let names = ["under 10 us", "10-100 us", "100 us-1 ms", "over 1 ms"];
        let parts: Vec<String> = names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let [n, ns] = [0, 1].map(|j| BY_LENGTH[kind][i][j].swap(0, Relaxed));
                format!("{name} {:.1} in {:.2} ms", per(n), ms(ns))
            })
            .collect();
        parts.join(", ")
    };
    let [spun, blocked] = [0, 1].map(|i| SPUN[i].swap(0, Relaxed));
    let split = format!(
        "held {:.2} ms in all: protection calls {:.1} in {:.2} ms ({:.2} ms of them by cover), cover and protect_alias \
         {:.2} ms with their calls, settle {:.2} ms, the rest {:.2} ms; holds by length: {}; waits by length: {}; \
         TIDEWALK_GUARDS_SPIN: {:.1} waits got it spinning, {:.1} blocked after",
        ms(held),
        per(calls),
        ms(called),
        ms(covered),
        ms(cover),
        ms(settled),
        ms(rest),
        lengths(0),
        lengths(1),
        per(spun),
        per(blocked)
    );
    let list: Vec<String> = sites
        .iter()
        .take(12)
        .map(|&(at, n)| {
            let at = if at == u64::MAX { "elsewhere or not known".to_string() } else { format!("watch.rs:{}:{}", at >> 32, at & 0xffff_ffff) };
            format!(
                "{at} taken {:.1}, held {:.2} ms, waited behind {:.2} ms in {:.1} waits (the submitting thread {:.2} ms)",
                per(n[0]),
                ms(n[1]),
                ms(n[3]),
                per(n[2]),
                ms(n[4])
            )
        })
        .collect();
    let [reads, ns] = [0, 1].map(|i| SOFT_READ[i].swap(0, Relaxed));
    let [later, later_ns, at_once, refused] = std::array::from_fn(|i| COVERED_LATER[i].swap(0, Relaxed));
    Some(format!(
        "the guards' lock by where it was taken, per frame (TIDEWALK_GUARDS_WHO=1; a wait counts behind the take that held the \
         lock when it began): {}; {split}; of the holds, guard() reading the runtime's books over its whole range {:.2} ms \
         in {:.1} (TIDEWALK_GUARDS_LEAN=1 reads them only when it arms a run); TIDEWALK_COVER_LATER: cover's protection calls \
         made after the lock was let go {:.1} in {:.2} ms, made under it after all {:.1}, refused {:.1}",
        list.join("; "),
        ms(ns),
        per(reads),
        per(later),
        ms(later_ns),
        per(at_once),
        per(refused)
    ))
}

/// The guards' lock held ([`guards`]); with [`guards_who`] the hold is
/// timed by where it was taken.
struct GuardsHeld {
    g: std::sync::MutexGuard<'static, Guards>,
    #[cfg(feature = "diagnostics")]
    who: Option<(usize, std::time::Instant)>,
    /// (After `g`: dropped once the lock is let go.)
    _later: CoverLater,
}

impl std::ops::Deref for GuardsHeld {
    type Target = Guards;

    fn deref(&self) -> &Guards {
        &self.g
    }
}

impl std::ops::DerefMut for GuardsHeld {
    fn deref_mut(&mut self) -> &mut Guards {
        &mut self.g
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for GuardsHeld {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        // (Before the lock is let go, when the field is dropped.)
        if let Some((site, at)) = self.who {
            GUARDS_HOLDER.store(0, Relaxed);
            let ns = at.elapsed().as_nanos() as u64;
            by_length(0, ns);
            GUARDS_WHO[site][1].fetch_add(ns, Relaxed);
        }
    }
}

/// The guards' lock, with what faults opened without it settled first
/// ([`settle`]).
#[track_caller]
fn guards() -> GuardsHeld {
    // (Here, not in the closure below, which is no `track_caller` and would
    // be the place of every take.)
    #[cfg(feature = "diagnostics")]
    let at = std::panic::Location::caller();
    #[cfg(feature = "diagnostics")]
    let site = guards_who().then(|| who_site(u64::from(at.line()) << 32 | u64::from(at.column())));
    let g = match GUARDS.try_lock() {
        Ok(g) => g,
        // (Held by this, whoever panicked with it: not to be asked for again.)
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let _waiting = crate::host::parts::Clock::start(crate::host::parts::GUARDS_WAIT);
            #[cfg(feature = "diagnostics")]
            let began = std::time::Instant::now();
            #[cfg(feature = "diagnostics")]
            let behind = GUARDS_HOLDER.load(std::sync::atomic::Ordering::Relaxed);
            let spin = guards_spin();
            let g = waited(3, || match spin_for(&GUARDS, spin) {
                Some(g) => {
                    #[cfg(feature = "diagnostics")]
                    SPUN[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    g
                }
                None => {
                    #[cfg(feature = "diagnostics")]
                    if !spin.is_zero() {
                        SPUN[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    GUARDS.lock().unwrap_or_else(|e| e.into_inner())
                }
            });
            #[cfg(feature = "diagnostics")]
            {
                guards_waited(began);
                if site.is_some() {
                    who_waited(behind, began);
                }
            }
            g
        }
    };
    let mut g = GuardsHeld {
        g,
        #[cfg(feature = "diagnostics")]
        who: site.map(|site| {
            GUARDS_HOLDER.store(site + 1, std::sync::atomic::Ordering::Relaxed);
            GUARDS_WHO[site][0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            (site, std::time::Instant::now())
        }),
        _later: CoverLater,
    };
    #[cfg(feature = "diagnostics")]
    let settling = g.who.is_some().then(std::time::Instant::now);
    settle(&mut g);
    #[cfg(feature = "diagnostics")]
    if let Some(began) = settling {
        HELD_IN[4].fetch_add(began.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    }
    g
}

/// The 4 KiB pages of title memory that what shaders wrote was put into,
/// and the frame it last was: in pieces made when first needed and never let
/// go. Some 20,000 pages a frame are noted by the relay and the landing
/// threads: in a map behind one lock that was 309 waits for it and 280 looks
/// at its table in the 40 s of a profile, as many as all else of the landings'
/// notes (run faults-5).
struct Landed([std::sync::atomic::AtomicPtr<LandedPiece>; Landed::PIECES]);

/// Of 256 MiB: the frame (its low 31 bits and one), 0 for never.
type LandedPiece = [std::sync::atomic::AtomicU32; Landed::PAGES];

impl Landed {
    const PAGES: usize = 1 << 16;
    /// 128 TiB, what a process has.
    const PIECES: usize = 1 << 19;

    fn stamp(frame: u64) -> u32 {
        (frame as u32 & 0x7fff_ffff) + 1
    }

    fn note(&self, page: usize, frame: u64) {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed};
        let Some(place) = self.0.get(page / Landed::PAGES) else {
            return;
        };
        let mut piece = place.load(Acquire);
        if piece.is_null() {
            let made: Box<LandedPiece> = Box::new([const { std::sync::atomic::AtomicU32::new(0) }; Landed::PAGES]);
            let made = Box::into_raw(made);
            piece = match place.compare_exchange(std::ptr::null_mut(), made, AcqRel, Acquire) {
                Ok(_) => made,
                Err(there) => {
                    // SAFETY: made just now, and another thread's is there.
                    drop(unsafe { Box::from_raw(made) });
                    there
                }
            };
        }
        // SAFETY: a piece, which is never freed.
        let at = unsafe { &(&*piece)[page % Landed::PAGES] };
        let stamp = Landed::stamp(frame);
        // (Most are noted several times a frame: no write then.)
        if at.load(Relaxed) != stamp {
            at.store(stamp, Relaxed);
        }
    }

    /// Whether `page` was noted in a frame from `since` on, up to `now`.
    fn since(&self, page: usize, since: u64, now: u64) -> bool {
        let Some(place) = self.0.get(page / Landed::PAGES) else {
            return false;
        };
        // SAFETY: null, or a piece, which is never freed.
        let Some(piece) = (unsafe { place.load(std::sync::atomic::Ordering::Acquire).as_ref() }) else {
            return false;
        };
        let stamp = piece[page % Landed::PAGES].load(std::sync::atomic::Ordering::Relaxed);
        stamp != 0 && u64::from(Landed::stamp(now).wrapping_sub(stamp) & 0x7fff_ffff) <= now.saturating_sub(since)
    }
}

static LANDED: Landed = Landed([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Landed::PIECES]);

/// A page's number, spread.
#[derive(Default)]
struct PageHash(u64);

impl std::hash::Hasher for PageHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0 ^ n).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(26).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}

/// What shaders wrote is about to go into title memory at `[at, at + len)`.
pub(crate) fn landing(at: usize, len: usize) {
    landing_open_guards(at, len);
    landed_direct(&[(at, len)]);
}

/// Opens any guarded blocks in `[at, at + len)` before a direct landing write.
pub(crate) fn landing_open_guards(at: usize, len: usize) {
    let last = at.saturating_add(len).div_ceil(BLOCK);
    if !light() || PROTECTED.any(at / BLOCK, last) {
        let mut g = guards_timed();
        let opened = open(&mut g, at, at.saturating_add(len));
        #[cfg(feature = "diagnostics")]
        {
            tally(6, opened as u64);
            crate::faultbook::note(crate::faultbook::What::Ours, at / BLOCK, last, opened as u64);
        }
        let _ = opened;
    }
}

/// Notes direct landing spans `(at, len)` in `LANDED` (including aliased views)
/// and notifies descriptor host remapping in one batched pass.
pub(crate) fn landed_direct(spans: &[(usize, usize)]) {
    if spans.is_empty() {
        return;
    }
    let frame = crate::frame::current();
    for &(at, len) in spans {
        let (first, last) = (at / KERNEL_PAGE, (at + len.max(1) - 1) / KERNEL_PAGE);
        (first..=last).for_each(|page| LANDED.note(page, frame));
        for (block, others) in elsewhere(at, len) {
            let block = block / KERNEL_PAGE;
            let here = first.max(block)..=last.min(block + BLOCK / KERNEL_PAGE - 1);
            for other in others {
                here.clone().for_each(|page| LANDED.note(page - block + other / KERNEL_PAGE, frame));
            }
        }
    }
    crate::descriptor::host::remapped_ranges(spans.iter().copied());
}

/// What shaders wrote is in title memory `[at, at + len)`, put through the
/// title's own address after [`landing`]. The heap under the write watch has
/// no guards for `landing` to open, nor have our blocks ([`watched_unguarded`]):
/// while a submission's one asking stands
/// ([`ask_once`]) the other copies of the same memory learn of it from the
/// journal alone ([`wrote`]), and kept the bytes from before until the next
/// submission's asking. Noted after the bytes are in, as [`landed_beside`].
pub(crate) fn landed(at: usize, len: usize) {
    if watched_unguarded(at, at.saturating_add(len)) {
        wrote(at, len);
    }
    #[cfg(feature = "diagnostics")]
    crate::probe::landed(at, len);
}

/// What shaders wrote went into title memory through another view of the
/// same pages (`crate::inplace::beside`): `pages` (of 4 KiB, by number)
/// hold some of it, all of them in `spans` (address, bytes).
///
/// Nothing faulted and no guard was opened. A guarded block stays read-only,
/// clean, and known by its bit ([`PUBLISHED`]), all of which say that the
/// title wrote nothing there: our write is an entry of the journal, which
/// every answer about the block comes from, the quick ones and the guards'
/// alike (a block whose guard is off they report anyway). So neither the
/// guards' lock nor a protection is touched here, or by the next refresh.
/// Noted after the bytes are in, never before: a copy that read the block
/// before they were did so with the number of an asking made before that,
/// which is under the one given here, and takes it again; noted before, a
/// copy could read the older bytes with a number above the note's.
///
/// Returns the note's number, and for each 64 KiB block noted the number of
/// the block's last write before (0: none is known).
pub(crate) fn landed_beside(pages: &[usize], spans: &[(usize, usize)]) -> (u64, Vec<(usize, u64)>) {
    let mut before = Vec::with_capacity(spans.len());
    let noted;
    // The same pages at other addresses: copies of the memory there have not
    // what was put in either.
    let elsewhere = elsewhere_in(spans.iter().copied());
    {
        let frame = crate::frame::current();
        for &page in pages {
            LANDED.note(page, frame);
        }
        for (block, others) in &elsewhere {
            let first = block / KERNEL_PAGE;
            for &page in pages.iter().filter(|&&page| (first..first + BLOCK / KERNEL_PAGE).contains(&page)) {
                others.iter().for_each(|other| LANDED.note(page - first + other / KERNEL_PAGE, frame));
            }
        }
    }
    {
        let mut j = journal_mut();
        let now = next_asking();
        noted = now;
        let mut blocks: Vec<(usize, u16)> = Vec::with_capacity(spans.len());
        for &page in pages {
            let (block, part) = (page / PARTS, 1u16 << (page % PARTS));
            match blocks.last_mut() {
                Some((last, parts)) if *last == block => *parts |= part,
                _ => blocks.push((block, part)),
            }
        }
        for (block, parts) in blocks {
            before.push((block, j.note(block, parts, now)));
        }
        for (_, others) in &elsewhere {
            for other in others {
                j.note(other / PAGE, WHOLE, now);
            }
        }
    }
    // A placed texture there changes with no descriptor written.
    let aliases = elsewhere.into_iter().flat_map(|(_, others)| others).map(|other| (other, BLOCK));
    crate::descriptor::host::remapped_ranges(spans.iter().copied().chain(aliases));
    (noted, before)
}

/// Whether every write of the title's to 64 KiB block `block` so far is in
/// the journal ([`PUBLISHED`]).
pub(crate) fn block_published(block: usize) -> bool {
    published(block * BLOCK, (block + 1) * BLOCK)
}

/// Whether shaders' writes went into a page of `[at, at + len)` in the last
/// `frames` frames.
pub(crate) fn landed_lately(at: usize, len: usize, frames: u64) -> bool {
    let now = crate::frame::current();
    (at / 4096..=(at + len.max(1) - 1) / 4096).any(|page| LANDED.since(page, now.saturating_sub(frames), now))
}

/// Whether every block of `[at, at + len)` is view memory written since a
/// host copy last took it: guarded then, and the guard is off. (Written by
/// the title, or by us putting a flight's shader writes into it, if not
/// beside the guard, [`landed_beside`].) Not for
/// blocks no copy ever took, which were never guarded: the caller's range
/// lies in a copy a flight was given, which took all of it. (Nor for blocks
/// read-only by way of another view of their page: whether they were written
/// since is not known.)
pub(crate) fn written_since_taken(at: usize, len: usize) -> bool {
    // The heap under the write watch has no guards to say so: not known.
    // (Nor have our blocks, `alloc_watched`.)
    if len == 0 || watched_unguarded(at, at + len) {
        return false;
    }
    let g = guards();
    (at / BLOCK..=(at + len - 1) / BLOCK)
        .all(|b| !g.clean.contains(b) && !g.absent.contains(b) && !g.protected.contains(b))
}

/// For view memory: the pages of `[start, end)`'s blocks written since
/// they were last guarded (all of a block's pages), guarding them again
/// before the caller copies them. `None` if the memory is not a view.
fn guard(start: usize, end: usize) -> Option<Vec<usize>> {
    // (Blocks written through our view by the heap hooks are told first.)
    crate::heap_hooks::tell_watch();
    // A range whose first block the guards hold already (read-only by our
    // hand, or noted absent) is a view: no question to Windows. The
    // question walks the page tables to the end of the pages that share the
    // first one's state, and a guarded view is one long run of read-only
    // pages: 0.6 ms for the title's 174 MB heap, 16 times a frame, and most
    // of the 68 ms a frame of "guards" (run 58).
    // `TIDEWALK_GUARD_ASK=1` asks every time, as before.
    static ASK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    let known = !*ASK.get_or_init(|| std::env::var_os("TIDEWALK_GUARD_ASK").is_some_and(|v| v == "1"))
        && (PROTECTED.any(first, first + 1) || {
            let g = guards_timed();
            g.protected.contains(first) || g.absent.contains(first)
        });
    if !known && !is_view(start, end) {
        return None;
    }
    install();
    // The holes that an ordinary commit may have filled, with no word of the
    // runtime's. Windows is asked with the lock not held (the range is, no
    // other thread asks about it: `ASKING`); what the runtime tells meanwhile
    // takes the block out of the set, and it is looked at as any other.
    let mut g = guards_timed();
    if clean_or_held(&g, first, last) && !unsettled(first, last) {
        if !BESIDE.any(first, last) {
            // Nothing written, mapped or new since the range was last taken.
            #[cfg(feature = "diagnostics")]
            tally(3, 1);
            return Some(Vec::new());
        }
        // Every block in the range is already guarded+clean or a known
        // placeholder hole; only blocks written beside the guards (e.g.
        // DirectStorage streaming into physical pages) need to be reported,
        // with no `VirtualProtect`, `VirtualQuery`, or `soft_runs` calls.
        let mut written = Vec::new();
        for word in first / 64..last.div_ceil(64) {
            let dirty = g.clean.word(word) & BESIDE.word(word) & in_word(word * 64, first, last);
            for bit in BitsOf(dirty) {
                let block = word * 64 + bit;
                if BESIDE.take(block) {
                    put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
                }
                written.push(block);
            }
        }
        drop(g);
        #[cfg(feature = "diagnostics")]
        {
            tally(3, 1);
            crate::faultbook::note(crate::faultbook::What::Asked, first, last, written.len() as u64);
        }
        return Some(written);
    }
    let unsure: Vec<_> = g.absent.range(first..last).filter(|block| !g.held.contains(*block)).collect();
    let mut came: Vec<(usize, bool)> = Vec::new();
    if !unsure.is_empty() {
        drop(g);
        let mut uncommitted_until = first;
        for block in unsure {
            // One question for the blocks of a region.
            if block >= uncommitted_until {
                uncommitted_until = uncommitted_end(block);
                #[cfg(feature = "diagnostics")]
                tally(9, 1);
            }
            if block >= uncommitted_until {
                // The hole may have been given up, and its address be the
                // title's heap's, or code's, now: not ours to guard.
                came.push((block, is_view(block * BLOCK, (block + 1) * BLOCK)));
            }
        }
        g = guards_timed();
    }
    let rest = rest();
    // Read under the lock: a view made real meanwhile (`title_memory_made_real`, which
    // opens it under this lock) must not be taken as still soft, guarded with no protection.
    // With `TIDEWALK_GUARDS_LEAN=1` read at the first run armed, still under the lock and no
    // earlier than before: [`arm`] alone uses it, most askings arm nothing, and a walk of
    // the runtime's books over the whole range (tens of thousands of views) was held for that.
    let soft = std::cell::OnceCell::new();
    let soft_now = || {
        soft.get_or_init(|| {
            #[cfg(feature = "diagnostics")]
            let began = std::time::Instant::now();
            let runs = soft_runs(first * BLOCK, (last - first) * BLOCK);
            #[cfg(feature = "diagnostics")]
            {
                SOFT_READ[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                SOFT_READ[1].fetch_add(began.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
            }
            runs
        })
    };
    if !guards_lean() {
        soft_now();
    }
    #[cfg(feature = "diagnostics")]
    tally(4, 1);
    for &(block, view) in &came {
        if g.absent.remove(block) && !view {
            g.foreign.insert(block);
        }
    }
    // The range's blocks that are neither clean nor known to be holes. A
    // frame asks about some 10 GB of view memory, 150,000 blocks, nearly all
    // clean.
    let mut written = Vec::new();
    for word in first / 64..last.div_ceil(64) {
        let known = (g.clean.word(word) & !BESIDE.word(word) | g.absent.word(word)) & !OPENING.word(word) & !TOLD.word(word);
        written.extend(BitsOf(!known & in_word(word * 64, first, last)).map(|bit| word * 64 + bit));
    }
    let mut run: Option<(usize, usize)> = None;
    for &block in &written {
        if let Some((from, to)) = run
            && to != block
        {
            run = None;
            // Faults of the title's wait for the lock: each block is done on
            // its own, and looked at anew below.
            g = arm(g, from, to, true, soft_now());
        }
        // Opened by a fault that took no lock, or another view of such a
        // block's page, and not settled yet: told as written, and left as it
        // is (`OPENING`).
        if unsettled(block, block + 1) {
            if let Some((from, to)) = run.take() {
                g = arm(g, from, to, false, soft_now());
            }
            continue;
        }
        // Told as written by this, and read by the caller after.
        if BESIDE.take(block) {
            put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        }
        if g.protected.contains(block)
            && let Some((from, to)) = run.take()
        {
            // (Outside the lock this lets it go: the block is looked at anew.)
            g = arm(g, from, to, false, soft_now());
        }
        // Another asking may be arming it outside the lock: noted clean
        // below only once it is read-only.
        wait_armed(block, block + 1);
        if g.protected.contains(block) {
            // Read-only by way of another view of its page, or not clean
            // because one could not be made so. (Or clean, and bytes were put
            // in beside the guard: it stays.)
            if g.clean.contains(block) {
                continue;
            }
            if cover(&mut g, block, block + 1) {
                g.clean.insert(block);
            }
        } else if !g.foreign.contains(&block) && !g.left_alone(block) && !g.rests(block, rest) {
            run = Some((run.map_or(block, |r| r.0), block + 1));
        } else if let Some((from, to)) = run.take() {
            g = arm(g, from, to, false, soft_now());
        }
    }
    if let Some((from, to)) = run {
        g = arm(g, from, to, false, soft_now());
    }
    drop(g);
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Asked, first, last, written.len() as u64);
    Some(written)
}

/// Whether `[start, end)` is view memory. The title's views lie in
/// placeholders, mapped and unmapped block by block as it streams, so a
/// range can begin in a block that is not mapped right now: the first
/// pages of the range that are there decide. A range with nothing there
/// counts as a view (its blocks are noted absent, and looked at again when
/// the runtime maps them).
///
/// Looking at the first address only took such a range for "not a view":
/// its copy was marked not watched for good and copied whole at every
/// refresh, around its unmapped pages (run 54: 300 such ranges, 570 MB
/// copied a frame for them, 255 copies a frame reading around holes).
/// `TIDEWALK_GUARD_HOLES=0` looks at the first address only, as before.
fn is_view(start: usize, end: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    static HOLES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let holes = *HOLES.get_or_init(|| std::env::var_os("TIDEWALK_GUARD_HOLES").is_none_or(|v| v != "0"));
    let mut at = start;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        if n == 0 {
            return false;
        }
        if info.Type == MEM_MAPPED {
            return true;
        }
        // Committed memory that is no view (the title's heaps, ours), or
        // the answer as it was before.
        if info.State == MEM_COMMIT || !holes {
            return false;
        }
        // A hole (a placeholder, or free): on to what follows it.
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if next <= at || next >= end {
            return true;
        }
        at = next;
    }
}

/// Makes blocks `[from, to)` read-only and notes them guarded and clean;
/// block by block if they span views, leaving out any that fail, and
/// noting those not committed (unmapped) absent. The same physical pages
/// at every other view of them are made read-only too: a write through
/// one of those is this memory written, and only a fault can say so.
/// `TIDEWALK_VIEW_GUARD=0` leaves the other views as they are, as before.
fn protect(g: &mut Guards, from: usize, to: usize, soft: &[(usize, usize)]) {
    let _arming = crate::host::parts::Clock::spanned(crate::host::parts::REFRESH_ARM);
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Taken, from, to, 0);
    protect_here(g, from, to, soft);
    cover(g, from, to);
}

/// [`protect`] for a run [`guard`] decided under `g`; `let_go`: the lock is
/// let go and taken again after, for the faults waiting for it.
///
/// With `TIDEWALK_ARM_OUTSIDE=1` the protection call is made without the
/// lock. Under it the run is noted guarded (not clean) and put in
/// [`ARMING`]; then the call; then the bits are cleared and, under the lock
/// again, the blocks still guarded are noted clean. No write is missed: one
/// before the call is in memory before the caller copies (after this); one
/// after it faults, and the fault waits for the bits ([`wait_armed`]), then
/// opens the block, which takes its guarded note, so it is not noted clean
/// and is told as written at the next asking. Nobody else notes it clean,
/// opens it or forgets it while the bits are set.
///
/// A run with views in the runtime's books alone is armed under the lock
/// whole, as before; with `TIDEWALK_ARM_SOFT_OUTSIDE=1` only the blocks
/// those views touch are, and the pieces of the run between them are armed
/// outside it as above, all with one letting go. The books are read under
/// the lock the blocks in them are guarded under, so a view made real is
/// either not taken as soft, or opened after by [`title_memory_made_real`],
/// which takes the lock. A piece made soft meanwhile is refused by the host
/// and armed under the lock again, its books read anew.
fn arm(mut g: GuardsHeld, from: usize, to: usize, let_go: bool, soft: &[(usize, usize)]) -> GuardsHeld {
    use std::sync::atomic::Ordering::SeqCst;
    #[cfg(feature = "diagnostics")]
    use std::sync::atomic::Ordering::Relaxed;
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    // (Views in the runtime's books alone are guarded there, under the lock.)
    // Outside, read again: the lock may have been let go since the caller's `soft`.
    let outside = arm_outside() || arm_soft_outside();
    let fresh = if outside { soft_runs(from * BLOCK, (to - from) * BLOCK) } else { Vec::new() };
    // The pieces of the run armed outside the lock.
    let mut pieces = vec![(from, to)];
    if outside && !fresh.is_empty() && arm_soft_outside() {
        pieces.clear();
        let mut at = from;
        for &(start, bytes) in &fresh {
            let (soft_from, soft_to) = ((start / BLOCK).max(at), (start + bytes).div_ceil(BLOCK).min(to));
            if soft_from >= soft_to {
                continue;
            }
            if soft_from > at {
                pieces.push((at, soft_from));
            }
            #[cfg(feature = "diagnostics")]
            ARMED[2].fetch_add(1, Relaxed);
            protect(&mut g, soft_from, soft_to, &fresh);
            at = soft_to;
        }
        if at < to {
            pieces.push((at, to));
        }
        if pieces.is_empty() {
            if let_go {
                drop(g);
                return guards_timed();
            }
            return g;
        }
    } else if !outside || !fresh.is_empty() {
        #[cfg(feature = "diagnostics")]
        ARMED[2].fetch_add(1, Relaxed);
        protect(&mut g, from, to, if outside { &fresh } else { soft });
        if let_go {
            drop(g);
            return guards_timed();
        }
        return g;
    }
    ARMING_RUNS.fetch_add(1, SeqCst);
    for &(from, to) in &pieces {
        for block in from..to {
            ARMING.set(block);
            // Ahead of the protection (`PROTECTED`).
            PROTECTED.set(block);
        }
        g.protected.insert_all(from..to);
    }
    drop(g);
    let done: Vec<bool> = {
        let _arming = crate::host::parts::Clock::spanned(crate::host::parts::REFRESH_ARM);
        #[cfg(feature = "diagnostics")]
        for &(from, to) in &pieces {
            crate::faultbook::note(crate::faultbook::What::Taken, from, to, 0);
        }
        #[cfg(test)]
        if let Some(hook) = ARM_HOOK.get() {
            hook(false);
        }
        pieces
            .iter()
            .map(|&(from, to)| {
                #[cfg(feature = "diagnostics")]
                let started = std::time::Instant::now();
                let mut old = 0;
                // SAFETY: title view memory; only its protection changes.
                let mut done = unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, PAGE_READONLY, &mut old) } != 0;
                if done && !matches!(old, PAGE_READWRITE | PAGE_READONLY) {
                    // Not for us to guard (as in `protect_here`): as it was.
                    // SAFETY: as above.
                    unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, old, &mut old) };
                    done = false;
                }
                #[cfg(feature = "diagnostics")]
                {
                    tally(5, if done { (to - from) as u64 } else { 0 });
                    tally(8, started.elapsed().as_nanos() as u64);
                }
                done
            })
            .collect()
    };
    for &(from, to) in &pieces {
        for block in from..to {
            ARMING.clear(block);
        }
    }
    ARMING_RUNS.fetch_sub(1, SeqCst);
    #[cfg(test)]
    if let Some(hook) = ARM_HOOK.get() {
        hook(true);
    }
    let mut g = guards_timed();
    // Refused (the run spans views or holes, or is other memory): taken back,
    // and armed under the lock block by block, as before, where still to be.
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (&(from, to), done) in pieces.iter().zip(done) {
        // Opened by a fault since and armed again by another asking: read-only
        // first.
        wait_armed(from, to);
        if done {
            #[cfg(feature = "diagnostics")]
            {
                ARMED[0].fetch_add(1, Relaxed);
                ARMED[1].fetch_add((to - from) as u64, Relaxed);
            }
            // (Not guarded any more: opened by a fault since the call, or forgotten.)
            for block in from..to {
                if g.protected.contains(block) {
                    g.clean.insert(block);
                }
            }
            // shortcut: the other views of the pages are still made read-only under the lock (`protect_alias`), move them out too if they show in its holds.
            // (`TIDEWALK_COVER_LATER=1` makes those calls once the lock is let go, `cover_pending`.)
            cover(&mut g, from, to);
            continue;
        }
        for block in from..to {
            if !g.protected.remove(block) {
                continue;
            }
            PROTECTED.clear(block);
            if g.left_alone(block) {
                continue;
            }
            match runs.last_mut() {
                Some(run) if run.1 == block => run.1 = block + 1,
                _ => runs.push((block, block + 1)),
            }
        }
    }
    for (from, to) in runs {
        #[cfg(feature = "diagnostics")]
        ARMED[2].fetch_add(1, Relaxed);
        // Read under the lock taken again (as `guard`'s).
        protect(&mut g, from, to, &soft_runs(from * BLOCK, (to - from) * BLOCK));
    }
    g
}

/// Views of one page past which its views are not guarded together.
pub(crate) const MANY_VIEWS: usize = 64;

/// Whether all the views of a guarded page are guarded together
/// (`TIDEWALK_VIEW_GUARD`).
fn view_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TIDEWALK_VIEW_GUARD").is_none_or(|v| v != "0"))
}

/// Diagnostics: blocks guarded together with their other views, blocks
/// opened because another view of theirs was written, and blocks opened
/// because a view of theirs was mapped; since the start.
#[cfg(feature = "diagnostics")]
pub(crate) static ALIASES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Of the blocks `[from, to)`, which are read-only by our hand where they
/// can be: every other view of their pages is made read-only too. Where one
/// cannot be (the kernel writes through it now, or the runtime is changing
/// it), a write through it would not be seen: that block is not clean, and
/// told as written at every asking, until it can. Whether all are covered.
fn cover(g: &mut Guards, from: usize, to: usize) -> bool {
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    #[cfg(feature = "diagnostics")]
    IN_COVER.set(true);
    let all = cover_views(g, from, to);
    #[cfg(feature = "diagnostics")]
    {
        IN_COVER.set(false);
        HELD_IN[3].fetch_add(began.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    }
    all
}

/// [`cover`], untimed.
fn cover_views(g: &mut Guards, from: usize, to: usize) -> bool {
    let mut all = true;
    for (page, others) in elsewhere(from * BLOCK, (to - from) * BLOCK) {
        let block = page / BLOCK;
        if !g.protected.contains(block) {
            continue; // not there, or not ours to guard
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        g.alias(block);
        let mut covered = true;
        for other in others {
            covered &= protect_alias(g, other / BLOCK);
        }
        if !covered {
            all = false;
            g.clean.remove(block);
        }
    }
    all
}

/// Makes `block` read-only: another view of a page a copy is about to take
/// through its own, so that a write through this one faults too. It is not
/// noted clean: the copies of title memory at this view have not taken the
/// page ([`guard`] tells such a block as written, then notes it clean).
/// One that is clean stays so: had the page been written since its copies
/// took it, [`open`] would have opened it. Whether it is read-only now.
fn protect_alias(g: &mut Guards, block: usize) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    g.alias(block);
    // Noted guarded ahead of its protection call: read-only only after it.
    wait_armed(block, block + 1);
    // (After its `ALIASED` bit: a fault that did not see that one is seen
    // here.) Being opened: writable, whatever the notes say.
    if OPENING.any(block, block + 1) {
        return false;
    }
    if g.protected.contains(block) {
        return true;
    }
    if g.left_alone(block) {
        return false;
    }
    // A view in the runtime's books alone ([`use_soft_views`]): nothing
    // writes through it before a fault makes it a mapping of the host's,
    // which opens it and every other view of its page
    // ([`title_memory_made_real`]). Guarded in the books, with no call to
    // the host, which has a placeholder there and would refuse: then the
    // view guarded with it was never clean and copied again at every asking
    // (run xw-lazy, `TIDEWALK_LAZY_VIEWS=1`: 2.4 to 3.4 GB of copies a frame,
    // 2 fps).
    if soft_block(block) {
        PROTECTED.set(block);
        g.protected.insert(block);
        g.soft.insert(block);
        SOFT_GUARDS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    if g.rests(block, rest()) {
        return false;
    }
    // Ahead of the protection.
    PROTECTED.set(block);
    if cover_later() {
        // Noted guarded now, read-only once this thread lets the lock go
        // ([`cover_pending`] says why nothing is missed).
        LATER.with_borrow_mut(|later| {
            if later.is_empty() {
                ARMING_RUNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            later.push(block);
        });
        ARMING.set(block);
        g.protected.insert(block);
        return true;
    }
    let mut old = 0;
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // SAFETY: title view memory; only its protection changes.
    let done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READONLY, &mut old) } != 0;
    #[cfg(feature = "diagnostics")]
    {
        tally(5, 1);
        tally(8, started.elapsed().as_nanos() as u64);
        protected_held(1, started.elapsed().as_nanos() as u64);
    }
    if done && matches!(old, PAGE_READWRITE | PAGE_READONLY) {
        g.protected.insert(block);
        #[cfg(feature = "diagnostics")]
        crate::faultbook::note(crate::faultbook::What::Alias, block, 0, 0);
        return true;
    }
    if done {
        // Not for us to guard: as it was.
        // SAFETY: as above.
        unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
    }
    PROTECTED.clear(block);
    false
}

/// [`protect`] for one range, without the other views of its pages.
fn protect_here(g: &mut Guards, from: usize, to: usize, soft: &[(usize, usize)]) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let set = |from: usize, to: usize| {
        let mut old = 0;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        // SAFETY: title view memory; only its protection changes.
        let mut done = unsafe {
            VirtualProtect(
                (from * BLOCK) as *const _,
                (to - from) * BLOCK,
                PAGE_READONLY,
                &mut old,
            ) != 0
        };
        if done && !matches!(old, PAGE_READWRITE | PAGE_READONLY) {
            // What is there is not for us to guard (code, or memory the
            // title protects itself): as it was.
            // SAFETY: as above.
            unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, old, &mut old) };
            done = false;
        }
        #[cfg(feature = "diagnostics")]
        {
            tally(5, (to - from) as u64);
            tally(8, started.elapsed().as_nanos() as u64);
            protected_held(1, started.elapsed().as_nanos() as u64);
        }
        done
    };
    let note = |g: &mut Guards, from: usize, to: usize| {
        g.protected.insert_all(from..to);
        g.clean.insert_all(from..to);
    };
    // Ahead of the protection (`PROTECTED`).
    (from..to).for_each(|block| PROTECTED.set(block));
    // Views in the runtime's books alone ([`use_soft_views`]) are guarded
    // there: the host has a placeholder at their addresses, would refuse,
    // and the block would count as not there. Nothing writes through one
    // before a fault makes it real, which opens it
    // ([`title_memory_made_real`]).
    let any_soft = soft.iter().any(|&(at, n)| at < to * BLOCK && at + n > from * BLOCK);
    let in_books = |block: usize| soft.iter().any(|&(at, n)| at <= block * BLOCK && (block + 1) * BLOCK <= at + n);
    if !any_soft && set(from, to) {
        note(g, from, to);
        return;
    }
    let mut uncommitted_until = from;
    for block in from..to {
        if in_books(block) {
            note(g, block, block + 1);
            g.soft.insert(block);
            SOFT_GUARDS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            continue;
        }
        // (Not one question a block of a region that is not there.)
        if block >= uncommitted_until && set(block, block + 1) {
            note(g, block, block + 1);
            continue;
        }
        PROTECTED.clear(block);
        if block >= uncommitted_until {
            uncommitted_until = uncommitted_end(block);
            #[cfg(feature = "diagnostics")]
            tally(9, 1);
        }
        if block < uncommitted_until {
            g.absent.insert(block);
            if known_holes() && placeholder(block) {
                g.held.insert(block);
            }
        }
    }
}

/// The end (exclusive) of the whole uncommitted blocks starting at `block`.
fn uncommitted_end(block: usize) -> usize {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery((block * BLOCK) as *const _, &mut info, size_of_val(&info)) };
    if n != 0 && matches!(info.State, MEM_RESERVE | MEM_FREE) {
        (info.BaseAddress as usize).saturating_add(info.RegionSize) / BLOCK
    } else {
        block
    }
}

/// Gives write access back to the guarded blocks of `[start, end)` and
/// notes them written; how many there were. The same physical pages at
/// every other view of them are written by that too (the write that faulted,
/// or is ours, `crate::host::copy_mapped`, goes through one view): they are
/// clean no longer, whether they are opened as well ([`open_one_view`]) or
/// not.
fn open(g: &mut Guards, start: usize, end: usize) -> usize {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    if first >= last {
        return 0;
    }
    let mut blocks: Vec<usize> = g.protected.range(first..last).collect();
    let here = blocks.len();
    let aliased: Vec<usize> = g.aliased.range(first..last).collect();
    if !aliased.is_empty() {
        let one = open_one_view();
        for block in aliased {
            g.unalias(block);
            for other in crate::inplace::pages_of(block * BLOCK) {
                let other = other / BLOCK;
                if one {
                    // Before the first can be written.
                    g.clean.remove(other);
                    PUBLISHED.clear(other);
                    continue;
                }
                g.unalias(other);
                if !(first..last).contains(&other) && g.protected.contains(other) {
                    blocks.push(other);
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[1].fetch_add((blocks.len() - here) as u64, std::sync::atomic::Ordering::Relaxed);
    }
    unguard(g, &blocks);
    here
}

/// Gives write access back to `blocks`, guarded ones.
fn unguard(g: &mut Guards, blocks: &[usize]) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // Their protection call done first: opened before it, one would stay
    // read-only with no note of ours.
    for &block in blocks {
        wait_armed(block, block + 1);
    }
    // All of them before the first can be written: a write through one is a
    // write of the others' bytes.
    let mut need_vp: Vec<usize> = Vec::new();
    for &block in blocks {
        g.protected.remove(block);
        g.clean.remove(block);
        PUBLISHED.clear(block);
        if g.soft.remove(block) {
            // Guarded in the books alone (`SoftViews`): no host protection to
            // restore, and calling `VirtualProtect` on a placeholder fails.
            PROTECTED.clear(block);
        } else {
            need_vp.push(block);
        }
    }
    for block in need_vp {
        let mut old = 0;
        // SAFETY: a block we made read-only.
        unsafe {
            if VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READWRITE, &mut old) != 0
                && !matches!(old, PAGE_READONLY | PAGE_READWRITE)
            {
                // Not what we left there: the address is other memory's
                // (code's, say), which keeps its protection.
                VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old);
            }
        }
        PROTECTED.clear(block);
    }
    #[cfg(feature = "diagnostics")]
    if !blocks.is_empty() {
        tally(8, started.elapsed().as_nanos() as u64);
        protected_held(blocks.len() as u64, started.elapsed().as_nanos() as u64);
    }
}

/// Before our own write into title memory `[at, at + len)` through the
/// kernel (which does not fault into our handler): opens its guarded blocks.
/// The runtime calls it (as `kernel_will_write`) before the title's kernel
/// reads into its own memory.
pub fn writing(at: usize, len: usize) {
    // Not into pages the probe made no-access: a kernel write would fail.
    #[cfg(feature = "diagnostics")]
    crate::probe::disarm(at, len);
    // (Opened just now: not made read-only again for [`COLD_AFTER`] frames.)
    cold_open_range(at, len);
    // The length is the title's (`fread`'s size times count, saturated).
    let last = at.saturating_add(len).div_ceil(BLOCK);
    if !light() || PROTECTED.any(at / BLOCK, last) {
        let mut g = guards_timed();
        let opened = open(&mut g, at, at.saturating_add(len));
        #[cfg(feature = "diagnostics")]
        {
            tally(6, opened as u64);
            crate::faultbook::note(crate::faultbook::What::Ours, at / BLOCK, last, opened as u64);
        }
        let _ = opened;
    }
    // A placed texture there changes with no descriptor written.
    crate::descriptor::host::remapped(at, len);
}

/// DirectStorage has finished writing bytes into `[at, at + len)` (either
/// through its own view of physical pages when `all_views` is true, or after
/// a plain-address write completed when `all_views` is false). Unlike
/// [`writing`], the title's view does not need to be made writable via
/// `VirtualProtect` under `GUARDS`: setting [`BESIDE`] and clearing
/// [`PUBLISHED`] keeps existing guards (both host `PAGE_READONLY` and
/// `SoftViews`) intact so the next refresh reports only the written blocks
/// without tearing down and re-arming protections.
pub fn stream_written(at: usize, len: usize, all_views: bool) {
    if len == 0 {
        return;
    }
    if !light() {
        writing(at, len);
        return;
    }
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    for block in first..last {
        BESIDE.set(block);
        PUBLISHED.clear(block);
        if !all_views {
            for other in crate::inplace::pages_of(block * BLOCK) {
                let b = other / BLOCK;
                BESIDE.set(b);
                PUBLISHED.clear(b);
            }
        }
    }
    // A placed texture there changes with no descriptor written.
    crate::descriptor::host::remapped(at, len);
}

/// The kernel writes title memory `[at, at + len)` until what this returns
/// is dropped ([`kernel_writing`]).
pub struct KernelWrite(usize, usize);

/// The runtime is about to have the kernel write title memory
/// `[at, at + len)` (a file read): its guarded blocks are opened, as by
/// [`writing`], and no refresh guards them again before what this returns is
/// dropped, at the end of that call. One that did would make the kernel's
/// write fail (the kernel does not fault into our handler): a read cut
/// short, which the title takes for what the file holds.
pub fn kernel_writing(at: usize, len: usize) -> KernelWrite {
    // The kernel's write does not fault into the handler.
    #[cfg(feature = "diagnostics")]
    crate::probe::disarm(at, len);
    // (Counted before the chunks are opened: none is armed until it is dropped.)
    KERNEL_WRITES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    cold_open_range(at, len);
    materialize(at, len);
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    {
        let mut g = guards_timed();
        open(&mut g, at, at.saturating_add(len));
        if len != 0 {
            // Nothing known of them stands while they are left alone.
            let absent: Vec<usize> = g.absent.range(first..last).collect();
            for block in absent {
                g.absent.remove(block);
                if g.held.remove(block) {
                    PUBLISHED.clear(block);
                }
            }
            g.kernel.push((first, last));
        }
    }
    crate::descriptor::host::remapped(at, len);
    KernelWrite(first, if len == 0 { first } else { last })
}

impl Drop for KernelWrite {
    fn drop(&mut self) {
        KERNEL_WRITES.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        if self.0 == self.1 {
            return;
        }
        let mut g = guards();
        if let Some(i) = g.kernel.iter().position(|&r| r == (self.0, self.1)) {
            g.kernel.swap_remove(i);
        }
    }
}

/// What `TIDEWALK_PAGE_WRITES` asks to be done with a write the guards do
/// not see once its bytes are there ([`title_memory_written`]), as bits:
/// 1, the guarded blocks under it are opened and count as written (host
/// copies of buffers and textures read through tables take them again);
/// 2, the placed textures picked by index that lie under it are due again;
/// 4, both also for reads to plain addresses when they have finished.
/// Unset or `guards`: bit 1 alone. `0`: nothing, counted only (the default
/// until run 199). `1`: bits 1 and 2. `slots`: bit 2 alone. `all`:
/// everything.
/// (Bit 1 by default: in every run 10,000 to 50,000 guarded blocks of host
/// copies lay under such writes and kept the bytes from before; runs 197
/// and 198 opened them, 9,766 and 10,796 blocks, with nothing worse for
/// it. Bit 2 makes texture slots due and is the one that flooded the
/// queue in an earlier form: still asked for by name.)
pub(crate) fn page_writes() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("TIDEWALK_PAGE_WRITES").as_deref().map(str::trim) {
        Ok("0") => 0,
        Ok("1") => 3,
        Ok("slots") => 2,
        Ok("all") => 7,
        _ => 1,
    })
}

/// Since the start: writes into physical pages through the runtime's own
/// views that landed at addresses the title has mapped (one for each run
/// of addresses); their bytes; guarded blocks that lay under them (host
/// copies that would otherwise keep the bytes from before); reads to
/// plain addresses that finished.
pub(crate) static WRITTEN: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The bytes of a write the guards do not see are there: title memory
/// `[at, at + len)`. `pages`: DirectStorage wrote them into physical pages
/// through a view of the runtime's own, and this is an address where the
/// title has those pages mapped (no title address faulted, nothing was
/// mapped or unmapped; the shortcut this file's header names). Otherwise a
/// read to a plain address has finished, of which [`writing`] was told
/// before it began.
///
/// Upstream's c75fdba does the same for its trackers (its `Writing` marks
/// the pages once more when dropped; page destinations are reported at
/// each address showing them). Here it is counted always and acted on as
/// [`page_writes`] says. Called without the runtime's page-table lock;
/// takes the guards' lock, then, alone, the lock of the ranges kept for
/// the texture pass.
pub fn title_memory_written(at: usize, len: usize, pages: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    if len == 0 {
        return;
    }
    let mode = page_writes();
    let end = at.saturating_add(len);
    if pages {
        WRITTEN[0].fetch_add(1, Relaxed);
        WRITTEN[1].fetch_add(len as u64, Relaxed);
    } else {
        WRITTEN[3].fetch_add(1, Relaxed);
        if mode & 4 == 0 {
            return;
        }
    }
    {
        let mut g = guards();
        let guarded = g.protected.range(at / BLOCK..end.div_ceil(BLOCK)).count() as u64;
        if pages {
            WRITTEN[2].fetch_add(guarded, Relaxed);
        }
        if mode & 1 != 0 && guarded != 0 {
            open(&mut g, at, end);
        }
    }
    // A placed texture there changed with no descriptor written.
    crate::descriptor::host::page_written(at, len);
}

/// The runtime mapped a view of the physical bytes `[offset, offset + len)`
/// of `section` (`crate::inplace::title_memory_view`): the view is
/// writable, so the same bytes guarded at another view must be checked
/// again - and are, the pages noted written, which also has the next check
/// guard the new view ([`cover`]).
pub(crate) fn views_mapped(section: usize, offset: u64, len: usize) {
    if !view_guard() {
        return;
    }
    let ranges = crate::inplace::views_of_section(section, offset, len);
    // (A block is noted in `PROTECTED` ahead of the look at its page's views
    // that did not find this one yet.)
    if !ranges.iter().any(|&(at, n)| PROTECTED.any(at / BLOCK, (at + n).div_ceil(BLOCK))) {
        return;
    }
    // All of them, once one is guarded: another may have been made clean
    // since that look, relying on those that are opened here. And all
    // together: none may be writable while another is clean (who asks about
    // that one by its bits takes no lock).
    let mut g = guards();
    let blocks: Vec<usize> =
        ranges.iter().flat_map(|&(at, n)| g.protected.range(at / BLOCK..(at + n).div_ceil(BLOCK)).collect::<Vec<_>>()).collect();
    #[cfg(feature = "diagnostics")]
    ALIASES[2].fetch_add(blocks.len() as u64, std::sync::atomic::Ordering::Relaxed);
    unguard(&mut g, &blocks);
}

/// The runtime is about to unmap a view of which it maps a part again at
/// once ([`title_memory_unmapping`] of all of it comes next): the title's
/// threads may write through that part before we are told of it
/// ([`views_mapped`]). What is guarded of its pages at other views is opened,
/// and not guarded again before the change is done ([`Remapping`]).
pub fn title_memory_splitting(at: usize, len: usize) {
    let others: Vec<usize> = elsewhere(at, len).into_iter().flat_map(|(_, others)| others).collect();
    if others.is_empty() {
        return;
    }
    let mut g = guards();
    // (The view itself too: the part that stays is read-only until then. And
    // all of them told as written before the first is writable.)
    for &other in &others {
        g.clean.remove(other / BLOCK);
        PUBLISHED.clear(other / BLOCK);
    }
    open(&mut g, at, at.saturating_add(len));
    for other in others {
        open(&mut g, other, other + BLOCK);
        if CHANGING.get().0 {
            CHANGING.set((true, true));
            g.changing.push((other / BLOCK, other / BLOCK + 1));
        }
    }
}

/// Held shared by a read of title memory in place, and alone by the runtime
/// while it changes what title memory shows.
///
/// The runtime does not change a mapping in one step. To unmap one page of
/// a view it unmaps the whole view and maps what stays again
/// (`xmem.rs` `unmap`), and a view it maps is a reservation until the next
/// call commits it (`map`, then `commit`). For that moment pages the title
/// never gave up are "reserved, never committed", and a thread reading
/// them in place takes an access violation: run 71 in `Layout::detile`,
/// run 74 in the hash before it, both under `Staging::refresh_now`, which
/// had asked whether the texture was all mapped and been told yes. Asking
/// cannot help; not changing the mapping while such a read is under way
/// does.
static MAPPING: std::sync::RwLock<()> = std::sync::RwLock::new(());

// (A module of this file's: `rangelock.rs` beside it.)
#[path = "rangelock.rs"]
pub(crate) mod rangelock;

/// The same, by range (`TIDEWALK_RANGE_LOCK=1`): a read waits only for a
/// change of mapping whose pages meet its own, and a change only for reads
/// that meet it. While a place streams in the runtime remaps title memory
/// most of the time, and with [`MAPPING`] every texture refresh waited
/// behind every remap and every remap behind the longest refresh (measured
/// in CREDITS.md#p99, `docs/perf-transitions.md` there: up to 550 ms a frame
/// summed over threads at scene changes). Changes still come one at a time.
///
/// A change takes both [`MAPPING`] and this, so a read of either kind is
/// kept out whatever the switch says; a read takes the one the switch says.
static RANGES: rangelock::RangeLock = rangelock::RangeLock::new();

/// `TIDEWALK_RANGE_LOCK=1`: reads of title memory in place hold only their
/// range ([`RANGES`]); off by default, every read holds [`MAPPING`].
pub(crate) fn range_lock() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    // 0 not asked yet, 1 off, 2 on.
    match RANGE_LOCK.load(Relaxed) {
        0 => {
            let on = std::env::var_os("TIDEWALK_RANGE_LOCK").is_some_and(|v| v == "1");
            // Only the first answer stands: a `set_range_lock` that came in
            // while the variable was read is not put back (#2420).
            match RANGE_LOCK.compare_exchange(0, if on { 2 } else { 1 }, Relaxed, Relaxed) {
                Ok(_) => on,
                Err(set) => set == 2,
            }
        }
        v => v == 2,
    }
}

static RANGE_LOCK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// [`range_lock`], for the runtime: whether a change of mapping may name
/// the ranges it changes ([`title_memory_remapping_of`]) to some use.
pub fn title_memory_by_range() -> bool {
    range_lock()
}

/// Turns [`range_lock`] on or off from here on (tests of other crates). Safe
/// at any time: a change keeps reads of both kinds out.
#[doc(hidden)]
pub fn set_range_lock(on: bool) {
    RANGE_LOCK.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
}

/// What the runtime holds while it changes what title memory shows
/// ([`title_memory_remapping`]). (Fields drop after `drop`, in order: the
/// count of changes is even again before any read begins.)
pub struct Remapping(
    #[allow(dead_code)] std::sync::RwLockWriteGuard<'static, ()>,
    #[allow(dead_code)] rangelock::RangeWrite<'static>,
);

impl Drop for Remapping {
    fn drop(&mut self) {
        // The change is done: what is there now may be guarded.
        if CHANGING.replace((false, false)).1 {
            guards().changing.clear();
        }
        CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// How often the runtime began or ended a change of what title memory
/// shows: odd while one is under way.
static CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    /// This thread holds [`Remapping`]; and put blocks in
    /// [`Guards::changing`].
    static CHANGING: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

/// For [`again_after_change`]: to be asked before what may fail.
pub(crate) fn changes() -> u64 {
    CHANGES.load(std::sync::atomic::Ordering::SeqCst)
}

/// `f` failed to read or write title memory, at some time since [`changes`]
/// said `since`. If the runtime changed a mapping in that time, the pages
/// may have been away for that moment only ([`MAPPING`]): again, when the
/// change is done. Whether `f` did it.
pub(crate) fn again_after_change(since: u64, mut f: impl FnMut() -> bool) -> bool {
    let mut since = since;
    for _ in 0..4 {
        let now = change_done();
        if now == since {
            return false;
        }
        since = now;
        if f() {
            return true;
        }
    }
    false
}

/// Returns when the change of a mapping that is under way, if one is, is
/// over (or has been going on for 2 ms): pages it took away for its moment
/// are back. Another may have begun.
pub(crate) fn change_over() {
    let now = changes();
    if now.is_multiple_of(2) {
        return;
    }
    let started = std::time::Instant::now();
    while changes() == now && started.elapsed().as_millis() < 2 {
        for _ in 0..50 {
            std::hint::spin_loop();
        }
    }
}

/// [`changes`], when no change is under way (or one has been for a second).
fn change_done() -> u64 {
    let mut tries = 0;
    let mut started = None;
    loop {
        let now = changes();
        if now.is_multiple_of(2) {
            return now;
        }
        tries += 1;
        if tries < 100 {
            std::hint::spin_loop();
            continue;
        }
        if started.get_or_insert_with(std::time::Instant::now).elapsed().as_secs() >= 1 {
            return now;
        }
        // SAFETY: gives the processor to another thread.
        unsafe { windows_sys::Win32::System::Threading::Sleep(u32::from(tries > 200)) };
    }
}

/// Faults of title threads that met a change of mapping and went on after
/// it ([`came_back`]).
static MET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A title thread's access to `at` (`write`: a write) faulted. Whether it
/// can be made now: if a change of mapping is under way, after it.
///
/// The console changes one page's mapping and no other's. Here the rest of
/// a view is unmapped and mapped again ([`MAPPING`]), and a title thread that
/// uses a page of it just then, which the title never gave up, faulted
/// ("reserved, never committed", or read-only for the moment between our
/// forgetting a guarded block and its unmapping). It waits here instead.
/// Memory that is not there with no change under way is not waited for.
fn came_back(at: usize, write: bool) -> bool {
    let there = || {
        if !write {
            return readable_view(at);
        }
        // (A refresh may have guarded the page that came back.)
        open(&mut guards(), at, at + 1) != 0 || writable(at)
    };
    let before = changes();
    if there() || again_after_change(before, there) {
        MET.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    false
}

/// Whether `at` is in a committed page of a view that can be read.
fn readable_view(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_READONLY, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0
        && info.State == MEM_COMMIT
        && info.Type == MEM_MAPPED
        && matches!(info.Protect, PAGE_READONLY | PAGE_READWRITE)
}

/// Title memory that could not be written with what was to go there (what a
/// shader wrote, a title's copy): counted, and said at the 1st, 2nd, 4th, 8th
/// and so on. A page the title unmapped loses nothing by it; a page that is
/// there does.
pub(crate) fn lost(what: &'static str, at: usize, len: usize) {
    static LOST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = LOST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        let there = writable(at);
        tracing::warn!(n, what, at = format_args!("{at:#x}"), len, there, "title memory not written");
    }
}


/// The runtime is about to map, unmap or move physical pages of title
/// memory: until what it returns is dropped, no read of title memory in
/// place is under way and none begins ([`title_memory_reading`]). Taken
/// around the whole change, the unmapping and the mapping again.
pub fn title_memory_remapping() -> Remapping {
    title_memory_remapping_of(&[rangelock::ALL])
}

/// [`title_memory_remapping`] of the runtime's change of `ranges` (`(at,
/// len)`) alone: every page the change takes away for its moment, views it
/// unmaps and maps again in part included. With `TIDEWALK_RANGE_LOCK=1` only
/// reads that meet them wait.
pub fn title_memory_remapping_of(ranges: &[(usize, usize)]) -> Remapping {
    // For the title's own threads ([`came_back`]).
    install();
    let met = MET.load(std::sync::atomic::Ordering::Relaxed);
    if met != 0 {
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if met >= 2 * SAID.load(std::sync::atomic::Ordering::Relaxed) {
            SAID.store(met, std::sync::atomic::Ordering::Relaxed);
            tracing::info!(met, "accesses of title threads that waited for a change of mapping");
        }
    }
    let changing = MAPPING.write().unwrap_or_else(|e| e.into_inner());
    let ranges: Vec<rangelock::Range> = ranges.iter().map(|&(at, len)| rangelock::range(at, len)).collect();
    let alone = RANGES.write(&ranges);
    CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    CHANGING.set((true, false));
    Remapping(changing, alone)
}

/// What a read of title memory in place holds ([`title_memory_reading`]).
pub struct Reading(#[allow(dead_code)] Held);

enum Held {
    All(#[allow(dead_code)] std::sync::RwLockReadGuard<'static, ()>),
    Range(#[allow(dead_code)] rangelock::RangeRead<'static>),
}

/// For reading title memory in place: until what it returns is dropped,
/// the runtime changes no mapping, so memory found mapped stays mapped.
/// Not to be taken twice by one thread, nor held across anything that
/// maps title memory.
pub fn title_memory_reading() -> Reading {
    if range_lock() {
        return Reading(Held::Range(RANGES.read(rangelock::ALL)));
    }
    Reading(Held::All(MAPPING.read().unwrap_or_else(|e| e.into_inner())))
}

/// [`title_memory_reading`] for a read of `[at, at + len)` alone: with
/// `TIDEWALK_RANGE_LOCK=1` the runtime may change mappings elsewhere
/// meanwhile, so nothing outside the range may be read in place under it.
pub fn title_memory_reading_of(at: usize, len: usize) -> Reading {
    if range_lock() {
        return Reading(Held::Range(RANGES.read(rangelock::range(at, len))));
    }
    title_memory_reading()
}

/// [`title_memory_reading`] if it can be had at once: `None` while the
/// runtime changes a mapping (or waits to), for a caller that has another
/// way to read and would rather not wait.
pub fn title_memory_reading_now() -> Option<Reading> {
    if range_lock() {
        return RANGES.try_read(rangelock::ALL).map(|r| Reading(Held::Range(r)));
    }
    match MAPPING.try_read() {
        Ok(guard) => Some(Reading(Held::All(guard))),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(Reading(Held::All(e.into_inner()))),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// [`title_memory_reading_now`] of `[at, at + len)` alone, as
/// [`title_memory_reading_of`].
pub fn title_memory_reading_of_now(at: usize, len: usize) -> Option<Reading> {
    if range_lock() {
        return RANGES.try_read(rangelock::range(at, len)).map(|r| Reading(Held::Range(r)));
    }
    title_memory_reading_now()
}

/// The runtime mapped title memory `[at, at + len)`: what it shows is new,
/// so it is no longer guarded (nor known unmapped), and read-write.
///
/// The view is there before we are told of it, and a copy's refresh on
/// another thread may have guarded its blocks in between (it finds blocks
/// it knew absent committed, and holds [`GUARDS`], which we wait for).
/// Forgetting such a block and leaving it read-only would make the title's
/// next write to it an access violation nobody takes (`on_write` finds it
/// neither guarded nor writable) and a kernel read into it fail, so the
/// write access is given back.
pub fn title_memory_remapped(at: usize, len: usize) {
    forget_asked(at, len.max(1));
    crate::texback::remapped(at, len);
    open(&mut title_memory_changed(at, len), at, at.saturating_add(len));
}

/// Runs `f`, in which this thread changes many mappings of title memory
/// with [`Remapping`] held throughout (the runtime's page-mapping copies,
/// `TIDEWALK_MAP_ONCE=1`): what [`title_memory_remapped`] and
/// [`title_memory_unmapping`] note for the texture pass is recorded at its
/// end at once (`crate::descriptor::host::remapped_gathered`). Everything
/// else they do is done at once, as without it.
pub fn title_memory_notes_gathered<R>(f: impl FnOnce() -> R) -> R {
    crate::descriptor::host::remapped_gathered(f)
}

/// The runtime is about to unmap title memory `[at, at + len)`: it is
/// nothing of ours any more. Its protection goes with it. Until the change
/// is done ([`Remapping`]) no refresh guards what is there: one that did
/// before the unmapping would leave the address guarded, clean and known by
/// its bits ([`PUBLISHED`]) with no view behind it.
pub fn title_memory_unmapping(at: usize, len: usize) {
    forget_asked(at, len.max(1));
    cold_open_range(at, len);
    crate::texback::remapped(at, len);
    #[cfg(windows)]
    crate::hwrt::title_memory_freed(at, len);
    let mut g = title_memory_changed(at, len);
    if CHANGING.get().0 && len != 0 {
        CHANGING.set((true, true));
        let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
        match g.changing.last_mut() {
            Some(before) if before.1 == first => before.1 = last,
            _ => g.changing.push((first, last)),
        }
    }
    let blocks: Vec<usize> = g.protected.range(at / BLOCK..at.saturating_add(len).div_ceil(BLOCK)).collect();
    for block in blocks {
        g.protected.remove(block);
        g.clean.remove(block);
        g.soft.remove(block);
        PUBLISHED.clear(block);
        PROTECTED.clear(block);
    }
}

/// The title is about to free or decommit memory of its own,
/// `[at, at + len)`, or with no length the whole allocation at `at`: what
/// was noted of its blocks (guarded, clean, absent) would be taken for true
/// of the next memory at the address.
pub fn title_memory_freed(at: usize, len: usize) {
    // (No length: the allocation's end is not known here, all of it goes.)
    forget_asked(at, len);
    if ANY_COLD.load(std::sync::atomic::Ordering::Acquire) {
        cold_open_range(at, if len != 0 { len } else { allocation_end(at, at).saturating_sub(at) });
    }
    let ro_len = if len != 0 {
        len
    } else if crate::shadow::has_gpu_readonly_from(at) {
        allocation_end(at, at).saturating_sub(at)
    } else {
        0
    };
    crate::shadow::write_combined_freed(at, len);
    alloc_given_up(at, len);
    // Not the probe's any more: the address may be other memory's next.
    #[cfg(feature = "diagnostics")]
    if crate::probe::any() {
        crate::probe::forget(at, if len != 0 { len } else { allocation_end(at, at).saturating_sub(at) });
    }
    crate::shadow::protection_freed(at, len);
    crate::shadow::gpu_readonly_freed(at, ro_len);
    // What is in place there (`crate::inplace`) is let go as well: the
    // tables forgot it only when the runtime mapped other pages, so after a
    // free a heap opened on the old memory still answered for the address.
    // (Its heap goes when the last list and slot that hold it do; until
    // then the title's call fails, as it did.)
    if crate::inplace::holds_any() {
        let bytes = if len != 0 { len } else { allocation_end(at, at).saturating_sub(at) };
        if bytes != 0 {
            crate::inplace::title_memory_freeing(at, bytes);
        }
    }
    placeholders_freed(at, len);
    let mut g = guards();
    let first = at / BLOCK;
    let noted = [g.protected.range(first..).next(), g.absent.range(first..).next(), g.foreign.range(first..).next().copied()];
    let Some(noted) = noted.into_iter().flatten().min() else {
        return;
    };
    let end = if len != 0 {
        at.saturating_add(len).div_ceil(BLOCK)
    } else {
        allocation_end(at, noted * BLOCK).div_ceil(BLOCK)
    };
    if noted >= end {
        return;
    }
    let absent: Vec<usize> = g.absent.range(first..end).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            PUBLISHED.clear(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(first..end).copied().collect();
    for block in foreign {
        g.foreign.remove(&block);
    }
    // (Memory that is still a view is not freed by that call, which fails:
    // it must not stay read-only.)
    open(&mut g, at, end * BLOCK);
}

/// The end of the allocation at `at`, if `inside` lies in it; else `at`.
fn allocation_end(at: usize, inside: usize) -> usize {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let ask = |address: usize| {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) };
        (n != 0 && info.AllocationBase as usize == at)
            .then(|| (info.BaseAddress as usize).saturating_add(info.RegionSize))
    };
    let mut end = at;
    let mut next = ask(inside.max(at));
    while let Some(to) = next {
        end = to;
        next = ask(to);
    }
    end
}

/// Tells what keeps track of what title memory shows; the guards, with no
/// block of the range known unmapped.
#[track_caller]
fn title_memory_changed(at: usize, len: usize) -> GuardsHeld {
    // A placed texture there arrives, goes or changes with no descriptor
    // written.
    crate::descriptor::host::remapped(at, len);
    // The views the runtime told us of there are no longer what it shows.
    crate::inplace::views_gone(at, len);
    // And nothing stays in place over it.
    crate::inplace::title_memory_freeing(at, len);
    let mut g = guards();
    let range = at / BLOCK..at.saturating_add(len).div_ceil(BLOCK);
    // A protection call under way there ends before its notes are forgotten.
    wait_armed(range.start, range.end);
    // Nothing of the range is known any more: told as written at the next
    // asking anyway. (A bit left would keep a hole mapped there from being
    // known by its bits.)
    BESIDE.clear_all(range.start, range.end);
    let absent: Vec<usize> = g.absent.range(range.clone()).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            PUBLISHED.clear(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(range.clone()).copied().collect();
    for block in foreign {
        g.foreign.remove(&block);
    }
    let aliased: Vec<usize> = g.aliased.range(range.clone()).collect();
    for block in aliased {
        g.unalias(block);
    }
    // What the title wrote again and again there was another page ([`hot`]).
    if hot().is_some() || cfg!(test) {
        g.opened.retain(|block, (_, hot)| hot.is_zero() || !range.contains(block));
    }
    g
}

/// The runtime's way to make title memory it mapped only in its books
/// real (`xmem`, `TIDEWALK_LAZY_VIEWS=1`): `(address, bytes)` makes every
/// such view that overlaps the range a mapping of the host's, and says
/// whether there was one (and all of them could be made).
static LAZY_VIEWS: std::sync::OnceLock<fn(usize, usize) -> bool> = std::sync::OnceLock::new();

/// The runtime maps title memory lazily: views it tells of (as mapped, by
/// [`title_memory_remapped`] and `title_memory_view`) may be no mapping of
/// the host's until something touches them. `materialize` makes them one.
pub fn use_lazy_views(materialize: fn(usize, usize) -> bool) {
    let _ = LAZY_VIEWS.set(materialize);
}

/// Makes title memory `[at, at + len)` that the runtime mapped lazily a
/// mapping of the host's ([`use_lazy_views`]); whether any of it was lazy.
/// Called before every touch of title memory the fault handler below does
/// not see: reads and writes through the kernel, protection changes, and
/// questions to Windows about the pages. (A fault in title memory, the
/// title's or ours, comes to [`install`]'s handler, which asks first.)
pub(crate) fn materialize(at: usize, len: usize) -> bool {
    match soft() {
        Some(soft) => (soft.materialize)(at, len.max(1)),
        None => LAZY_VIEWS.get().is_some_and(|f| f(at, len.max(1))),
    }
}

/// What the runtime gives for the views it keeps in its books alone
/// (`xmem`, `TIDEWALK_SOFT_VIEWS`): title memory it tells of as mapped
/// ([`title_memory_remapped`], `title_memory_view`) where the host has a
/// placeholder and no view, until the title's CPU touches it.
///
/// With these the GPU side leaves such a view as it is where it can: it
/// reads its bytes from the pages ([`SoftViews::read`], `crate::host`'s
/// reads; a texture all or partly in such views is read through a copy),
/// takes it for committed (`crate::texture::committed`) and guards it in
/// the books ([`protect_here`], [`protect_alias`]: no protection change, no
/// question to the host). Whatever else touches one makes it a mapping of
/// the host's first: a fault, the title's or ours (the handler below), and
/// what that handler does not see ([`materialize`]: our writes through the
/// kernel, the kernel's writes the runtime announces).
pub struct SoftViews {
    /// `(address, bytes)`: makes every such view that overlaps the range a
    /// mapping of the host's; whether there was one and all could be made.
    pub materialize: fn(usize, usize) -> bool,
    /// The same for an access that faulted: `(address, the code's address)`.
    pub fault: fn(usize, usize) -> bool,
    /// `(address, to, bytes)`: if such a view holds `address`, copies its
    /// bytes from there on to `to`, to the view's end at most, and says
    /// `(true, bytes copied)`; else `(false, n)`: the next `n` bytes (up to
    /// `bytes`) are in no such view, and are read as other memory is.
    pub read: fn(usize, *mut u8, usize) -> (bool, usize),
    /// `(address, bytes)`: the parts of the range such views show, in
    /// order, those that touch as one: `(address, bytes)`.
    pub runs: fn(usize, usize) -> Vec<(usize, usize)>,
}

static SOFT_VIEWS: std::sync::OnceLock<SoftViews> = std::sync::OnceLock::new();

/// The runtime keeps views in its books alone ([`SoftViews`]).
pub fn use_soft_views(hooks: SoftViews) {
    let _ = SOFT_VIEWS.set(hooks);
}

pub(crate) fn soft() -> Option<&'static SoftViews> {
    SOFT_VIEWS.get()
}

/// The parts of `[at, at + len)` that views in the runtime's books alone
/// show ([`SoftViews::runs`]); none without such views.
pub(crate) fn soft_runs(at: usize, len: usize) -> Vec<(usize, usize)> {
    match soft() {
        Some(soft) if len != 0 => (soft.runs)(at, len),
        _ => Vec::new(),
    }
}

/// Whether a view in the runtime's books alone shows all of `block`.
fn soft_block(block: usize) -> bool {
    soft_runs(block * BLOCK, BLOCK) == [(block * BLOCK, BLOCK)]
}

/// Since the start: blocks of views in the runtime's books alone guarded
/// there ([`protect_here`]), and such blocks guarded there as another view
/// of a page that is guarded ([`protect_alias`]).
static SOFT_GUARDS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// [`SOFT_GUARDS`], for the runtime's line about its views.
pub fn soft_view_guards() -> [u64; 2] {
    [0, 1].map(|i| SOFT_GUARDS[i].load(std::sync::atomic::Ordering::Relaxed))
}

/// The runtime made a view it had in its books alone a mapping of the
/// host's, read-write, at `[at, at + len)` ([`SoftViews`]): from now on the
/// title writes through it without a fault. What was guarded of it in the
/// books is opened, and with it every other view of its pages
/// ([`open`]): all of them count as written at the next asking. Called when
/// the view is there (as [`title_memory_remapped`] is), with the runtime's
/// lock on its views held.
pub fn title_memory_made_real(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let mut g = guards();
    open(&mut g, at, at.saturating_add(len));
}

/// Registers the handler that takes writes to guarded blocks, once, ahead
/// of the crash reporter's.
pub(crate) fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_write(info: *mut EXCEPTION_POINTERS) -> i32 {
        let _fault = crate::timeline::span("a fault looked at");
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        const READ: usize = 0;
        const WRITE: usize = 1;
        // A page the probe made no-access, before anything else: counted,
        // opened, and the access made again, ours too (`crate::probe`).
        #[cfg(feature = "diagnostics")]
        if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            && r.NumberParameters >= 2
            && r.ExceptionInformation[0] <= WRITE
            // SAFETY: the context the system passes.
            && crate::probe::fault(r.ExceptionInformation[1], r.ExceptionInformation[0] == WRITE, unsafe { &*(*info).ContextRecord })
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // A fault of our own copies (`crate::safecopy`): whatever it is, if
        // it is not a block we guard, the copy fails and goes on from there.
        let ours = crate::safecopy::failing_exit(r.ExceptionAddress as usize);
        // SAFETY: as above.
        let context = unsafe { (*info).ContextRecord };
        let fail = move |exit: usize| {
            // SAFETY: the context the system passes, to go on from.
            unsafe { (*context).Rip = exit as u64 };
            EXCEPTION_CONTINUE_EXECUTION
        };
        // Memory the runtime mapped lazily: mapped now, and the access is
        // made again (any access, the title's or ours).
        if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            && r.NumberParameters >= 2
            && match soft() {
                // (Counted by whose code it was: the title's own touch of a
                // view is what the books cannot spare it.)
                Some(soft) => (soft.fault)(r.ExceptionInformation[1], r.ExceptionAddress as usize),
                None => materialize(r.ExceptionInformation[1], 1),
            }
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || r.NumberParameters < 2
            || r.ExceptionInformation[0] != WRITE
        {
            return match ours {
                Some(exit) => fail(exit),
                None if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
                    && r.NumberParameters >= 2
                    && r.ExceptionInformation[0] == READ
                    && came_back(r.ExceptionInformation[1], false) =>
                {
                    EXCEPTION_CONTINUE_EXECUTION
                }
                None => EXCEPTION_CONTINUE_SEARCH,
            };
        }
        let at = r.ExceptionInformation[1];
        if cold_fault(at) {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        let block = at / BLOCK;
        // Under the write watch none should land there ([`heap_line`]).
        #[cfg(feature = "diagnostics")]
        if in_heap(at, at + 1) {
            HEAP_ASKS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        // Read-only by a protection call made outside the guards' lock and
        // not over yet: its notes are whole once it is (`ARMING`).
        wait_armed(block, block + 1);
        // Descriptor heap hooks: the hooked view heap is written through its hooks
        // only; a write that faults on its guard is one they miss, and is traced
        // (`crate::heap_hooks`; its STRICT switch stops the process there).
        if PROTECTED.any(block, block + 1) {
            crate::heap_hooks::guard_fault(at, r.ExceptionAddress as usize, context);
        }
        if ours.is_none()
            && PROTECTED.any(block, block + 1)
            // SAFETY: the context the system passes, to go on from.
            && crate::titlewrite::store(unsafe { &mut *context }, at)
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        if unlocked() && PROTECTED.any(block, block + 1) {
            if open_unlocked(block) {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                    crate::faultbook::note(crate::faultbook::What::Site, r.ExceptionAddress as usize, block, 0);
                }
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            // Another thread is opening it so: writable once that one's
            // change of protection is done, which its bit says
            // (`OPEN_DONE`); no lock waited for, and Windows not asked
            // (`TIDEWALK_FAULT_ASK=1`: asked, for 100 microseconds at most,
            // as before).
            if fault_asks() {
                let began = std::time::Instant::now();
                while OPENING.any(block, block + 1) && began.elapsed().as_micros() < 100 {
                    if writable(at) {
                        #[cfg(feature = "diagnostics")]
                        crate::faultbook::note(
                            crate::faultbook::What::Open,
                            block,
                            began.elapsed().as_nanos() as usize,
                            0,
                        );
                        return EXCEPTION_CONTINUE_EXECUTION;
                    }
                    for _ in 0..64 {
                        std::hint::spin_loop();
                    }
                }
            } else {
                // Bounded fast spin without QPC/Instant syscalls, then yield
                // up to 2 ms while `VirtualProtect` completes.
                #[cfg(feature = "diagnostics")]
                let began = std::time::Instant::now();
                const MOST: u32 = 8;
                if matches!(
                    wait_open_done(
                        || OPENING.any(block, block + 1),
                        || OPEN_DONE.any(block, block + 1),
                    ),
                    OpenWait::Done
                ) && ours.is_none()
                    && again(at, MOST)
                {
                    #[cfg(feature = "diagnostics")]
                    crate::faultbook::note(
                        crate::faultbook::What::Open,
                        block,
                        began.elapsed().as_nanos() as usize,
                        0,
                    );
                    return EXCEPTION_CONTINUE_EXECUTION;
                }
            }
            #[cfg(feature = "diagnostics")]
            FAULTS[5].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        // Another thread may have opened the block since this one faulted
        // (then nothing waits for the lock), and a copy may have guarded it
        // again since that (then it is ours again, not read-only for some
        // other reason).
        for n in 0..3 {
            // Guarded no more: opened, and settled, since this thread
            // faulted. The write is made again, once, before Windows is
            // asked.
            if !PROTECTED.any(block, block + 1)
                && ((n == 0 && ours.is_none() && !fault_asks() && again(at, 1)) || writable(at))
            {
                #[cfg(feature = "diagnostics")]
                crate::faultbook::note(crate::faultbook::What::Open, block, 0, 0);
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            #[cfg(feature = "diagnostics")]
            let began = std::time::Instant::now();
            // (Let go again before the next look: the runtime wants the
            // guards to end a change.)
            let mut g = guards();
            #[cfg(feature = "diagnostics")]
            let waited = began.elapsed();
            let opened = open(&mut g, at, at + 1);
            if opened != 0 {
                g.opened(block);
                drop(g);
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                    let ns = waited.as_nanos().min(u128::from(u32::MAX)) as usize;
                    let held = (began.elapsed() - waited).as_nanos() as u64;
                    FAULTS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    FAULTS[1].fetch_add(ns as u64, std::sync::atomic::Ordering::Relaxed);
                    FAULTS[2].fetch_add(held, std::sync::atomic::Ordering::Relaxed);
                    crate::faultbook::note(crate::faultbook::What::Fault, block, opened << 32 | ns, held);
                    crate::faultbook::note(crate::faultbook::What::Site, r.ExceptionAddress as usize, block, 0);
                }
                return EXCEPTION_CONTINUE_EXECUTION;
            }
        }
        if writable(at) {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        match ours {
            Some(exit) => fail(exit),
            None if came_back(at, true) => EXCEPTION_CONTINUE_EXECUTION,
            None => EXCEPTION_CONTINUE_SEARCH,
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler only touches our guard state and protections.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_write));
    });
}

/// Whether `at` is committed read-write memory now.
pub(crate) fn writable(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0 && info.State == MEM_COMMIT && info.Protect == PAGE_READWRITE
}

/// A runtime that keeps views in its books alone, for tests
/// ([`use_soft_views`]; one set of hooks for the whole test process).
#[cfg(test)]
pub(crate) mod test_books {
    /// What that runtime keeps in its books alone: address, bytes, and
    /// where their pages are (0: nowhere, never read); apart from each other.
    pub(crate) static IN_BOOKS: std::sync::Mutex<Vec<(usize, usize, usize)>> = std::sync::Mutex::new(Vec::new());

    /// Its hooks: the views are [`IN_BOOKS`], read from their pages; it
    /// makes none real itself.
    pub(crate) fn books() {
        super::use_soft_views(super::SoftViews {
            materialize: |_, _| false,
            fault: |_, _| false,
            read: |at, to, len| {
                let views = IN_BOOKS.lock().unwrap_or_else(|e| e.into_inner());
                let readable = |view: &&(usize, usize, usize)| view.2 != 0 && (view.0..view.0 + view.1).contains(&at);
                if let Some(&(base, bytes, pages)) = views.iter().find(readable) {
                    let n = (base + bytes - at).min(len);
                    // SAFETY: the test's pages hold the view's bytes, and
                    // its `to` as many as it asked for.
                    unsafe { std::ptr::copy_nonoverlapping((pages + (at - base)) as *const u8, to, n) };
                    return (true, n);
                }
                let next = views.iter().filter(|view| view.2 != 0).map(|view| view.0).filter(|&base| base > at).min();
                (false, next.map_or(len, |next| (next - at).min(len)))
            },
            runs: |at, len| {
                let views = IN_BOOKS.lock().unwrap_or_else(|e| e.into_inner());
                let mut runs: Vec<(usize, usize)> = views
                    .iter()
                    .map(|&(base, bytes, _)| (base.max(at), (base + bytes).min(at + len)))
                    .filter(|&(from, to)| from < to)
                    .map(|(from, to)| (from, to - from))
                    .collect();
                runs.sort_unstable();
                runs
            },
        });
    }
}

#[cfg(test)]
mod parts_tests {
    use super::*;

    /// The heap under the write watch is one allocation a mapping call: an
    /// asking over two side by side is asked piece by piece and joined, and
    /// resets both; without the pieces told it is refused, as before.
    #[test]
    fn an_asking_over_two_watched_pieces_side_by_side_finds_both() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        // SAFETY: plain reservations of our own, two blocks side by side.
        let base = unsafe {
            let base = VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE, PAGE_NOACCESS) as usize;
            assert_ne!(base, 0);
            VirtualFree(base as *mut _, 0, MEM_RELEASE);
            for k in 0..2 {
                let at = base + k * PAGE;
                let got = VirtualAlloc(at as *const _, PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE);
                assert_eq!(got as usize, at, "the address went to another allocation");
            }
            base
        };
        let (first, last) = (base / PAGE, base / PAGE + 2);
        assert_eq!(kernel_written(first, last), None, "two allocations: refused");
        heap_reserved(base, 2 * PAGE);
        heap_watched(base, PAGE, true);
        heap_watched(base + PAGE, PAGE, true);
        assert_eq!(pieces_over(&PIECES.read().unwrap(), base + 5, base + PAGE + 9), Some(vec![(base + 5, base + PAGE), (base + PAGE, base + PAGE + 9)]));
        // SAFETY: committed read-write.
        unsafe {
            ((base + 3 * KERNEL_PAGE) as *mut u8).write(1);
            ((base + PAGE + KERNEL_PAGE) as *mut u8).write(2);
        }
        assert_eq!(kernel_written(first, last), Some(vec![(first, 1 << 3), (first + 1, 1 << 1)]));
        assert_eq!(kernel_written(first, last), Some(vec![]), "both reset");
        // One given back (no longer told): refused again; its neighbour alone
        // still answers.
        heap_watched(base + PAGE, PAGE, false);
        assert_eq!(kernel_written(first, last), None);
        assert_eq!(kernel_written(first, first + 1), Some(vec![]));
        heap_watched(base, PAGE, false);
        // (No heap for the other tests.)
        HEAP.write().unwrap().retain(|r| r.0 != base);
        HEAP_N.fetch_sub(1, std::sync::atomic::Ordering::Release);
        // SAFETY: ours.
        unsafe {
            VirtualFree(base as *mut _, 0, MEM_RELEASE);
            VirtualFree((base + PAGE) as *mut _, 0, MEM_RELEASE);
        }
    }

    /// [`heap_cold`]: chunks of the heap with nothing written for a while
    /// are made read-only and left out of askings; a write to one faults,
    /// opens it, and the next asking finds the write; a kernel write opens
    /// them first and none is made read-only while it lasts.
    #[test]
    fn cold_chunks_of_the_heap_are_left_out_until_written() {
        use std::sync::atomic::Ordering::Relaxed;
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        const LEN: usize = 8 * CHUNK;
        // 32-bit memory, MiB-aligned, as the title's heap.
        let base = (0x2000_0000..0xF000_0000usize)
            .step_by(64 << 20)
            // SAFETY: a plain reservation of our own where nothing is.
            .find(|&at| unsafe { VirtualAlloc(at as *const _, LEN, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize == at)
            .expect("no room in 32-bit memory");
        let _one = crate::watch::one_view_test();
        let (first, last, chunk) = (base / PAGE, (base + LEN) / PAGE, base / CHUNK);
        // Left as found: the handler's first look, the chunks' frames.
        let any_cold = ANY_COLD.load(Relaxed);
        let hot: Vec<u64> = (chunk..chunk + 8).map(|c| CHUNK_HOT[c].load(Relaxed)).collect();
        COLD_IN_TEST.set(true);
        heap_reserved(base, LEN);
        heap_watched(base, LEN, true);
        // SAFETY: committed memory of ours (read-only ones fault into the handler, which opens them).
        let write = |at: usize| unsafe { (at as *mut u8).write_volatile(7) };
        // First asked: hot from now on.
        assert_eq!(kernel_written(first, last), Some(vec![]));
        // Long unwritten: the chunks' frame put back, not the frame moved on (other tests read it).
        while crate::frame::current() <= COLD_AFTER {
            crate::frame::test_advance();
        }
        (chunk..chunk + 8).for_each(|c| CHUNK_HOT[c].store(1, Relaxed));
        // Written before it is made read-only: found by the asking that makes it so, and opened again.
        write(base + 2 * CHUNK);
        assert_eq!(kernel_written(first, last), Some(vec![((base + 2 * CHUNK) / PAGE, 1)]));
        assert_eq!(CHUNK_STATE[chunk + 2].load(Relaxed), CHUNK_OPEN, "written: open");
        assert!((chunk..chunk + 8).filter(|&c| c != chunk + 2).all(|c| CHUNK_STATE[c].load(Relaxed) == CHUNK_COLD), "the others cold");
        assert_eq!(cold_cut(base, base + LEN).map(|c| c.0), Some(vec![(base + 2 * CHUNK, base + 3 * CHUNK)]), "only it left to ask");
        // A write faults and opens its chunk alone; the next asking finds it.
        write(base + 3 * CHUNK + 5 * KERNEL_PAGE);
        assert_eq!(CHUNK_STATE[chunk + 3].load(Relaxed), CHUNK_OPEN);
        assert_eq!(cold_cut(base, base + LEN).map(|c| c.0), Some(vec![(base + 2 * CHUNK, base + 4 * CHUNK)]));
        assert_eq!(kernel_written(first, last), Some(vec![((base + 3 * CHUNK) / PAGE, 1 << 5)]));
        // The title's own protection call and query: opened first, read-write to it.
        title_memory_protecting(base + 4 * CHUNK + 1, 1, false);
        title_memory_protecting(base + 6 * CHUNK, 1, true);
        assert_eq!(CHUNK_STATE[chunk + 4].load(Relaxed), CHUNK_OPEN);
        assert_eq!(CHUNK_STATE[chunk + 6].load(Relaxed), CHUNK_OPEN);
        assert!(writable(base + 6 * CHUNK), "the query sees read-write");
        // The kernel's write: opened first, none made read-only meanwhile.
        let kernel = kernel_writing(base + 5 * CHUNK, 10);
        assert_eq!(CHUNK_STATE[chunk + 5].load(Relaxed), CHUNK_OPEN);
        CHUNK_HOT[chunk + 5].store(1, Relaxed);
        assert!(!cold_arm(chunk + 5), "armed under a kernel write");
        drop(kernel);
        // Given back: all open, writable.
        heap_watched(base, LEN, false);
        assert!((chunk..chunk + 8).all(|c| CHUNK_STATE[c].load(Relaxed) == CHUNK_OPEN));
        write(base + 7 * CHUNK);
        COLD_IN_TEST.set(false);
        HEAP.write().unwrap().retain(|r| r.0 != base);
        HEAP_N.fetch_sub(1, Relaxed);
        (chunk..chunk + 8).zip(hot).for_each(|(c, h)| CHUNK_HOT[c].store(h, Relaxed));
        ANY_COLD.store(any_cold, Relaxed);
        // SAFETY: ours.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// What shaders wrote, landed through the address of the heap under the
    /// write watch while a submission's one asking stands, is in the journal
    /// that asking answers from: every copy of the memory takes it at its next
    /// refresh, not only the one it was landed through.
    #[test]
    fn a_landing_into_the_watched_heap_is_told_while_the_asking_stands() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        // SAFETY: a reservation of our own.
        let base =
            unsafe { VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        heap_reserved(base, 2 * PAGE);
        let mut told = None;
        // (Again if another test's submission ended the asking meanwhile.)
        for round in 1..=100u8 {
            ask_once(&[(base, base + PAGE), (base + PAGE, base + 2 * PAGE)]);
            let Some((before, _)) = asked(base, base + 2 * PAGE) else {
                continue;
            };
            let (now, mut held) = ([round; 64], [0u8; 64]);
            let mut notes = crate::land::Notes::default();
            // SAFETY: arrays of 64 bytes, ours.
            let put = unsafe { crate::land::piece(base + 640, now.as_ptr(), held.as_mut_ptr(), &[(0, 64)], true, &mut notes, std::ptr::null()) };
            notes.flush();
            assert_eq!(put, 64);
            if let Some((_, written)) = asked(base, base + 2 * PAGE) {
                told = Some(written.iter().any(|&(page, w)| page == base / PAGE && w > before));
                break;
            }
        }
        ask_once_end();
        assert_eq!(told, Some(true), "the landing is in the journal");
        // (No heap for the other tests.)
        HEAP.write().unwrap().retain(|r| r.0 != base);
        HEAP_N.fetch_sub(1, std::sync::atomic::Ordering::Release);
        // SAFETY: ours.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// The title's graphics heap is a runtime placeholder (reserved with
    /// `MEM_RESERVE_PLACEHOLDER`, `xmem`) that `TIDEWALK_HEAP_WRITE_WATCH`
    /// watches piece by piece: a submission's asking covers it, and finds a
    /// write. (The upstream merge left it out of every asking as memory the
    /// kernel would refuse: each refresh then copied its whole range.)
    #[test]
    fn the_watched_heap_is_asked_although_it_is_a_placeholder() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        // SAFETY: a reservation of our own.
        let base =
            unsafe { VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        heap_reserved(base, 2 * PAGE);
        title_placeholder_reserved(base, 2 * PAGE);
        // SAFETY: committed memory of ours.
        unsafe { ((base + PAGE + 64) as *mut u8).write_volatile(7) };
        let mut found = None;
        // (Again if another test's submission ended the asking meanwhile.)
        for _ in 0..100 {
            ask_once(&[(base, base + PAGE), (base + PAGE, base + 2 * PAGE)]);
            if let Some((_, written)) = asked(base, base + 2 * PAGE) {
                found = Some(written.iter().any(|&(page, _)| page == (base + PAGE) / PAGE));
                break;
            }
        }
        ask_once_end();
        placeholders_freed(base, 2 * PAGE);
        HEAP.write().unwrap().retain(|r| r.0 != base);
        HEAP_N.fetch_sub(1, std::sync::atomic::Ordering::Release);
        // SAFETY: ours.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
        assert_eq!(found, Some(true), "the heap is asked, and the write found");
    }

    /// The refresh check's question: written since the last asking is told
    /// late; asked since (reset), or memory the kernel does not watch, never.
    #[cfg(feature = "diagnostics")]
    #[test]
    fn a_stale_page_is_told_late_only_while_the_kernel_has_it_written() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        // SAFETY: reservations of our own.
        let (watched, plain) = unsafe {
            (
                VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) as usize,
                VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) as usize,
            )
        };
        assert!(watched != 0 && plain != 0);
        // (The refresh's answer as of now: nothing in the journal is newer.)
        let now = || ASKED.load(std::sync::atomic::Ordering::Relaxed);
        assert!(!stale_found(watched + 3 * KERNEL_PAGE, now()), "nothing written");
        // SAFETY: committed read-write.
        unsafe { ((watched + 3 * KERNEL_PAGE + 8) as *mut u8).write_volatile(1) };
        assert!(stale_found(watched + 3 * KERNEL_PAGE + 100, now()));
        assert!(stale_found(watched + 3 * KERNEL_PAGE, now()), "not reset by the question");
        assert!(!stale_found(watched + 4 * KERNEL_PAGE, now()), "another page");
        assert_eq!(kernel_written(watched / PAGE, watched / PAGE + 1), Some(vec![(watched / PAGE, 1 << 3)]));
        assert!(!stale_found(watched + 3 * KERNEL_PAGE, now()), "asked since");
        assert!(!stale_found(plain, now()), "not watched");
        // SAFETY: ours.
        unsafe {
            VirtualFree(watched as *mut _, 0, MEM_RELEASE);
            VirtualFree(plain as *mut _, 0, MEM_RELEASE);
        }
    }

    /// The refresh check's race: another thread's asking resets the page the
    /// title wrote after the refresh's answer and before the question. The
    /// kernel says clean; the journal has the write under a newer number, for
    /// the copy's next refresh: told late, not never told. Only the part
    /// written; and not once the refresh's answer is newer than the note.
    #[cfg(feature = "diagnostics")]
    #[test]
    fn a_stale_page_another_asking_took_is_told_by_the_journal() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        // SAFETY: a reservation of our own.
        let watched = unsafe { VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(watched, 0);
        let refreshed = ASKED.load(std::sync::atomic::Ordering::Relaxed);
        // SAFETY: committed read-write.
        unsafe { ((watched + 3 * KERNEL_PAGE + 8) as *mut u8).write_volatile(1) };
        // Another copy's refresh asks and resets.
        let (asked, pages) = writes(watched, watched + PAGE, false).expect("write-watched");
        assert!(asked > refreshed && pages == vec![(watched / PAGE, asked)]);
        assert!(stale_found(watched + 3 * KERNEL_PAGE, refreshed), "in the journal");
        if parts_on() {
            assert!(!stale_found(watched + 5 * KERNEL_PAGE, refreshed), "another part");
        }
        assert!(!stale_found(watched + 3 * KERNEL_PAGE, asked), "the refresh took it");
        // SAFETY: ours.
        unsafe { VirtualFree(watched as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn part_runs_cover_exactly_the_written_parts() {
        for mask in 0..=u16::MAX {
            let mut reconstructed = 0u16;
            let mut previous_end = None;
            for (first, end) in part_runs(mask) {
                assert!(first < end && end <= PARTS);
                assert!(previous_end.is_none_or(|previous| previous < first));
                for part in first..end {
                    reconstructed |= 1 << part;
                }
                previous_end = Some(end);
            }
            assert_eq!(reconstructed, mask);
        }
    }

    #[test]
    fn the_parts_of_a_page_written_since_it_was_taken() {
        let mut j = Journal {
            written: BTreeMap::new(),
            parts: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
            ahead: Vec::new(),
            ahead_asked: 0,
            kept: false,
            sync_epochs: false,
        };
        assert_eq!(j.parts_since(7, 0), WHOLE);
        assert_eq!(j.note(7, WHOLE, 3), 0);
        // Parts 0 and 5 at 4, part 5 again at 6: at 2 the whole page is due.
        assert_eq!(j.note(7, 0b10_0001, 4), 3);
        assert_eq!(j.note(7, 0b10_0000, 6), 4);
        assert_eq!(j.parts_since(7, 2), WHOLE);
        assert_eq!(j.parts_since(7, 3), 0b10_0001);
        assert_eq!(j.parts_since(7, 4), 0b10_0000);
        assert_eq!(j.parts_since(7, 5), 0b10_0000);
        assert_eq!(j.parts_since(7, 6), 0);
        // Written whole: all of it, whoever took it before.
        assert_eq!(j.note(7, WHOLE, 8), 6);
        assert_eq!(j.parts_since(7, 7), WHOLE);
        // A page never written before: what was not named was never written.
        assert_eq!(j.note(9, 0b100, 9), 0);
        assert_eq!(j.parts_since(9, 5), 0b100);
    }

    #[test]
    fn page_epochs_checks_single_and_multi_page_ranges() {
        use std::sync::atomic::AtomicU64;
        let table = PageEpochs::new();
        let taken = [AtomicU64::new(5), AtomicU64::new(5), AtomicU64::new(5), AtomicU64::new(5)];
        // Untouched region: all within when taken != 0.
        assert!(table.all_within(100, 101, &taken[..1], 0));
        assert!(table.all_within(100, 104, &taken, 0));
        // Untaken page (0) with ranged == 0 returns false; with ranged >= write returns true.
        let untaken = [AtomicU64::new(0)];
        assert!(!table.all_within(100, 101, &untaken, 0));
        assert!(table.all_within(100, 101, &untaken, 5));
        // Writing page 102 at epoch 6 invalidates [100, 104) and [102, 103), not [100, 102).
        table.set(102, 6);
        assert!(table.all_within(100, 102, &taken[..2], 0));
        assert!(!table.all_within(102, 103, &taken[2..3], 0));
        assert!(!table.all_within(100, 104, &taken, 0));
        assert!(table.all_within(100, 104, &taken, 6));
        // Cross-L1 / L0 boundary page (beyond 64 MiB and 4 GiB) works cleanly.
        let high = (1usize << 16) + 1025;
        table.set(high, 12);
        let one = [AtomicU64::new(11)];
        assert!(!table.all_within(high, high + 1, &one, 0));
        assert!(table.all_within(high, high + 1, &one, 12));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };
    const MEM_WRITE_WATCH: u32 = 0x20_0000;

    /// `TIDEWALK_ASK_WIDE`: regions asked on several threads ([`on_wide`],
    /// shares by [`shares`]) give the pages one thread finds, in its order.
    #[test]
    fn asking_wide_finds_what_one_thread_finds() {
        let sizes = [4usize, 1, 7, 2, 3, 5];
        // SAFETY: plain write-watched reservations of our own.
        let regions: Vec<(usize, usize)> = sizes
            .iter()
            .map(|&n| {
                let at = unsafe { VirtualAlloc(std::ptr::null(), n * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
                assert_ne!(at, 0);
                (at / PAGE, at / PAGE + n)
            })
            .collect();
        let write = || {
            for (k, &(first, last)) in regions.iter().enumerate() {
                for page in (first..last).step_by(k % 2 + 1) {
                    // SAFETY: committed read-write.
                    unsafe { ((page * PAGE + (k % PARTS) * KERNEL_PAGE) as *mut u8).write(1) };
                }
            }
        };
        let ask = |share: std::ops::Range<usize>| -> Vec<(usize, u16)> {
            regions[share].iter().flat_map(|&(first, last)| kernel_written(first, last).expect("watched")).collect()
        };
        write();
        let one = ask(0..regions.len());
        assert!(!one.is_empty());
        write();
        let weights: Vec<usize> = regions.iter().map(|r| r.1 - r.0).collect();
        let cut = shares(&weights, 3, |_| true);
        assert_eq!(cut, vec![0..2, 2..4, 4..6]);
        assert_eq!(on_wide(cut, &ask).concat(), one);
        assert_eq!(shares(&weights, 3, |i| i == 5), vec![0..5, 5..6], "cut only where allowed");
        for &(first, _) in &regions {
            // SAFETY: our reservations, released whole.
            unsafe { VirtualFree((first * PAGE) as *mut _, 0, MEM_RELEASE) };
        }
    }

    /// `TIDEWALK_ALLOC_WRITE_WATCH=1`: which blocks get a reservation of
    /// their own under the write watch, and how long; the others stay with
    /// the caller's allocator, as all do with the switch off.
    #[test]
    fn large_blocks_aligned_to_64_kib_at_most_are_watched_in_whole_pages() {
        assert_eq!(watched_len(ALLOC_LARGE - 1, 16), None, "small: the heap's");
        assert_eq!(watched_len(ALLOC_LARGE, 16), Some(ALLOC_LARGE));
        assert_eq!(watched_len(0x141_2200, PAGE), Some(0x142_0000), "whole 64 KiB pages");
        assert_eq!(watched_len(4 << 20, 2 * PAGE), None, "aligned beyond what a reservation gives");
        // (No test asks for the switch.)
        assert!(alloc_watched(4 << 20, 16).is_null(), "off unless asked for");
    }

    /// A watched block: every page counts as written once at the start (a
    /// copy of what was at the address before is stale), then the kernel
    /// tells its writes, ours told to the journal too; it is given back
    /// once, and nothing else is taken for it.
    #[test]
    fn a_watched_block_tells_its_writes_and_is_given_back_once() {
        let len = watched_len(ALLOC_LARGE + 5, 16).expect("large");
        let before = ASKED.load(std::sync::atomic::Ordering::Relaxed);
        let at = reserve_watched(len) as usize;
        assert_ne!(at, 0);
        let (first, last) = (at / PAGE, (at + len) / PAGE);
        let (_, all) = writes(at, at + len, false).expect("watched");
        assert_eq!(all.len(), last - first, "every page written at the start");
        assert!(all.iter().all(|&(_, w)| w > before), "{all:?}");
        assert!(watched_unguarded(at + 5, at + 6) && !watched_unguarded(at + len, at + len + 1));
        assert!(!written_since_taken(at, 8), "no guards to say so");
        // SAFETY: committed read-write, ours.
        unsafe { ((at + PAGE + KERNEL_PAGE + 1) as *mut u8).write(1) };
        assert_eq!(kernel_written(first, last), Some(vec![(first + 1, 2)]));
        assert_eq!(kernel_written(first, last), Some(vec![]));
        assert!(!alloc_freed(at + PAGE), "not a block of its own");
        assert!(alloc_freed(at));
        assert!(!alloc_freed(at), "once");
        assert!(!watched_unguarded(at, at + len));
    }

    /// Why [`watched_len`] rounds to whole 64 KiB pages: an asking rounded
    /// out to them past the end of its reservation is refused, and the copy
    /// would be taken whole.
    #[test]
    fn an_asking_past_the_end_of_a_reservation_is_refused() {
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe { VirtualAlloc(std::ptr::null(), PAGE + 0x2200, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(p, 0);
        assert!(kernel_written(p / PAGE, p / PAGE + 1).is_some());
        assert!(kernel_written(p / PAGE, p / PAGE + 2).is_none());
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// Two blocks side by side (as a title's allocator may join them): an
    /// asking over both is asked piece by piece. The title gives up a part
    /// of one: it is asked about no more (copied whole, as from the heap),
    /// its neighbour still is, and it is still given back.
    #[test]
    fn blocks_side_by_side_are_asked_piece_by_piece_until_the_title_gives_one_up() {
        use std::sync::atomic::Ordering;
        // SAFETY: plain reservations of our own, two blocks side by side.
        let base = unsafe {
            let base = VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE, PAGE_READWRITE) as usize;
            assert_ne!(base, 0);
            VirtualFree(base as *mut _, 0, MEM_RELEASE);
            for k in 0..2 {
                let at = base + k * PAGE;
                let got = VirtualAlloc(at as *const _, PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE);
                assert_eq!(got as usize, at, "the address went to another allocation");
            }
            base
        };
        let (first, last) = (base / PAGE, base / PAGE + 2);
        assert_eq!(kernel_written(first, last), None, "two allocations: refused");
        {
            let mut allocs = ALLOCS.write().unwrap();
            allocs.insert(base, PAGE);
            allocs.insert(base + PAGE, PAGE);
        }
        ALLOCS_N.fetch_add(2, Ordering::Release);
        // SAFETY: committed read-write.
        unsafe {
            ((base + 3 * KERNEL_PAGE) as *mut u8).write(1);
            ((base + PAGE + KERNEL_PAGE) as *mut u8).write(2);
        }
        assert_eq!(kernel_written(first, last), Some(vec![(first, 1 << 3), (first + 1, 1 << 1)]));
        assert_eq!(kernel_written(first, last), Some(vec![]), "both reset");
        // The title decommits a part of the second.
        title_memory_freed(base + PAGE, KERNEL_PAGE);
        assert!(alloc_lost(base + PAGE, base + PAGE + 1) && !in_alloc(base + PAGE, base + 2 * PAGE));
        assert_eq!(kernel_written(first, last), None);
        assert_eq!(kernel_written(first + 1, last), None, "not asked about");
        assert_eq!(kernel_written(first, first + 1), Some(vec![]), "its neighbour is");
        assert!(written_since_taken(base + PAGE, 8), "as other memory");
        // Given back by us: freed, whichever book it is in.
        assert!(alloc_freed(base + PAGE) && alloc_freed(base));
        assert!(!alloc_lost(base, base + 2 * PAGE) && !in_alloc(base, base + 2 * PAGE));
    }

    #[test]
    fn ranges_asked_ahead_join_within_the_gap_alone() {
        // Pieces 1 MiB apart: one asking at a gap of 8 MiB, two at 512 KiB (the first lies alone).
        let mib = (1 << 20) / PAGE;
        let pieces = [(0, 1), (1 + mib, 2 + mib), (4 + mib, 5 + mib)];
        assert_eq!(ahead_runs(&pieces, AHEAD_GAP), [(0, 3, 0, 5 + mib)]);
        assert_eq!(ahead_runs(&pieces, gap_pages(512)), [(0, 1, 0, 1), (1, 3, 1 + mib, 5 + mib)]);
        assert_eq!((gap_pages(8192), gap_pages(512), gap_pages(0), gap_pages(usize::MAX)), (AHEAD_GAP, mib / 2, 0, usize::MAX / PAGE));
        // Touching pieces are one asking whatever the gap, up to the most one asking covers.
        assert_eq!(ahead_runs(&[(0, 2), (2, 3)], 0), [(0, 2, 0, 3)]);
        assert_eq!(ahead_runs(&[(0, AHEAD_MAX), (AHEAD_MAX, AHEAD_MAX + 1)], 8 * mib).len(), 2);
        assert!(ahead_runs(&[], 8 * mib).is_empty());
    }

    #[test]
    fn written_pages_are_reported_to_every_asker() {
        let _one = crate::watch::one_view_test();
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4 * PAGE,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
        } as usize;
        assert_ne!(p, 0);
        let (start, end) = (p, p + 4 * PAGE);
        // The journal may hold pages of another test's memory that was here.
        let (none, before) = writes(start, end, false).expect("watched");
        assert!(before.iter().all(|&(_, w)| w < none), "{before:?}");
        // SAFETY: committed pages of ours.
        unsafe { ((p + PAGE + 8) as *mut u8).write(1) };
        let (now, after) = writes(start, end, false).expect("watched");
        let new = |w: Vec<(usize, u64)>| w.into_iter().filter(|w| w.1 > none).collect::<Vec<_>>();
        assert_eq!(new(after), [(p / PAGE + 1, now)]);
        // Another asker after the kernel's bit was cleared still sees it.
        let (later, again) = writes(p + PAGE, p + 2 * PAGE, false).expect("watched");
        assert!(later > now);
        assert_eq!(new(again), [(p / PAGE + 1, now)]);
        assert_eq!(writes_since(start, end, false, none).map(|(_, changed)| changed), Some(true));
        assert_eq!(writes_since(start, end, false, now).map(|(_, changed)| changed), Some(false));
        assert_eq!(writes_since(start, p + PAGE, false, none).map(|(_, changed)| changed), Some(false));
        // The summary can be the first observer too, without losing writes
        // that a later list of individual pages still needs.
        unsafe { ((p + 2 * PAGE + 8) as *mut u8).write(2) };
        let (summary, changed) = writes_since(start, end, false, later).expect("watched");
        assert!(changed);
        let (_, after_summary) = writes(start, end, false).expect("watched");
        assert_eq!(after_summary.into_iter().filter(|&(_, w)| w > later).collect::<Vec<_>>(), [(p / PAGE + 2, summary)]);
        let mut plain = vec![0u8; PAGE];
        assert!(
            writes(
                plain.as_mut_ptr() as usize,
                plain.as_ptr() as usize + PAGE,
                true
            )
            .is_none()
        );
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// A kernel read into a guarded view block fails; opened first, it
    /// lands and the block counts as written.
    #[test]
    fn kernel_reads_into_guarded_blocks_after_opening() {
        let _one = crate::watch::one_view_test();
        use std::io::{Read, Seek, Write};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
        };
        // SAFETY: a pagefile section of two blocks, mapped read-write.
        let view = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK).Value as usize
        };
        assert_ne!(view, 0);
        assert!(guard(view, view + 2 * BLOCK).is_some()); // now read-only
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"from the disk").unwrap();
        // `ReadFile` inside: the kernel writes the view.
        let read = |file: &mut std::fs::File| {
            file.rewind().unwrap();
            // SAFETY: 13 bytes of our view, nothing else refers to them.
            let into = unsafe { std::slice::from_raw_parts_mut((view + 100) as *mut u8, 13) };
            file.read(into).is_ok_and(|n| n == 13)
        };
        assert!(
            !read(&mut file),
            "the kernel does not fault into our handler"
        );
        writing(view + 100, 13);
        assert!(read(&mut file));
        // SAFETY: the bytes just read.
        let landed = unsafe { std::slice::from_raw_parts((view + 100) as *const u8, 13) };
        assert_eq!(landed, b"from the disk");
        assert_eq!(
            guard(view, view + 2 * BLOCK),
            Some((view / PAGE..view / PAGE + 1).collect())
        );
        // Before the view goes, as the runtime does: the address may be
        // another test's the moment it is free.
        title_memory_unmapping(view, 2 * BLOCK);
        // SAFETY: our view.
        unsafe {
            UnmapViewOfFile(
                windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: view as *mut _,
                },
            )
        };
    }

    /// A placeholder of `blocks` blocks, each its own.
    fn placeholder(blocks: usize) -> usize {
        use windows_sys::Win32::System::Memory::{
            MEM_PRESERVE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder, split.
        unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                blocks * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            for block in 0..blocks - 1 {
                assert_ne!(
                    VirtualFree((p + block * BLOCK) as *mut _, BLOCK, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER),
                    0
                );
            }
            p
        }
    }

    /// Private memory of `protect` in place of the placeholder of one block.
    fn private_at(at: usize, protect: u32) {
        use windows_sys::Win32::System::Memory::{MEM_REPLACE_PLACEHOLDER, VirtualAlloc2};
        // SAFETY: our placeholder.
        let got = unsafe {
            VirtualAlloc2(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                at as *const _,
                BLOCK,
                MEM_RESERVE | MEM_COMMIT | MEM_REPLACE_PLACEHOLDER,
                protect,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(got as usize, at);
    }

    fn protection(at: usize) -> u32 {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        // SAFETY: plain data the query fills in.
        unsafe {
            let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            VirtualQuery(at as *const _, &mut info, size_of_val(&info));
            info.Protect
        }
    }

    /// A refresh between the opening of a kernel read's destination and the
    /// read itself leaves it open: the read lands, and is seen.
    #[test]
    fn a_refresh_leaves_open_what_the_kernel_is_writing() {
        let _one = crate::watch::one_view_test();
        use std::io::{Read, Seek, Write};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};
        // SAFETY: a pagefile section of two blocks, mapped read-write.
        let view = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK)
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        let pages = |block: usize| at / PAGE + block..at / PAGE + block + 1;
        assert!(writes(at, at + 2 * BLOCK, true).is_some());
        assert!(published(at, at + 2 * BLOCK) || !light());
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"from the disk").unwrap();
        file.rewind().unwrap();
        let writing = kernel_writing(at + 100, 13);
        // The refresh: the block being written is new to it every time, and
        // stays open; the other is as it was.
        for _ in 0..2 {
            assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
            let (now, found) = writes(at, at + BLOCK, true).expect("a view");
            assert!(found.contains(&(at / PAGE, now)));
            assert!(writable(at) && !writable(at + BLOCK));
            assert!(!published(at, at + BLOCK));
        }
        // SAFETY: 13 bytes of our view, nothing else refers to them.
        let into = unsafe { std::slice::from_raw_parts_mut((at + 100) as *mut u8, 13) };
        assert_eq!(file.read(into).expect("the kernel's write lands"), 13);
        assert_eq!(into, b"from the disk");
        drop(writing);
        // Seen by the next refresh, and guarded again.
        assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
        assert!(!writable(at));
        assert_eq!(guard(at, at + 2 * BLOCK), Some(Vec::new()));
        title_memory_unmapping(at, 2 * BLOCK);
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(view) };
    }

    /// A hole the kernel is to write is no known hole meanwhile, nor is one
    /// the runtime has begun to change; after that it is again.
    #[test]
    fn what_is_left_alone_is_no_known_hole() {
        let _one = crate::watch::one_view_test();
        let p = placeholder(3);
        let known = |block: usize| published(p + block * BLOCK, p + (block + 1) * BLOCK);
        let ask = || writes(p, p + 3 * BLOCK, true).expect("as a view");
        ask();
        let holes = known_holes();
        assert!((0..3).all(known) == holes);
        let writing = kernel_writing(p + BLOCK + 5, 100);
        for _ in 0..2 {
            assert!(known(0) == holes && !known(1) && known(2) == holes);
            let (now, written) = ask();
            assert!(written.contains(&(p / PAGE + 1, now)));
            assert!(written.iter().all(|w| w.0 == p / PAGE + 1 || w.1 < now));
        }
        assert!(!guards().held.contains(p / BLOCK + 1));
        drop(writing);
        ask();
        assert!((0..3).all(known) == holes);
        {
            let _changing = title_memory_remapping();
            title_memory_unmapping(p, BLOCK);
            ask();
            assert!(!known(0) && !guards().held.contains(p / BLOCK));
        }
        ask();
        assert!((0..3).all(known) == holes);
        title_memory_freed(p, BLOCK);
        assert!(!known(0) && !guards().held.contains(p / BLOCK));
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our placeholders.
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    /// A refresh during a change of mapping guards nothing the runtime has
    /// begun to unmap: no note of it stays behind.
    #[test]
    fn nothing_is_guarded_between_our_forgetting_it_and_its_unmapping() {
        let _one = crate::watch::one_view_test();
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};
        // SAFETY: a pagefile section of a block, mapped read-write.
        let view = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, BLOCK as u32, std::ptr::null());
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, BLOCK)
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        assert!(writes(at, at + BLOCK, true).is_some());
        let changing = title_memory_remapping();
        title_memory_unmapping(at, BLOCK);
        assert!(writes(at, at + BLOCK, true).is_some());
        {
            let g = guards();
            assert!(!g.protected.contains(at / BLOCK) && !g.clean.contains(at / BLOCK));
        }
        assert!(!published(at, at + BLOCK));
        drop(changing);
        assert!(!guards().left_alone(at / BLOCK));
        // SAFETY: our view. (Not during the change: another test would take
        // the address for a view the guards leave alone as changing.)
        unsafe { UnmapViewOfFile(view) };
    }

    /// Memory at an address where blocks were guarded or absent is not
    /// taken for them: code stays code, private memory is not guarded.
    #[test]
    fn other_memory_at_a_guarded_address_keeps_its_protection() {
        let _one = crate::watch::one_view_test();
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER, MapViewOfFile3, PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE, UnmapViewOfFile2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let p = placeholder(3);
        // SAFETY: a section's block in place of the first placeholder.
        let view = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, BLOCK as u32, std::ptr::null());
            assert!(!section.is_null());
            MapViewOfFile3(
                section,
                GetCurrentProcess(),
                p as *const _,
                0,
                BLOCK,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(view.Value as usize, p);
        // One block guarded, two absent.
        assert_eq!(guard(p, p + 3 * BLOCK).map(|w| w.len()), Some(3));
        // Not told of what comes: the view goes, code is there; and private
        // memory in the holes.
        // SAFETY: our view.
        assert_ne!(unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) }, 0);
        private_at(p, PAGE_EXECUTE_READ);
        private_at(p + BLOCK, PAGE_READWRITE);
        private_at(p + 2 * BLOCK, PAGE_EXECUTE_READWRITE);
        // (The runtime's allocations it tells of, or the holes stay known.)
        title_memory_allocated(p + BLOCK, 2 * BLOCK);
        let as_made = || {
            assert_eq!(protection(p), PAGE_EXECUTE_READ);
            assert_eq!(protection(p + BLOCK), PAGE_READWRITE);
            assert_eq!(protection(p + 2 * BLOCK), PAGE_EXECUTE_READWRITE);
        };
        let holes = [p / PAGE + 1, p / PAGE + 2];
        for _ in 0..2 {
            let written = guard(p, p + 3 * BLOCK).expect("as a view");
            assert!(holes.iter().all(|page| written.contains(page)), "copied every time");
            as_made();
            let g = guards();
            assert!(holes.iter().all(|&block| !g.held.contains(block) && !g.absent.contains(block)));
        }
        writing(p, BLOCK);
        as_made();
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our allocations.
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    /// Memory the title frees leaves no note of its blocks, whether it names
    /// its length or the allocation.
    #[test]
    fn freed_memory_leaves_no_notes() {
        let _one = crate::watch::one_view_test();
        let p = placeholder(3);
        let noted = |block: usize| {
            let g = guards();
            let block = p / BLOCK + block;
            g.protected.contains(block) || g.clean.contains(block) || g.absent.contains(block)
        };
        assert!(guard(p, p + 3 * BLOCK).is_some());
        assert!(noted(0) && noted(1) && noted(2));
        // The middle allocation.
        title_memory_freed(p + BLOCK, 0);
        assert!(noted(0) && !noted(1) && noted(2));
        title_memory_freed(p, BLOCK);
        assert!(!noted(0) && noted(2));
        // Nothing noted there: nothing to do, and nothing beside it.
        title_memory_freed(p + BLOCK, 0);
        assert!(noted(2));
        title_memory_freed(p + 2 * BLOCK, 0);
        assert!(!noted(2));
        // SAFETY: our placeholders.
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    /// A write between another thread's asking about a range and the second
    /// part of a submission's one asking is later than what that thread
    /// copied.
    #[test]
    fn the_rest_of_the_one_asking_has_a_number_of_its_own() {
        let _one = crate::watch::one_view_test();
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        // One range: `ask_ahead` leaves it.
        let ranges = [(p, p + 4 * PAGE)];
        ask_ahead(&ranges);
        let (copied, _) = writes(p, p + 4 * PAGE, false).expect("watched");
        // SAFETY: committed pages of ours.
        unsafe { ((p + PAGE) as *mut u8).write_volatile(1) };
        ask_rest(&ranges, 0);
        let last = journal().written.get(&(p / PAGE + 1)).copied();
        ask_once_end();
        assert!(last.is_some_and(|last| last > copied), "{last:?} is not after {copied}");
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// A touching unwatched or separate reservation next to a write-watched
    /// piece must not prevent `ask_rest` from caching the watched piece.
    #[test]
    fn ask_rest_falls_back_per_piece_when_touching_unwatched_neighbour() {
        // SAFETY: a fresh write-watched allocation and optional touching
        // unwatched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        let q = unsafe {
            VirtualAlloc((p + 2 * PAGE) as *mut _, 2 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        } as usize;
        // Clear initial write-watch bits, then write page 1 of `p`.
        let _ = writes(p, p + 2 * PAGE, false).expect("watched");
        // SAFETY: committed page of `p`.
        unsafe { ((p + PAGE) as *mut u8).write_volatile(7) };
        let ranges = [(p, p + 2 * PAGE), (p + 2 * PAGE, p + 4 * PAGE)];
        ask_once_end();
        ask_rest(&ranges, 0);
        let got = asked(p, p + 2 * PAGE);
        let unwatched = asked(p + 2 * PAGE, p + 4 * PAGE);
        ask_once_end();
        assert!(got.is_some(), "watched piece touching unwatched neighbour was not cached");
        assert!(
            got.unwrap().1.iter().any(|&(page, _)| page == p / PAGE + 1),
            "write to watched piece was not recorded"
        );
        assert!(unwatched.is_none());
        // SAFETY: our allocations.
        unsafe {
            if q != 0 {
                VirtualFree(q as *mut _, 0, MEM_RELEASE);
            }
            VirtualFree(p as *mut _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn single_pass_ask_once_caches_mixed_clustered_lone_and_unwatched_ranges() {
        let _one = crate::watch::one_view_test();
        let a = unsafe {
            VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        let b = unsafe {
            VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        let unwatched = unsafe {
            VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        } as usize;
        assert!(a != 0 && b != 0 && unwatched != 0);
        let _ = writes(a, a + 4 * PAGE, false).expect("watched a");
        let _ = writes(b, b + 2 * PAGE, false).expect("watched b");
        unsafe {
            ((a + 2 * PAGE) as *mut u8).write_volatile(3);
            ((b + PAGE) as *mut u8).write_volatile(5);
        }
        let ranges = [
            (a, a + PAGE),
            (a + 2 * PAGE, a + 3 * PAGE),
            (b, b + 2 * PAGE),
            (unwatched, unwatched + 2 * PAGE),
        ];
        ask_once(&ranges);
        assert!(is_kept());
        let got_a = asked(a + 2 * PAGE, a + 3 * PAGE).expect("a cached");
        let got_b = asked(b, b + 2 * PAGE).expect("b cached");
        assert!(got_a.1.iter().any(|&(page, _)| page == a / PAGE + 2));
        assert!(got_b.1.iter().any(|&(page, _)| page == b / PAGE + 1));
        assert!(asked(unwatched, unwatched + 2 * PAGE).is_none());
        ask_once_end();
        assert!(!is_kept());
        unsafe {
            VirtualFree(unwatched as *mut _, 0, MEM_RELEASE);
            VirtualFree(b as *mut _, 0, MEM_RELEASE);
            VirtualFree(a as *mut _, 0, MEM_RELEASE);
        }
    }

    /// `ahead_contains` agrees between linear and binary search paths,
    /// including empty ranges and range boundaries.
    #[test]
    fn ahead_contains_matches_linear_over_binary_threshold() {
        let raw: Vec<(usize, usize)> = (0..12).map(|i| (i * 10 + 1, i * 10 + 6)).collect();
        let ahead = merged(raw);
        assert!(ahead.len() > 8);
        for &(a, b) in &ahead {
            assert!(ahead_contains(&ahead, a, b));
            assert!(ahead_contains(&ahead, a + 1, b - 1));
            assert!(ahead_contains(&ahead, a, a));
            assert!(ahead_contains(&ahead, b, b));
            assert!(!ahead_contains(&ahead, a - 1, b));
            assert!(!ahead_contains(&ahead, a, b + 1));
            assert!(!ahead_contains(&ahead, b + 1, b + 1));
        }
        assert!(!ahead_contains(&ahead, 0, 0));
        assert!(!ahead_contains(&ahead, 1, 16));
    }

    /// An asking begun on the thread kept for it is made when it has been
    /// waited for, and a range it did not hold is asked for afterwards.
    /// (Other tests end the asking that stands at any time: what is looked at
    /// here is what the askings noted, which stays.)
    #[test]
    fn an_asking_begun_first_is_made_and_more_is_asked_for() {
        let fresh = || {
            // SAFETY: a fresh write-watched allocation, freed at the end.
            let p = unsafe {
                VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
            } as usize;
            assert_ne!(p, 0);
            p
        };
        let (p, q) = (fresh(), fresh());
        // SAFETY: committed pages of ours.
        unsafe { ((p + PAGE) as *mut u8).write_volatile(1) };
        ask_first(vec![(p, p + 4 * PAGE)], 0).wait();
        assert!(journal().written.contains_key(&(p / PAGE + 1)), "the first asking did not note the page written");
        // SAFETY: committed pages of ours.
        unsafe { ((q + 2 * PAGE) as *mut u8).write_volatile(1) };
        assert!(ask_more(&[(p, p + 4 * PAGE), (q, q + 4 * PAGE)]), "a range nobody held was not asked about");
        assert!(journal().written.contains_key(&(q / PAGE + 2)), "the asking for more did not note the page written");
        ask_once_end();
        // An empty asking is waited for like any other.
        ask_first(Vec::new(), 0).wait();
        ask_once_end();
        // SAFETY: our allocations.
        unsafe {
            VirtualFree(p as *mut _, 0, MEM_RELEASE);
            VirtualFree(q as *mut _, 0, MEM_RELEASE);
        }
    }

    /// With `TIDEWALK_ASK_FRAME`: what askings begun after a mark asked is
    /// left out, the rest asked, and what the memory no longer is forgotten.
    #[test]
    fn what_was_asked_since_a_hand_over_is_left_out() {
        FRAME_IN_TEST.set(true);
        // (Pages past the address space: no other test asks there.)
        let base = 1usize << 40;
        asked_from(base, base + 4, 10);
        asked_from(base + 6, base + 8, 3);
        assert_eq!(unasked_since(base, base + 10, 5), [(base + 4, base + 10)], "asked before the mark");
        assert_eq!(unasked_since(base, base + 10, 2), [(base + 4, base + 6), (base + 8, base + 10)]);
        assert_eq!(unasked_since(base + 1, base + 3, 9), []);
        // An asking over another begun before it takes its place.
        asked_from(base, base + 8, 11);
        assert_eq!(unasked_since(base, base + 10, 5), [(base + 8, base + 10)]);
        forget_asked((base + 2) * PAGE, PAGE);
        assert_eq!(unasked_since(base, base + 10, 5), [(base, base + 10)], "freed there");
        FRAME_IN_TEST.set(false);
    }

    /// With `TIDEWALK_ASK_FRAME`: a write the title made just before it handed
    /// a submission over is seen by that submission's asking, whether it asks
    /// the kernel itself or an asking begun after the hand-over did; one made
    /// after the hand-over, which that asking may leave to the kernel, is
    /// seen by the next submission handed over after it, and a landing of
    /// ours at once.
    #[test]
    fn a_write_before_the_hand_over_is_seen_and_one_after_by_the_next() {
        FRAME_IN_TEST.set(true);
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(p, 0);
        let write = |at: usize| {
            // SAFETY: committed pages of ours.
            unsafe { (at as *mut u8).write_volatile(1) };
        };
        // Two copies' ranges, asked as one run.
        let ranges = [(p, p + PAGE), (p + 2 * PAGE, p + 3 * PAGE)];
        // Another submission's asking, before.
        ask_once_from(&ranges, 0);
        let before = last_noted(p + 2 * PAGE);
        // Written just before the hand-over: asked about, not left out.
        write(p + 2 * PAGE + 5);
        let first = tick();
        ask_once_from(&ranges, first);
        let seen = last_noted(p + 2 * PAGE);
        assert!(seen > before, "the write before the hand-over was not seen ({seen} after {before})");
        // The next submission is handed over after a write; an asking of
        // another thread's begins after that and finds it.
        write(p + 7);
        let second = tick();
        // (Not answered by the asking that stands: the kernel is asked.)
        ask_once_end();
        let _ = writes(p, p + 3 * PAGE, false);
        let found = last_noted(p);
        assert!(found > seen, "the write before the second hand-over is not in the journal");
        // Written after the hand-over: the second's asking leaves it to the
        // kernel (nothing new is noted), as it leaves out all it holds.
        write(p + 2 * PAGE + 9);
        ask_once_from(&ranges, second);
        assert_eq!(last_noted(p + 2 * PAGE), seen, "the second's asking asked the kernel again");
        // A landing of ours after that asking: in the journal as it is made.
        write(p + 100);
        wrote(p + 100, 1);
        let landed = last_noted(p);
        assert!(landed > found, "the landing is not in the journal");
        // The next submission handed over after the write asks and sees it.
        let third = tick();
        ask_once_from(&ranges, third);
        assert!(last_noted(p + 2 * PAGE) > seen, "the write after the second hand-over was not seen by the third");
        ask_once_end();
        forget_asked(p, 4 * PAGE);
        FRAME_IN_TEST.set(false);
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// The runtime maps a view and then tells us; a copy's refresh on another
    /// thread can guard it in between. Told, it is the title's to write: a
    /// block left read-only and forgotten would be an access violation in
    /// title code.
    #[test]
    fn a_block_guarded_before_we_were_told_of_its_view_can_be_written() {
        let _one = crate::watch::one_view_test();
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
        };
        // SAFETY: a pagefile section of two blocks, mapped read-write; the
        // view holds it.
        let view = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK);
            CloseHandle(section);
            view
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        // The refresh, then the runtime's word.
        assert!(guard(at, at + 2 * BLOCK).is_some());
        assert!(!writable(at) && !writable(at + BLOCK));
        title_memory_remapped(at, 2 * BLOCK);
        assert!(writable(at) && writable(at + BLOCK));
        // SAFETY: inside the view; a fault would end the process.
        unsafe { ((at + 8) as *mut u8).write_volatile(1) };
        // Looked at again as new, and guarded again.
        assert_eq!(
            guard(at, at + 2 * BLOCK),
            Some((at / PAGE..at / PAGE + 2).collect())
        );
        assert!(!writable(at));
        title_memory_unmapping(at, 2 * BLOCK);
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(view) };
    }

    #[test]
    fn writes_in_partly_committed_view_blocks_are_reported() {
        let _one = crate::watch::one_view_test();
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            SEC_RESERVE, UnmapViewOfFile,
        };

        const SIZE: usize = 3 * BLOCK;
        struct View(MEMORY_MAPPED_VIEW_ADDRESS);
        impl Drop for View {
            fn drop(&mut self) {
                title_memory_unmapping(self.0.Value as usize, SIZE);
                // SAFETY: our view is still mapped.
                unsafe { UnmapViewOfFile(self.0) };
            }
        }
        // SAFETY: a new reserved pagefile section. The view holds its own
        // reference after we close the handle, including on assertion failure.
        let view = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                SIZE as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE);
            CloseHandle(section);
            assert!(!view.Value.is_null());
            View(view)
        };
        let start = view.0.Value as usize;
        let commit = |at: usize, len| {
            // SAFETY: these pages belong to our reserved view.
            let committed = unsafe { VirtualAlloc(at as _, len, MEM_COMMIT, PAGE_READWRITE) };
            assert_eq!(committed as usize, at);
        };
        let early = start + BLOCK + 3 * KERNEL_PAGE;
        let late = start + 2 * BLOCK + 3 * KERNEL_PAGE;
        commit(start, BLOCK);
        commit(early, KERNEL_PAGE);
        let refresh = || guard(start, start + SIZE).unwrap();
        assert_eq!(refresh(), [start / PAGE, early / PAGE, late / PAGE]);
        // The last block is still entirely reserved.
        assert!(!refresh().contains(&(late / PAGE)));

        commit(late, KERNEL_PAGE); // Ordinary commit, without a runtime mapping notification.
        for at in [early, late] {
            assert!(writable(at));
            // SAFETY: each address is inside its committed read-write page.
            unsafe { (at as *mut u8).write_volatile(1) };
        }
        assert_eq!(refresh(), [early / PAGE, late / PAGE]);
    }

    /// Guarded view memory asked about unguarded is not write-watched, and
    /// the kernel is not asked (it would refuse); asked guarded, it is.
    #[test]
    fn guarded_view_memory_asked_unguarded_asks_no_kernel() {
        let _one = crate::watch::one_view_test();
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, UnmapViewOfFile};

        const SIZE: usize = 2 * BLOCK;
        struct View(MEMORY_MAPPED_VIEW_ADDRESS);
        impl Drop for View {
            fn drop(&mut self) {
                title_memory_unmapping(self.0.Value as usize, SIZE);
                // SAFETY: our view is still mapped.
                unsafe { UnmapViewOfFile(self.0) };
            }
        }
        // SAFETY: a new committed pagefile section; the view keeps it after the handle closes.
        let view = unsafe {
            let section = CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, SIZE as u32, std::ptr::null());
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE);
            CloseHandle(section);
            assert!(!view.Value.is_null());
            View(view)
        };
        let start = view.0.Value as usize;
        // Taken once: its blocks are read-only by our hand from here on.
        assert!(writes(start, start + SIZE, true).is_some());
        assert!(guarded(start, start + SIZE));
        #[cfg(feature = "diagnostics")]
        let refused = ASKS[10].load(std::sync::atomic::Ordering::Relaxed);
        assert!(writes(start, start + SIZE, false).is_none(), "not write-watched");
        #[cfg(feature = "diagnostics")]
        assert_eq!(ASKS[10].load(std::sync::atomic::Ordering::Relaxed), refused, "no refused kernel asking");
        assert!(writes(start, start + SIZE, true).is_some(), "guarded, as before");
    }

    /// A range of view memory whose first block is not mapped is a view
    /// all the same: its blocks are reported once, then the ones written
    /// or mapped since.
    #[test]
    fn a_range_that_begins_in_an_unmapped_block_is_guarded() {
        let _one = crate::watch::one_view_test();
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER,
            MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile2,
            VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder of three blocks and a pagefile
        // section of three; the middle block is mapped first.
        let (p, section) = unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                3 * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (3 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            (p, section)
        };
        let map = |block: usize| {
            // SAFETY: splits the placeholder at the block and maps the
            // section's block there.
            let view = unsafe {
                VirtualFree(
                    (p + block * BLOCK) as *mut _,
                    BLOCK,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                );
                MapViewOfFile3(
                    section,
                    GetCurrentProcess(),
                    (p + block * BLOCK) as *const _,
                    (block * BLOCK) as u64,
                    BLOCK,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                )
            };
            assert_eq!(view.Value as usize, p + block * BLOCK);
            view
        };
        let pages = |block: usize| (p + block * BLOCK) / PAGE..(p + (block + 1) * BLOCK) / PAGE;
        let all: Vec<usize> = (0..3).flat_map(pages).collect();
        // Nothing mapped at all: a view with every block absent.
        assert!(is_view(p, p + 3 * BLOCK));
        let middle = map(1);
        title_memory_remapped(p + BLOCK, BLOCK);
        // The range begins in the placeholder, its middle block is a view.
        assert!(is_view(p, p + 3 * BLOCK));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(all));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()), "nothing written since");
        // SAFETY: inside the mapped middle block.
        unsafe { ((p + BLOCK + 8) as *mut u8).write_volatile(1) };
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(1).collect()));
        let first = map(0);
        title_memory_remapped(p, BLOCK);
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(0).collect()));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()));
        // Memory of ours that is no view stays none.
        let mut local = [0u8; 16];
        let at = local.as_mut_ptr() as usize;
        assert!(!is_view(at, at + local.len()));
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our views and placeholder.
        unsafe {
            UnmapViewOfFile2(GetCurrentProcess(), first, MEM_PRESERVE_PLACEHOLDER);
            UnmapViewOfFile2(GetCurrentProcess(), middle, MEM_PRESERVE_PLACEHOLDER);
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// Blocks of a placeholder between views are reported once, then not
    /// again (they cannot be guarded) until the runtime maps them.
    #[test]
    fn unmapped_blocks_are_reported_once_until_mapped() {
        let _one = crate::watch::one_view_test();
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER,
            MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile2,
            VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder of three blocks and a pagefile
        // section of two; block 0 shows the section's first block, as the
        // runtime maps physical pages.
        let (p, section) = unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                3 * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            (p, section)
        };
        let map = |block: usize| {
            // SAFETY: splits the placeholder at the block and maps the
            // section's block there.
            let view = unsafe {
                VirtualFree(
                    (p + block * BLOCK) as *mut _,
                    BLOCK,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                );
                MapViewOfFile3(
                    section,
                    GetCurrentProcess(),
                    (p + block * BLOCK) as *const _,
                    (block * BLOCK) as u64,
                    BLOCK,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                )
            };
            assert_eq!(view.Value as usize, p + block * BLOCK);
            view
        };
        let first = map(0);
        let pages = |block: usize| (p + block * BLOCK) / PAGE..(p + (block + 1) * BLOCK) / PAGE;
        let all: Vec<usize> = (0..3).flat_map(pages).collect();
        assert_eq!(guard(p, p + 3 * BLOCK), Some(all));
        assert_eq!(
            guard(p, p + 3 * BLOCK),
            Some(Vec::new()),
            "nothing written since"
        );
        let second = map(1);
        title_memory_remapped(p + BLOCK, BLOCK);
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(1).collect()));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()));
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our views and placeholder.
        unsafe {
            UnmapViewOfFile2(GetCurrentProcess(), first, MEM_PRESERVE_PLACEHOLDER);
            UnmapViewOfFile2(GetCurrentProcess(), second, MEM_PRESERVE_PLACEHOLDER);
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// A pagefile section mapped twice: two views of the same physical
    /// pages, the second left for the test; the section handle, the two
    /// addresses.
    fn two_views(bytes: usize) -> (usize, usize, usize) {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile,
        };
        // SAFETY: a fresh pagefile section, mapped twice; the views keep
        // the section alive and the handle is closed by the caller.
        unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                bytes as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let one = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize;
            let two = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize;
            assert_ne!(one, 0);
            assert_ne!(two, 0);
            crate::inplace::title_memory_view(one, bytes, section as usize, 0);
            crate::inplace::title_memory_view(two, bytes, section as usize, 0);
            (section as usize, one, two)
        }
    }

    /// The section of [`two_views`] is closed and its views unmapped; the
    /// guard is told they are gone first.
    fn drop_views(section: usize, views: &[usize], bytes: usize) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        for &view in views {
            title_memory_remapped(view, bytes);
            // SAFETY: a view of the section mapped by `two_views`.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: view as *mut _,
                })
            };
        }
        // As the runtime lets go (`xmem.rs`): told before the handle is
        // closed, or a test that gets the number next loses its own view.
        crate::title_memory_section_gone(section);
        // SAFETY: the section's last reference.
        unsafe { CloseHandle(section as *mut std::ffi::c_void) };
    }

    /// The title wrote the pages of a guarded texture through another view
    /// of them: the fault at that view is the guard's to see, and the
    /// guarded view's next check reports the pages written.
    #[test]
    fn a_write_through_another_view_is_reported_at_the_guarded_one() {
        let _one = crate::watch::one_view_test();
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        // The first check takes it in (and every view of its pages).
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        // Writing through the other view faults into the handler, which
        // opens that view and the guarded one: the next check sees it.
        // SAFETY: the second view, read-write once the handler has opened it.
        unsafe { ((other + BLOCK + 8) as *mut u8).write(1) };
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        drop_views(section, &[guarded, other], SIZE);
    }

    /// A view of guarded pages is mapped anew: it is writable, so the
    /// guarded view checks its pages again (and guards the new view).
    #[test]
    fn a_view_mapped_beside_a_guarded_one_makes_it_check_again() {
        let _one = crate::watch::one_view_test();
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        title_memory_remapped(other, SIZE);
        crate::inplace::title_memory_view(other, SIZE, section, 0);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        drop_views(section, &[guarded, other], SIZE);
    }

    use super::test_books::{IN_BOOKS, books};

    /// A view the runtime keeps in its books alone (`TIDEWALK_SOFT_VIEWS`): a
    /// placeholder to the host. It is guarded in the books, on its own and
    /// as another view of a guarded page, so that both it and that view come
    /// clean; a write told of at it, or through the other view, is reported
    /// at both; and made a view of the host's, it and the other view count
    /// as written, and it is guarded as any view from then on.
    #[test]
    fn a_view_in_the_books_alone_is_guarded_there() {
        let _one = crate::watch::one_view_test();
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, MEMORY_MAPPED_VIEW_ADDRESS,
            MapViewOfFile, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile, VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const SIZE: usize = 2 * BLOCK;
        books();
        // SAFETY: a fresh placeholder of two blocks, and a pagefile section
        // of two with one view of the host's.
        let (soft, section, real) = unsafe {
            let soft = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                SIZE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(soft, 0);
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, SIZE as u32, std::ptr::null());
            assert!(!section.is_null());
            let real = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE).Value as usize;
            assert_ne!(real, 0);
            (soft, section, real)
        };
        // As the runtime tells of them: the one in the books first known as
        // such, then told of as mapped.
        IN_BOOKS.lock().unwrap().push((soft, SIZE, 0));
        title_memory_remapped(soft, SIZE);
        crate::inplace::title_memory_view(soft, SIZE, section as usize, 0);
        title_memory_remapped(real, SIZE);
        crate::inplace::title_memory_view(real, SIZE, section as usize, 0);
        let blocks = |at: usize| vec![at / BLOCK, at / BLOCK + 1];
        let block = |at: usize, k: usize| vec![at / BLOCK + k];
        let none = Some(Vec::new());
        // Guarded in the books: told once, then clean, with the host never
        // asked to protect the placeholder (which it refuses).
        assert_eq!(guard(soft, soft + SIZE), Some(blocks(soft)));
        assert_eq!(guard(soft, soft + SIZE), none);
        assert!(guards().absent.range(soft / BLOCK..soft / BLOCK + 2).next().is_none(), "there, as far as the title goes");
        // The view of the host's comes clean beside it.
        assert_eq!(guard(real, real + SIZE), Some(blocks(real)));
        assert_eq!(guard(real, real + SIZE), none);
        assert_eq!(guard(soft, soft + SIZE), none);
        assert!(!writable(real));
        // A write through the view of the host's: reported at both.
        // SAFETY: the view, read-write once the handler has opened it.
        unsafe { ((real + BLOCK + 8) as *mut u8).write_volatile(1) };
        assert_eq!(guard(soft, soft + SIZE), Some(block(soft, 1)));
        assert_eq!(guard(real, real + SIZE), Some(block(real, 1)));
        assert_eq!(guard(soft, soft + SIZE), none);
        assert_eq!(guard(real, real + SIZE), none);
        // A write the runtime tells of at the view in its books (bytes
        // DirectStorage put into the pages): reported at both.
        writing(soft, BLOCK);
        assert_eq!(guard(real, real + SIZE), Some(block(real, 0)));
        assert_eq!(guard(soft, soft + SIZE), Some(block(soft, 0)));
        assert_eq!(guard(real, real + SIZE), none);
        assert_eq!(guard(soft, soft + SIZE), none);
        // The title's CPU touched it: the runtime maps it, read-write, and
        // tells. Both views count as written, whatever was written.
        // SAFETY: the placeholder takes a view of the section.
        let view = unsafe {
            MapViewOfFile3(section, GetCurrentProcess(), soft as *const _, 0, SIZE, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, std::ptr::null_mut(), 0)
        };
        assert_eq!(view.Value as usize, soft);
        IN_BOOKS.lock().unwrap().retain(|view| view.0 != soft);
        title_memory_made_real(soft, SIZE);
        assert!(writable(soft));
        assert_eq!(guard(real, real + SIZE), Some(blocks(real)));
        assert_eq!(guard(soft, soft + SIZE), Some(blocks(soft)));
        assert_eq!(guard(real, real + SIZE), none);
        // A view as any other now: read-only by our hand, and a write
        // through it faults and is reported at both.
        assert!(!writable(soft));
        // SAFETY: the view, read-write once the handler has opened it.
        unsafe { ((soft + 8) as *mut u8).write_volatile(2) };
        assert_eq!(guard(real, real + SIZE), Some(block(real, 0)));
        assert_eq!(guard(soft, soft + SIZE), Some(block(soft, 0)));
        // SAFETY: the bytes went into the section's page.
        assert_eq!(unsafe { ((real + 8) as *const u8).read_volatile() }, 2);
        for at in [soft, real] {
            title_memory_remapped(at, SIZE);
            // SAFETY: our views.
            unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut _ }) };
        }
        // SAFETY: the section's last reference.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(section) };
    }

    /// A write of the runtime's own, told at one view of the pages
    /// (`writing`): the other views' next checks report the pages written.
    #[test]
    fn a_write_told_at_one_view_is_reported_at_the_others() {
        let _one = crate::watch::one_view_test();
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        writing(other + BLOCK, BLOCK);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        // Half a page and the next: both blocks, not just the first's.
        writing(other + BLOCK / 2, BLOCK);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        drop_views(section, &[guarded, other], SIZE);
    }

    /// Both views of the pages are checked, each for a copy of its own
    /// (the title shows one physical page at several addresses, and each
    /// address has its host copy): a write through either is reported at
    /// both, whichever is checked first. Guarding the pages for the first
    /// view's check must not note the second view clean, or its copy would
    /// keep the bytes from before the write.
    #[test]
    fn a_write_is_reported_at_every_checked_view() {
        let _one = crate::watch::one_view_test();
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let pages = |view: usize, block: usize| (view + block * BLOCK) / PAGE;
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 0), pages(one, 1)]));
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 0), pages(two, 1)]), "the second view's first check");
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()), "nothing written yet");
        assert_eq!(guard(two, two + SIZE), Some(Vec::new()), "nothing written yet");
        // SAFETY: the second view, read-write once the handler has opened it.
        unsafe { ((two + BLOCK + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 1)]));
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 1)]), "written through this view, checked second");
        // SAFETY: the first view, as above.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 0)]));
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 0)]), "written through this view, checked second");
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        assert_eq!(guard(two, two + SIZE), Some(Vec::new()));
        drop_views(section, &[one, two], SIZE);
    }

    /// A write opens the view it goes through and no other: the others stay
    /// read-only, are told as written, and take writes of their own.
    #[test]
    fn a_write_opens_the_view_it_goes_through() {
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        let page = |view: usize| view / PAGE;
        for view in [one, two] {
            assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
        }
        // SAFETY (all): a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert!(writable(two) && !writable(one));
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert!(writable(two) && writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        // Written at the view that was left as it was, after the other.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]), "not clean, though never opened");
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        // Of a page that was told at one view, a kernel write to the other
        // finds it open.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert!(!writable(one));
        writing(one, 8);
        assert!(writable(one));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A block the title has just written is not made read-only, and is told
    /// as written at each asking, at every view of it, until it has rested.
    #[test]
    fn a_block_just_written_rests() {
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        let page = one / PAGE;
        let rests = |rests: bool| REST_IN_TEST.set(std::time::Duration::from_secs(if rests { 3600 } else { 0 }));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        rests(true);
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()), "nothing written: as it was");
        // SAFETY (all): a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        for _ in 0..3 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
            assert!(writable(two), "no fault for the next write");
            assert!(writes(two, two + BLOCK, true).is_some() && !published(two, two + BLOCK) && !published(one, one + BLOCK));
            unsafe { ((two + 8) as *mut u8).write(1) };
        }
        rests(false);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A block written again soon after it rested ([`hot`]) rests longer: no
    /// fault for its writes meanwhile, told as written at each asking, at
    /// every view, and guarded again when that is over.
    #[test]
    fn a_block_written_again_and_again_rests_longer() {
        let _one = crate::watch::one_view_test();
        const KEEP: std::time::Duration = std::time::Duration::from_millis(300);
        let (section, one, two) = two_views(BLOCK);
        let page = |view: usize| view / PAGE;
        HOT_IN_TEST.set(KEEP);
        for view in [one, two, one, two] {
            assert!(writes(view, view + BLOCK, true).is_some());
        }
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        // (Not opened lately as far as the guards know: another test's
        // memory may have been at the address.)
        guards().opened.remove(&(two / BLOCK));
        // SAFETY (all): a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        // The first time: guarded again at the next asking (no rest here).
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert!(!writable(two));
        // Written again: it rests.
        unsafe { ((two + 8) as *mut u8).write(2) };
        for _ in 0..3 {
            assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
            assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]), "the other view is not clean while it rests");
            assert!(writable(two) && !writable(one), "no fault for the next write");
            unsafe { ((two + 8) as *mut u8).write(3) };
        }
        std::thread::sleep(KEEP + std::time::Duration::from_millis(50));
        HOT_IN_TEST.set(std::time::Duration::ZERO);
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(two, two + BLOCK), Some(Vec::new()));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// What is put in beside a guard is told at every view, once, and the
    /// block stays read-only; until it has had its share.
    #[test]
    fn what_the_title_puts_in_beside_a_guard_is_told() {
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        crate::title_memory_section(section, BLOCK as u64, true);
        let page = |view: usize| view / PAGE;
        for view in [one, two] {
            assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
        }
        assert!(writes(one, one + BLOCK, true).is_some() && writes(two, two + BLOCK, true).is_some());
        put_count(one / BLOCK).store(0, std::sync::atomic::Ordering::Relaxed);
        let put = |byte: u8| loop {
            // SAFETY: a byte of the section's only page.
            let done = put_beside(one / BLOCK, 1, |delta| unsafe { ((one + 100).wrapping_add(delta) as *mut u8).write(byte) });
            // (Other tests hold changes of mapping.)
            if done != Beside::Cannot {
                return done;
            }
        };
        for round in 1..4 {
            assert_eq!(put(round), Beside::Done);
            // SAFETY: the view the title reads it by.
            assert_eq!(unsafe { ((two + 100) as *const u8).read_volatile() }, round);
            assert!(!writable(one) && !writable(two) && !published(one, one + BLOCK) && !published(two, two + BLOCK));
            for view in [two, one] {
                assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
                assert_eq!(guard(view, view + BLOCK), Some(Vec::new()));
            }
        }
        for _ in 0..crate::titlewrite::MOST {
            assert_eq!(put(9), Beside::Done);
        }
        assert_eq!(put(9), Beside::Full);
        // A refresh between gives it its share again.
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(put(9), Beside::Done);
        // Opened by a fault, it is told by that.
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        // SAFETY: a view, opened by the handler.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(put_beside(one / BLOCK, 1, |_| panic!("it is not guarded")), Beside::Cannot);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// Stores that fault, and copies, as the title makes them: what is there
    /// after, the block's guard and what the next asking says.
    #[test]
    fn stores_and_copies_of_the_title_leave_the_guard() {
        let _one = crate::watch::one_view_test();
        use std::sync::atomic::{AtomicU32, Ordering};
        unsafe extern "system-unwind" fn real(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
            // SAFETY: by the caller.
            unsafe { std::ptr::copy(from, to, n) };
            to
        }
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        crate::title_memory_section(section, SIZE as u64, true);
        let pages = |view: usize| vec![view / PAGE, view / PAGE + 1];
        assert_eq!(guard(one, one + SIZE), Some(pages(one)));
        assert_eq!(guard(two, two + SIZE), Some(pages(two)));
        let copy = crate::titlewrite::import("memcpy", real as *const () as usize);
        crate::titlewrite::ON_IN_TEST.set(true);
        let copy = if copy == real as *const () as usize {
            crate::titlewrite::copy_for_test(real as *const () as usize)
        } else {
            copy
        };
        // SAFETY: of that signature.
        let copy: unsafe extern "system-unwind" fn(*mut u8, *const u8, usize) -> *mut u8 = unsafe { std::mem::transmute(copy) };
        // No change of mapping meanwhile but the other tests' moments of it:
        // a store that meets one opens the block, as before.
        let mut kept = 0;
        let quiet = || {
            while title_memory_reading_now().is_none() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        for round in 1..200u32 {
            quiet();
            // SAFETY (all): words of the view.
            unsafe { ((one + 64) as *mut u32).write_volatile(round) };
            let was = unsafe { AtomicU32::from_ptr((two + 64) as *mut u32) }.fetch_sub(1, Ordering::SeqCst);
            assert_eq!((was, unsafe { ((one + 64) as *const u32).read_volatile() }), (round, round - 1));
            let bytes = vec![round as u8; 3000 + round as usize];
            // Over the end of the first block.
            assert_eq!(unsafe { copy((one + BLOCK - 1000) as *mut u8, bytes.as_ptr(), bytes.len()) } as usize, one + BLOCK - 1000);
            let there = unsafe { std::slice::from_raw_parts((two + BLOCK - 1000) as *const u8, bytes.len()) };
            assert!(there == bytes && unsafe { ((two + BLOCK + 2000 + round as usize) as *const u8).read_volatile() } != round as u8);
            kept += usize::from(!writable(one) && !writable(two));
            for view in [one, two] {
                assert_eq!(guard(view, view + SIZE), Some(pages(view)), "round {round}");
                assert_eq!(guard(view, view + SIZE), Some(Vec::new()), "round {round}");
            }
        }
        assert!(kept > 10, "the guard stayed {kept} times: {:?}", crate::titlewrite::DONE);
        // What is there already is not written: nothing to tell.
        for k in 0..10 {
            // SAFETY (all): as above.
            unsafe { ((one + 64) as *mut u32).write_volatile(198) };
            let same = unsafe { std::slice::from_raw_parts((one + BLOCK - 900) as *const u8, 1500) }.to_vec();
            unsafe { copy((one + BLOCK - 900) as *mut u8, same.as_ptr(), same.len()) };
            assert!(!writable(one) && !writable(two), "{k}");
        }
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        // Many stores to a block: it is opened.
        quiet();
        for k in 0..20 {
            unsafe { ((one + 128 + k * 4) as *mut u32).write_volatile(7) };
        }
        assert!(writable(one));
        crate::titlewrite::ON_IN_TEST.set(false);
        drop_views(section, &[one, two], SIZE);
    }

    /// Of a page taken before, what is taken again is the kernel's pages
    /// written since; where they are not known, all of it.
    #[test]
    fn memory_its_owner_tells_of_is_answered_without_the_kernel() {
        // No memory is there: nothing may ask the kernel or read it.
        let start = 0x7e00_0000_0000usize;
        let len = 4 * PAGE;
        assert!(own(start, len));
        let (first, pages) = writes(start, start + len, false).expect("answered from the journal");
        assert!(pages.is_empty());
        assert!(asked(start + PAGE, start + 2 * PAGE).is_some());
        // A copy that took its pages at `first` holds all of it.
        let at_first = [first; 4].map(std::sync::atomic::AtomicU64::new);
        assert!(nothing_new_single_by(start, start + len, start / PAGE, &at_first, 0).0);

        // Bytes 0x1100..0x2100 of the second page: its parts 1 and 2.
        owner_wrote(start + PAGE + 0x1100, 0x1000);
        let (second, pages) = writes(start, start + len, false).expect("answered from the journal");
        assert_eq!(pages.len(), 1);
        let (page, write) = pages[0];
        assert_eq!(page, start / PAGE + 1);
        assert!(first < write && write < second);
        assert_eq!(parts_written(&[(page, first)]), [0b110]);
        assert!(!nothing_new_single_by(start, start + len, start / PAGE, &at_first, 0).0);
        let at_second = [second; 4].map(std::sync::atomic::AtomicU64::new);
        assert!(nothing_new_single_by(start, start + len, start / PAGE, &at_second, 0).0);

        // A write across two pages is told of both; a range that is only
        // partly owned is not owned.
        owner_wrote(start + 3 * PAGE - 4, 8);
        let (_, pages) = writes(start, start + len, false).expect("answered from the journal");
        assert_eq!(pages.iter().map(|p| p.0 - start / PAGE).collect::<Vec<_>>(), [1, 2, 3]);
        assert!(!owned(start / PAGE + 3, start / PAGE + 5));

        disown(start);
        assert!(!owned(start / PAGE, start / PAGE + 1));
    }

    #[test]
    fn what_is_taken_again_is_what_was_written() {
        let _one = crate::watch::one_view_test();
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        let write = |at: usize| {
            // SAFETY: committed pages of ours.
            unsafe { ((p + at) as *mut u8).write_volatile(1) }
        };
        let tracked = track(p, 4 * PAGE, false).expect("watched");
        // (Other tests' memory was here.)
        (0..4).for_each(|page| write(page * PAGE + 5));
        assert_eq!(tracked.take(p, p + 4 * PAGE), [(p, p + 4 * PAGE)], "never taken");
        assert!(tracked.take(p, p + 4 * PAGE).is_empty());
        write(PAGE + 5000);
        write(PAGE + 8192);
        write(PAGE + 65535);
        write(2 * PAGE);
        assert_eq!(
            tracked.take(p, p + 4 * PAGE),
            [(p + PAGE + 4096, p + PAGE + 3 * 4096), (p + 2 * PAGE - 4096, p + 2 * PAGE + 4096)]
        );
        write(2 * PAGE + 70);
        // Two askings' writes are in what is taken after both.
        assert!(writes(p, p + 4 * PAGE, false).is_some());
        write(2 * PAGE + 9000);
        assert_eq!(tracked.take(p, p + 4 * PAGE), [(p + 2 * PAGE, p + 2 * PAGE + 4096), (p + 2 * PAGE + 8192, p + 2 * PAGE + 12288)]);
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// The frames pages were last landed in.
    #[test]
    fn landed_pages_are_known_by_their_frame() {
        static LANDED: Landed = Landed([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Landed::PIECES]);
        let landed = &LANDED;
        for page in [0, 5, Landed::PAGES - 1, Landed::PAGES, 7 * Landed::PAGES + 3] {
            assert!(!landed.since(page, 0, 100));
            landed.note(page, 100);
            assert!(landed.since(page, 100, 100) && landed.since(page, 0, 100) && landed.since(page, 90, 110));
            assert!(!landed.since(page, 101, 110));
            landed.note(page, 0x1_0000_0005);
            assert!(landed.since(page, 0x1_0000_0000, 0x1_0000_0007) && !landed.since(page, 0x1_0000_0006, 0x1_0000_0007));
            assert!(!landed.since(page + 1, 0, 0x1_0000_0007));
        }
        landed.note(usize::MAX / 4096, 1);
        assert!(!landed.since(usize::MAX / 4096, 0, 1));
    }

    /// The set of blocks against another of the same.
    #[test]
    fn blocks_are_a_set() {
        let (mut set, mut other) = (Blocks::new(), BTreeSet::new());
        let mut seed = 1u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for round in 0..40_000 {
            // About the ends of pieces and words.
            let block = [0, 63, Blocks::IN_PIECE, 3 * Blocks::IN_PIECE - 70][next(4)] + next(140);
            if next(3) == 0 {
                assert_eq!(set.remove(block), other.remove(&block));
            } else {
                assert_eq!(set.insert(block), other.insert(block));
            }
            assert_eq!(set.contains(block), other.contains(&block));
            if round % 64 == 0 {
                let a = [0, 63, Blocks::IN_PIECE, 3 * Blocks::IN_PIECE - 70][next(4)] + next(140);
                let b = a + [next(10), next(300), 2 * Blocks::IN_PIECE + next(100)][next(3)];
                assert!(set.range(a..b).eq(other.range(a..b).copied()), "{a}..{b}");
                assert!(set.range(a..).eq(other.range(a..).copied()) && set.range(..).eq(other.iter().copied()));
                assert!(set.range(a..=b).eq(other.range(a..=b).copied()));
                assert_eq!(set.len(), other.len());
            }
        }
        assert_eq!(set.range(5..usize::MAX).next(), other.range(5..).next().copied());
    }

    /// What is known of a block by its bit is so at every view of its page:
    /// the write through one takes the bits of all.
    #[test]
    fn bits_go_at_every_view() {
        let _one = crate::watch::one_view_test();
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let ask = |at: usize| writes(at, at + SIZE, true).expect("a view");
        for at in [one, two, one, two] {
            ask(at);
        }
        assert!(published(one, one + SIZE) && published(two, two + SIZE));
        let (before, _) = ask(two);
        // SAFETY: the first view, opened by the handler.
        unsafe { ((one + BLOCK + 8) as *mut u8).write(1) };
        assert!(published(one, one + BLOCK) && published(two, two + BLOCK), "the other block is as it was");
        assert!(!published(one + BLOCK, one + SIZE) && !published(two + BLOCK, two + SIZE));
        let told = |at: usize| ask(at).1.iter().find(|w| w.0 == (at + BLOCK) / PAGE).map_or(0, |w| w.1);
        assert!(told(two) > before && told(one) > before);
        drop_views(section, &[one, two], SIZE);
    }

    /// While the kernel writes through one view, the same page at another
    /// is told as written at every asking, and the first is not guarded.
    #[test]
    fn what_the_kernel_writes_through_is_not_guarded_for_another_view() {
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        let page = one / PAGE;
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        let writing = kernel_writing(two, 100);
        for _ in 0..3 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![page]), "the kernel may be writing it");
            assert!(writable(two));
        }
        assert!(!written_since_taken(one, 8), "by whom is not known");
        drop(writing);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert!(!writable(two));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        // SAFETY: opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        drop_views(section, &[one, two], BLOCK);
    }

    /// What shaders wrote, put in past the guards and told at one view, is
    /// told at the others, whose copies have not got it; and so is what we
    /// wrote while a submission's one asking stands.
    #[test]
    fn what_is_put_in_beside_the_guards_is_told_at_every_view() {
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        writes(two, two + BLOCK, true).expect("a view");
        let (before, _) = writes(two, two + BLOCK, true).expect("a view");
        assert!(published(two, two + BLOCK));
        landed_beside(&[one / 4096 + 3], &[(one + 3 * 4096, 16)]);
        let (_, told) = writes(two, two + BLOCK, true).expect("a view");
        assert!(told.iter().any(|w| w.0 == two / PAGE && w.1 > before), "{told:?} after {before}");
        assert!(landed_lately(two + 3 * 4096, 16, 1) && !landed_lately(two + 4 * 4096, 16, 1));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A view is cut in two by the runtime: until that is done, its pages
    /// count as written wherever else they are shown.
    #[test]
    fn a_view_being_split_leaves_its_pages_unguarded_elsewhere() {
        let _one = crate::watch::one_view_test();
        const SIZE: usize = 3 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let pages: Vec<usize> = (0..3).map(|k| one / PAGE + k).collect();
        assert_eq!(guard(one, one + SIZE), Some(pages.clone()));
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        let changing = title_memory_remapping();
        title_memory_splitting(two, SIZE);
        title_memory_unmapping(two, SIZE);
        for _ in 0..2 {
            assert_eq!(guard(one, one + SIZE), Some(pages.clone()), "written through the part that stays");
        }
        // The first and last page stay mapped.
        for k in [0, 2] {
            title_memory_remapped(two + k * BLOCK, BLOCK);
            crate::inplace::title_memory_view(two + k * BLOCK, BLOCK, section, (k * BLOCK) as u64);
        }
        drop(changing);
        assert_eq!(guard(one, one + SIZE), Some(pages));
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        assert!(!writable(two) && writable(two + BLOCK) && !writable(two + 2 * BLOCK));
        drop_views(section, &[one, two], SIZE);
    }

    /// A page shown in more than `MANY_VIEWS` views is guarded at each by
    /// itself: the others stay writable, and nothing looks through them all.
    #[test]
    fn a_page_of_many_views_is_guarded_one_view_at_a_time() {
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        let filler = one + (1 << 45);
        for n in 0..MANY_VIEWS {
            crate::inplace::title_memory_view(filler + n * BLOCK, BLOCK, section, 0);
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![one / PAGE]));
        assert!(writable(two), "another view of it is left alone");
        // SAFETY: the guarded view, opened by the handler.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![one / PAGE]));
        title_memory_remapped(filler, MANY_VIEWS * BLOCK);
        drop_views(section, &[one, two], BLOCK);
    }

    /// A write or mapping that runs past the end of the address space (a
    /// title's `fread` with a huge count) covers up to the end; the sum used
    /// to overflow. Up there no test has guarded blocks.
    #[test]
    fn ranges_past_the_address_space_end_do_not_overflow() {
        let _one = crate::watch::one_view_test();
        let top = usize::MAX - 16;
        writing(top, PAGE);
        title_memory_remapped(top, usize::MAX);
    }

    /// The tests above whose writes fault, with faults that take no lock
    /// (`TIDEWALK_FAULT_UNLOCKED`): every asking says what it said. (Not
    /// `what_the_kernel_writes_through_is_not_guarded_for_another_view` nor
    /// `a_range_that_begins_in_an_unmapped_block_is_guarded`: run this late,
    /// while the tests of many askers change mappings, their first asking
    /// meets another test's change at an address used again now and then:
    /// 4 and 1 of 100 runs failed so, and with every fault under the lock
    /// 2 and 0.)
    #[test]
    fn faults_that_take_no_lock_tell_the_same() {
        let _one = crate::watch::one_view_test();
        UNLOCKED_IN_TEST.set(true);
        a_write_through_another_view_is_reported_at_the_guarded_one();
        a_write_is_reported_at_every_checked_view();
        a_write_opens_the_view_it_goes_through();
        a_block_just_written_rests();
        what_the_title_puts_in_beside_a_guard_is_told();
        stores_and_copies_of_the_title_leave_the_guard();
        bits_go_at_every_view();
        a_page_of_many_views_is_guarded_one_view_at_a_time();
        UNLOCKED_IN_TEST.set(false);
    }

    /// A fault that looks at its block only after another opened it, and
    /// that was settled, finds it writable: the guard taken since stays.
    #[test]
    fn a_late_fault_leaves_the_guard_taken_since_one_view() {
        use std::sync::atomic::Ordering::SeqCst;
        let (section, one, two) = two_views(BLOCK);
        let b = one / BLOCK;
        assert_eq!(guard(one, one + BLOCK), Some(vec![b]));
        // The fault looked while another's opening was being settled: the
        // block was writable, and is guarded again before this is settled.
        assert!(!OPENING.swap_on(b));
        {
            let mut opened = OPENED.lock().unwrap();
            opened.push(Opened { block: b, at: std::time::Instant::now(), others: Vec::new(), hot: None, took: false });
            TO_SETTLE.store(opened.len(), SeqCst);
        }
        {
            let g = guards();
            assert!(g.protected.contains(b) && PROTECTED.any(b, b + 1) && !OPENING.any(b, b + 1));
        }
        assert!(!writable(one));
        // SAFETY: the guarded view: the handler opens it.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![b]));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A fault that takes no lock opens the view it came through, and tells
    /// the page's other views as written: by their bits at once, and at
    /// every asking until the next holder of the guards' lock has settled
    /// it, which leaves no bit of it behind. Neither view is guarded again
    /// before that.
    #[test]
    fn a_fault_that_takes_no_lock_is_settled_by_the_next_holder() {
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        let block = |view: usize| view / BLOCK;
        for view in [one, two, one, two] {
            assert!(writes(view, view + BLOCK, true).is_some());
        }
        assert!(published(one, one + BLOCK) && published(two, two + BLOCK));
        UNLOCKED_IN_TEST.set(true);
        // SAFETY: a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        UNLOCKED_IN_TEST.set(false);
        assert!(writable(two) && !writable(one));
        assert!(!published(one, one + BLOCK) && !published(two, two + BLOCK));
        {
            // Settled by whoever took the lock first: this, or another
            // test's thread.
            let g = guards();
            assert!(!unsettled(block(one), block(one) + 1) && !unsettled(block(two), block(two) + 1));
            assert!(!g.protected.contains(block(two)) && !g.clean.contains(block(two)) && !g.clean.contains(block(one)));
            assert!(g.protected.contains(block(one)) && !PROTECTED.any(block(two), block(two) + 1));
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        assert_eq!(guard(two, two + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A late entry of a fault that found the block already writable must not
    /// undo a guard taken since: the block stays read-only with its PROTECTED
    /// bit and clean notes, and the title's next write still faults into the
    /// handler and is reported at the next asking. The other view the fault
    /// told as written keeps its guard notes too.
    #[test]
    fn a_late_fault_leaves_the_guard_taken_since() {
        let (section, one, two) = two_views(BLOCK);
        let block = |view: usize| view / BLOCK;
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
        assert!(!writable(one) && !writable(two));
        {
            let g = guards();
            assert!(g.protected.contains(block(one)) && g.protected.contains(block(two)));
            assert!(g.clean.contains(block(one)) && g.clean.contains(block(two)));
        }
        assert!(PROTECTED.any(block(one), block(one) + 1) && PROTECTED.any(block(two), block(two) + 1));
        assert!(!OPENING.any(block(two), block(two) + 1) && !unsettled(block(two), block(two) + 1));

        // The entry of a fault that found the block already writable, settled
        // after this guard was taken: its own VirtualProtect did not change
        // the protection, so the memory is still read-only. As `open_unlocked`
        // does, tell the other view as written and mark both views beside a
        // guard, clearing PUBLISHED, before queuing the entry.
        assert!(!OPENING.swap_on(block(two)));
        TOLD.set(block(one));
        BESIDE.set(block(one));
        BESIDE.set(block(two));
        PUBLISHED.clear(block(one));
        PUBLISHED.clear(block(two));
        {
            let mut opened = OPENED.lock().unwrap();
            opened.push(Opened { block: block(two), at: std::time::Instant::now(), others: vec![block(one)], hot: None, took: false });
            TO_SETTLE.store(opened.len(), std::sync::atomic::Ordering::SeqCst);
        }
        assert!(unsettled(block(one), block(one) + 1));
        assert!(unsettled(block(two), block(two) + 1));
        assert!(!writable(two));
        {
            // Whoever takes the lock next settles it: only this entry's bits
            // go; the guard taken since keeps its notes at both views.
            let g = guards();
            assert!(g.protected.contains(block(two)) && g.clean.contains(block(two)));
            assert!(g.protected.contains(block(one)) && g.clean.contains(block(one)));
            assert!(PROTECTED.any(block(two), block(two) + 1) && PROTECTED.any(block(one), block(one) + 1));
            assert!(!TOLD.any(block(one), block(one) + 1));
            assert!(!unsettled(block(one), block(one) + 1));
            assert!(!OPENING.any(block(two), block(two) + 1) && !unsettled(block(two), block(two) + 1));
        }
        assert!(!writable(one) && !writable(two), "the guard taken since is still there");

        // The block is still ours: a genuine fault opens it, and the next
        // asking reports it once and then nothing.
        UNLOCKED_IN_TEST.set(true);
        // SAFETY: the guarded view, opened by the handler.
        unsafe { ((two + 16) as *mut u8).write(2) };
        UNLOCKED_IN_TEST.set(false);
        assert!(writable(two));
        {
            let g = guards();
            assert!(!g.protected.contains(block(two)) && !PROTECTED.any(block(two), block(two) + 1));
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// What the holders of the lock do with a block a fault is opening
    /// without it, before that is settled: it is told as written and left as
    /// it is, and another view of its page is not counted read-only for it,
    /// nor noted clean or published. Settled, all is as after a fault.
    #[test]
    fn an_unsettled_block_is_told_and_left_alone() {
        let _one = crate::watch::one_view_test();
        use std::sync::atomic::Ordering::SeqCst;
        let (section, one, two) = two_views(BLOCK);
        let block = |view: usize| view / BLOCK;
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
        // As the fault does it, up to where it changes the protection.
        assert!(!OPENING.swap_on(block(two)));
        for view in [one, two] {
            BESIDE.set(block(view));
            PUBLISHED.clear(block(view));
        }
        TOLD.set(block(one));
        for _ in 0..2 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
            assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
            assert!(writes(one, one + BLOCK, true).is_some() && !published(one, one + BLOCK));
            assert!(writes(two, two + BLOCK, true).is_some() && !published(two, two + BLOCK));
            assert!(!writable(two) && !writable(one), "nothing changed");
        }
        assert!(!protect_alias(&mut guards(), block(two)), "being opened: no guard for another view");
        // The rest of the fault: the view is writable, and the next holder of
        // the lock settles it.
        let mut old = 0;
        // SAFETY: a block we made read-only.
        unsafe { windows_sys::Win32::System::Memory::VirtualProtect(two as *const _, BLOCK, PAGE_READWRITE, &mut old) };
        {
            let mut opened = OPENED.lock().unwrap();
            opened.push(Opened { block: block(two), at: std::time::Instant::now(), others: vec![block(one)], hot: None, took: true });
            TO_SETTLE.store(opened.len(), SeqCst);
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert!(!unsettled(block(one), block(one) + 1) && !unsettled(block(two), block(two) + 1));
        assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        assert_eq!(guard(two, two + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// Guards armed outside the guards' lock (`TIDEWALK_ARM_OUTSIDE`): a write
    /// before the protection call is in memory for the copy after the
    /// asking, and one after the call, before the blocks are noted clean,
    /// faults and is told at the next asking.
    #[test]
    fn a_write_while_a_guard_is_armed_outside_the_lock_is_seen() {
        static AT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        fn hook(after: bool) {
            let at = AT.load(std::sync::atomic::Ordering::SeqCst);
            // SAFETY: a word of the test's view; writable before the call,
            // opened by the handler after it.
            unsafe { ((at + if after { 16 } else { 8 }) as *mut u8).write_volatile(if after { 2 } else { 1 }) };
        }
        let (section, one, two) = two_views(BLOCK);
        let block = one / BLOCK;
        AT.store(one, std::sync::atomic::Ordering::SeqCst);
        OUTSIDE_IN_TEST.set(true);
        ARM_HOOK.set(Some(hook));
        assert_eq!(guard(one, one + BLOCK), Some(vec![block]));
        ARM_HOOK.set(None);
        // SAFETY: the view, readable.
        assert_eq!(unsafe { [((one + 8) as *const u8).read_volatile(), ((one + 16) as *const u8).read_volatile()] }, [1, 2]);
        assert!(!ARMING.any(block, block + 1));
        assert_eq!(guard(one, one + BLOCK), Some(vec![block]), "written after the call: not clean");
        assert!(!writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        OUTSIDE_IN_TEST.set(false);
        drop_views(section, &[one, two], BLOCK);
    }

    /// The tests above whose guards are armed, with guards armed outside the
    /// guards' lock (`TIDEWALK_ARM_OUTSIDE`): every asking says what it said.
    #[test]
    fn guards_armed_outside_the_lock_tell_the_same() {
        OUTSIDE_IN_TEST.set(true);
        a_write_through_another_view_is_reported_at_the_guarded_one();
        a_write_is_reported_at_every_checked_view();
        a_write_opens_the_view_it_goes_through();
        a_block_just_written_rests();
        bits_go_at_every_view();
        a_fault_that_takes_no_lock_is_settled_by_the_next_holder();
        OUTSIDE_IN_TEST.set(false);
    }

    /// Another view of a guarded block made read-only after the guards' lock
    /// is let go (`TIDEWALK_COVER_LATER`): a write through it before its call
    /// is in memory for the copy after the asking; one after the call faults
    /// and is told at the guarded view's next asking.
    #[test]
    fn a_write_through_a_view_covered_later_is_told() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        static AT: AtomicUsize = AtomicUsize::new(0);
        fn hook() {
            // SAFETY: a word of the test's other view, writable before its call.
            unsafe { ((AT.load(SeqCst) + 8) as *mut u8).write_volatile(1) };
        }
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        let block = one / BLOCK;
        AT.store(two, SeqCst);
        LATER_IN_TEST.set(true);
        COVER_HOOK.set(Some(hook));
        assert_eq!(guard(one, one + BLOCK), Some(vec![block]));
        COVER_HOOK.set(None);
        // SAFETY: the view, readable.
        assert_eq!(unsafe { ((one + 8) as *const u8).read_volatile() }, 1, "the call was not left to the letting go");
        assert!(!ARMING.any(two / BLOCK, two / BLOCK + 1) && !writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()), "written before the call: in memory for the copy");
        // SAFETY: the other view, opened by the handler.
        unsafe { ((two + 16) as *mut u8).write_volatile(2) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![block]), "written through the other view after its call");
        assert!(!writable(two));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        LATER_IN_TEST.set(false);
        drop_views(section, &[one, two], BLOCK);
    }

    /// The tests above with guards of two views, the other views made
    /// read-only after the lock is let go (`TIDEWALK_COVER_LATER`): every
    /// asking says what it said.
    #[test]
    fn views_covered_later_tell_the_same() {
        LATER_IN_TEST.set(true);
        a_write_through_another_view_is_reported_at_the_guarded_one();
        a_write_is_reported_at_every_checked_view();
        a_write_opens_the_view_it_goes_through();
        a_block_just_written_rests();
        bits_go_at_every_view();
        a_fault_that_takes_no_lock_is_settled_by_the_next_holder();
        LATER_IN_TEST.set(false);
    }

    /// A run of a view in the runtime's books alone and a view of the host's
    /// beside it (`TIDEWALK_ARM_SOFT_OUTSIDE`): the block in the books is
    /// guarded there under the lock, the other outside it. Between the read
    /// of the books and the protection call the view in the books is made
    /// real and the other written: that write is in memory for the copy, one
    /// after the call is told at the next asking, and the view made real
    /// counts as written and is guarded as any view after.
    #[test]
    fn a_run_beside_a_view_in_the_books_alone_is_armed_outside_the_lock() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER,
            MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile, VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        static AT: AtomicUsize = AtomicUsize::new(0);
        static SECTION: AtomicUsize = AtomicUsize::new(0);
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn hook(after: bool) {
            let at = AT.load(SeqCst);
            if !after {
                // The title's CPU touched the view in the books: the runtime
                // maps it, read-write, and tells (with the lock let go).
                // SAFETY: the test's placeholder takes a view of its section.
                let view = unsafe {
                    MapViewOfFile3(SECTION.load(SeqCst) as _, GetCurrentProcess(), at as *const _, 0, BLOCK, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, std::ptr::null_mut(), 0)
                };
                assert_eq!(view.Value as usize, at);
                IN_BOOKS.lock().unwrap().retain(|view| view.0 != at);
                title_memory_made_real(at, BLOCK);
            }
            // SAFETY: a word of the view of the host's; writable before the
            // call, opened by the handler after it.
            unsafe { ((at + BLOCK + if after { 16 } else { 8 }) as *mut u8).write_volatile(if after { 2 } else { 1 }) };
            CALLS.fetch_add(1, SeqCst);
        }
        books();
        // SAFETY: a fresh placeholder of two blocks split in two, the second
        // a view of the second block of a pagefile section of two.
        let (at, section) = unsafe {
            let at = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                2 * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(at, 0);
            assert_ne!(VirtualFree(at as *mut _, BLOCK, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER), 0);
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (2 * BLOCK) as u32, std::ptr::null());
            assert!(!section.is_null());
            let real = MapViewOfFile3(
                section,
                GetCurrentProcess(),
                (at + BLOCK) as *const _,
                BLOCK as u64,
                BLOCK,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            );
            assert_eq!(real.Value as usize, at + BLOCK);
            (at, section)
        };
        IN_BOOKS.lock().unwrap().push((at, BLOCK, 0));
        title_memory_remapped(at, 2 * BLOCK);
        crate::inplace::title_memory_view(at, BLOCK, section as usize, 0);
        crate::inplace::title_memory_view(at + BLOCK, BLOCK, section as usize, BLOCK as u64);
        let both = Some(vec![at / BLOCK, at / BLOCK + 1]);
        AT.store(at, SeqCst);
        SECTION.store(section as usize, SeqCst);
        SOFT_OUTSIDE_IN_TEST.set(true);
        ARM_HOOK.set(Some(hook));
        assert_eq!(guard(at, at + 2 * BLOCK), both);
        ARM_HOOK.set(None);
        assert_eq!(CALLS.load(SeqCst), 2, "the view of the host's armed outside the lock");
        assert!(!ARMING.any(at / BLOCK, at / BLOCK + 2));
        // SAFETY: the view, readable.
        assert_eq!(unsafe { [((at + BLOCK + 8) as *const u8).read_volatile(), ((at + BLOCK + 16) as *const u8).read_volatile()] }, [1, 2]);
        // Made real after the books were read, and written after the call:
        // neither is clean.
        assert_eq!(guard(at, at + 2 * BLOCK), both);
        assert!(!writable(at) && !writable(at + BLOCK));
        assert_eq!(guard(at, at + 2 * BLOCK), Some(Vec::new()));
        // A view as any other now: a write through it faults and is told.
        // SAFETY: the view, read-write once the handler has opened it.
        unsafe { ((at + 8) as *mut u8).write_volatile(3) };
        assert_eq!(guard(at, at + 2 * BLOCK), Some(vec![at / BLOCK]));
        SOFT_OUTSIDE_IN_TEST.set(false);
        for view in [at, at + BLOCK] {
            title_memory_remapped(view, BLOCK);
            // SAFETY: our views.
            unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ }) };
        }
        crate::title_memory_section_gone(section as usize);
        // SAFETY: the section's last reference.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(section) };
    }

    /// The tests of views in the books alone and of guards armed outside the
    /// lock, with runs of views in the books armed outside it too
    /// (`TIDEWALK_ARM_SOFT_OUTSIDE`): every asking says what it said.
    #[test]
    fn soft_runs_armed_outside_the_lock_tell_the_same() {
        SOFT_OUTSIDE_IN_TEST.set(true);
        a_view_in_the_books_alone_is_guarded_there();
        a_write_while_a_guard_is_armed_outside_the_lock_is_seen();
        guards_armed_outside_the_lock_tell_the_same();
        SOFT_OUTSIDE_IN_TEST.set(false);
    }

    /// The tests of views in the books alone, with the books read only once
    /// a run is armed (`TIDEWALK_GUARDS_LEAN`), under the lock and outside it:
    /// every asking says what it said.
    #[test]
    fn books_read_when_a_run_is_armed_tell_the_same() {
        LEAN_IN_TEST.set(true);
        a_view_in_the_books_alone_is_guarded_there();
        OUTSIDE_IN_TEST.set(true);
        a_view_in_the_books_alone_is_guarded_there();
        OUTSIDE_IN_TEST.set(false);
        LEAN_IN_TEST.set(false);
    }

    /// `TIDEWALK_GUARDS_WHO`: a place keeps its slot, others get their own,
    /// and past the last one they share it.
    #[cfg(feature = "diagnostics")]
    #[test]
    fn places_the_guards_are_taken_at_keep_their_slots() {
        // (A table of its own: the real one is the other tests' too.)
        let places = [const { std::sync::atomic::AtomicU64::new(0) }; super::WHO_SITES];
        let site = |n: u64| super::who_site_in(&places, (1_000 + n) << 32 | 7);
        let first = site(0);
        assert_eq!(site(0), first);
        assert_ne!(site(1), first);
        let slots: Vec<usize> = (2..super::WHO_SITES as u64 + 4).map(site).collect();
        assert_eq!(slots.last(), Some(&(super::WHO_SITES - 1)));
        assert_eq!(places[super::WHO_SITES - 1].load(std::sync::atomic::Ordering::Relaxed), u64::MAX);
        assert_eq!(site(0), first);
    }

    /// `TIDEWALK_GUARDS_WHO`: takes of the guards' lock count at the line of
    /// whoever called [`guards`] or [`guards_timed`], not inside them.
    #[cfg(feature = "diagnostics")]
    #[test]
    fn takes_of_the_guards_count_where_they_are_called() {
        let lines = |line: u32| super::GUARDS_WHO_AT.iter().any(|at| at.load(std::sync::atomic::Ordering::Relaxed) >> 32 == u64::from(line));
        super::WHO_IN_TEST.set(true);
        let (one, two) = (line!() + 1, line!() + 2);
        drop(guards());
        drop(super::guards_timed());
        super::WHO_IN_TEST.set(false);
        assert!(lines(one) && lines(two), "lines {one} and {two}");
    }

    /// `TIDEWALK_GUARDS_SPIN`: a lock that is free is had at once, one held
    /// past the spin is not, and one let go while spinning is had.
    #[test]
    fn a_spin_gets_the_lock_only_if_it_is_let_go_in_time() {
        use std::time::Duration;
        let lock = std::sync::Mutex::new(0u32);
        assert!(super::spin_for(&lock, Duration::ZERO).is_none(), "no spin, no try");
        assert!(super::spin_for(&lock, Duration::from_micros(50)).is_some());
        let (held, let_go) = (std::sync::Barrier::new(2), std::sync::Barrier::new(2));
        std::thread::scope(|s| {
            s.spawn(|| {
                let g = lock.lock().unwrap();
                held.wait();
                let_go.wait();
                std::thread::sleep(Duration::from_millis(2));
                drop(g);
            });
            held.wait();
            assert!(super::spin_for(&lock, Duration::from_micros(50)).is_none(), "held throughout");
            let_go.wait();
            assert!(super::spin_for(&lock, Duration::from_secs(5)).is_some(), "let go while spinning");
        });
    }

    /// Threads write the same guarded blocks at once, through both views of
    /// their pages, most with faults that take no lock: one opens a block, the
    /// others go on behind it, and the asking at each view after the writes
    /// tells them.
    #[test]
    fn faults_at_once_on_one_block_all_go_on() {
        let _one = crate::watch::one_view_test();
        const THREADS: usize = 8;
        const ROUNDS: usize = 100;
        let (section, one, two) = two_views(2 * BLOCK);
        let barrier = std::sync::Barrier::new(THREADS + 1);
        let mut missed = None;
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let barrier = &barrier;
                s.spawn(move || {
                    UNLOCKED_IN_TEST.set(t % 4 != 3);
                    for round in 0..ROUNDS {
                        barrier.wait();
                        let view = if (round + t) % 3 == 0 { two } else { one };
                        // SAFETY: a word of a view, this thread's own.
                        unsafe { ((view + round % 2 * BLOCK + t * 8) as *mut u64).write_volatile(round as u64) };
                        barrier.wait();
                    }
                });
            }
            let mut last = [[0u64; 2]; 2];
            for round in 0..ROUNDS {
                barrier.wait();
                barrier.wait();
                let k = round % 2;
                for (v, view) in [one, two].into_iter().enumerate() {
                    let (now, written) = writes(view, view + 2 * BLOCK, true).expect("a view");
                    let number = written.iter().find(|w| w.0 == view / PAGE + k).map_or(0, |w| w.1);
                    // (Not asserted here: the writers would wait at the
                    // barrier for good.)
                    if number <= last[v][k] && missed.is_none() {
                        missed = Some(format!("round {round}, view {v}: {number} is not after {}", last[v][k]));
                    }
                    last[v] = [now; 2];
                }
            }
        });
        assert_eq!(missed, None);
        drop_views(section, &[one, two], 2 * BLOCK);
    }
}

#[cfg(test)]
mod mapping_tests {
    use super::{title_memory_reading, title_memory_remapping};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    /// A change of mapping waits for a read in place that is under way, and
    /// a read in place waits for a change of mapping.
    #[test]
    fn reads_in_place_and_remappings_wait_for_each_other() {
        let _one = crate::watch::one_view_test();
        // A reader holds; the change does not begin until it lets go.
        let changed = Arc::new(AtomicBool::new(false));
        let reading = title_memory_reading();
        let (began, wait) = mpsc::channel();
        let change = {
            let changed = changed.clone();
            std::thread::spawn(move || {
                began.send(()).unwrap();
                let _changing = title_memory_remapping();
                changed.store(true, Ordering::SeqCst);
            })
        };
        wait.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!changed.load(Ordering::SeqCst), "the mapping changed under a read in place");
        drop(reading);
        change.join().unwrap();
        assert!(changed.load(Ordering::SeqCst));
        // A change holds; the read does not begin until it is done.
        let read = Arc::new(AtomicBool::new(false));
        let changing = title_memory_remapping();
        let (began, wait) = mpsc::channel();
        let reader = {
            let read = read.clone();
            std::thread::spawn(move || {
                began.send(()).unwrap();
                let _reading = title_memory_reading();
                read.store(true, Ordering::SeqCst);
            })
        };
        wait.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!read.load(Ordering::SeqCst), "a read in place began during a change of mapping");
        drop(changing);
        reader.join().unwrap();
        assert!(read.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod many_askers_tests {
    use super::{PAGE, writes};
    use windows_sys::Win32::System::Memory::*;

    /// Threads that write pages and ask about overlapping ranges at the same
    /// time: whoever wrote a page before asking is told of that write (by
    /// its own asking or by one that took the kernel's answer before it).
    #[test]
    fn no_write_is_lost_between_askers() {
        let _one = crate::watch::one_view_test();
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        const PAGES: usize = 48;
        const THREADS: usize = 8;
        // SAFETY: a reservation of our own, freed at the end.
        let at = unsafe {
            VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert!(at != 0 && at.is_multiple_of(PAGE));
        std::thread::scope(|s| {
            for t in 0..THREADS {
                s.spawn(move || {
                    let mut last = [0u64; PAGES];
                    let mut seed = t as u64 * 7919 + 1;
                    let mut next = |n: usize| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (seed >> 33) as usize % n
                    };
                    for _ in 0..4000 {
                        let page = next(PAGES);
                        let from = page - next(page.min(12) + 1);
                        let to = page + 1 + next((PAGES - page).min(12));
                        // SAFETY: committed memory of ours; what the racing
                        // writers leave in it does not matter.
                        unsafe { ((at + page * PAGE + t * 8) as *mut u64).write_volatile(1) };
                        let (now, written) = writes(at + from * PAGE, at + to * PAGE, false).expect("write-watched");
                        let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                        assert!(number > last[page], "page {page}: {number} is not after {}", last[page]);
                        for l in &mut last[from..to] {
                            *l = now;
                        }
                    }
                });
            }
        });
        // SAFETY: the reservation made above.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    /// The same of view memory, which is guarded: what its bits answer
    /// misses no write either, however often blocks are opened and guarded
    /// again between.
    #[test]
    fn no_write_to_views_is_lost_between_askers() {
        let _one = crate::watch::one_view_test();
        writes_to_views_are_not_lost::<1>(0, 0);
    }

    /// The same with blocks that rest after a write ([`super::rest`]).
    #[test]
    fn no_write_to_resting_views_is_lost_between_askers() {
        let _one = crate::watch::one_view_test();
        writes_to_views_are_not_lost::<1>(50, 0);
        writes_to_views_are_not_lost::<3>(50, 0);
    }

    /// The same of pages shown at three addresses, each of which has copies
    /// of its own: a write through any of them, or put past the guards, is
    /// told at all. A fourth view comes and goes meanwhile, and is written
    /// too. (The first assertion fails within a few rounds if a guard holds
    /// for one address only, `TIDEWALK_VIEW_GUARD=0`.)
    #[test]
    fn no_write_through_another_view_is_lost_between_askers() {
        let _one = crate::watch::one_view_test();
        writes_to_views_are_not_lost::<3>(0, 0);
    }

    /// The same with write faults that take no lock (`TIDEWALK_FAULT_UNLOCKED`):
    /// on every thread, and on half of them while the others take it, of one
    /// view and of three, resting and not.
    #[test]
    fn no_write_is_lost_when_faults_take_no_lock() {
        let _one = crate::watch::one_view_test();
        const ALL: u32 = u32::MAX;
        const HALF: u32 = 0x5555_5555;
        writes_to_views_are_not_lost::<1>(0, ALL);
        writes_to_views_are_not_lost::<3>(0, ALL);
        writes_to_views_are_not_lost::<3>(0, HALF);
        writes_to_views_are_not_lost::<1>(50, HALF);
        writes_to_views_are_not_lost::<3>(50, ALL);
    }

    /// The same with guards armed outside the guards' lock
    /// (`TIDEWALK_ARM_OUTSIDE`) on every thread, with faults under it and not.
    #[test]
    fn no_write_is_lost_when_guards_are_armed_outside_the_lock() {
        writes_to_views_are_not_lost_with::<1>(0, 0, true);
        writes_to_views_are_not_lost_with::<3>(0, 0, true);
        writes_to_views_are_not_lost_with::<3>(50, 0x5555_5555, true);
        writes_to_views_are_not_lost_with::<3>(0, u32::MAX, true);
    }

    fn writes_to_views_are_not_lost<const VIEWS: usize>(rest: u64, unlocked: u32) {
        writes_to_views_are_not_lost_with::<VIEWS>(rest, unlocked, false);
    }

    /// `unlocked`: a bit for each writing thread whose faults take no lock;
    /// the one that maps a view and writes it has the top bit. `outside`:
    /// every thread arms guards outside the lock.
    fn writes_to_views_are_not_lost_with<const VIEWS: usize>(rest: u64, unlocked: u32, outside: bool) {
        let rest = std::time::Duration::from_micros(rest);
        const PAGES: usize = 12;
        const THREADS: usize = 8;
        // SAFETY: views of a section of our own.
        let (section, all): (usize, [usize; VIEWS]) = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (PAGES * PAGE) as u32,
                std::ptr::null(),
            );
            crate::title_memory_section(section as usize, (PAGES * PAGE) as u64, true);
            let all = std::array::from_fn(|_| {
                let at = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGES * PAGE).Value as usize;
                assert!(at != 0 && at.is_multiple_of(PAGE));
                super::title_memory_remapped(at, PAGES * PAGE);
                crate::title_memory_view(at, PAGES * PAGE, section as usize, 0);
                at
            });
            (section as usize, all)
        };
        let by_bits = std::sync::atomic::AtomicUsize::new(0);
        let past = std::sync::atomic::AtomicUsize::new(0);
        let title_beside = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            if VIEWS > 1 {
                s.spawn(move || {
                    super::REST_IN_TEST.set(rest);
                    super::UNLOCKED_IN_TEST.set(unlocked >> 31 != 0);
                    super::OUTSIDE_IN_TEST.set(outside);
                    let mut last = [0u64; VIEWS];
                    for round in 0..300usize {
                        let (page, asked) = (round * 5 % PAGES, round % VIEWS);
                        // SAFETY (all): a view of one page of the section,
                        // this thread's alone.
                        let one = unsafe {
                            MapViewOfFile(section as _, FILE_MAP_WRITE, 0, (page * PAGE) as u32, PAGE).Value as usize
                        };
                        assert_ne!(one, 0);
                        super::title_memory_remapped(one, PAGE);
                        crate::title_memory_view(one, PAGE, section, (page * PAGE) as u64);
                        unsafe { ((one + THREADS * 8) as *mut u64).write_volatile(round as u64) };
                        let (now, written) =
                            writes(all[asked] + page * PAGE, all[asked] + (page + 1) * PAGE, true).expect("a view");
                        let number = written.first().map_or(0, |w| w.1);
                        assert!(number > last[asked], "page {page}, through a new view: {number} is not after {}", last[asked]);
                        last[asked] = now.max(last[asked]);
                        {
                            let _changing = super::title_memory_remapping();
                            super::title_memory_unmapping(one, PAGE);
                        }
                        // Let go of once the change is done: an address freed
                        // during it is another test's next view, which the
                        // guards would leave alone as still changing. (The
                        // runtime maps into placeholders of its own.)
                        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: one as *mut _ }) };
                        last = [last[asked]; VIEWS];
                    }
                });
            }
            for t in 0..THREADS {
                let (by_bits, past, title_beside) = (&by_bits, &past, &title_beside);
                s.spawn(move || {
                    super::REST_IN_TEST.set(rest);
                    super::UNLOCKED_IN_TEST.set(unlocked >> t & 1 != 0);
                    super::OUTSIDE_IN_TEST.set(outside);
                    let mut last = [[0u64; PAGES]; VIEWS];
                    let mut seed = t as u64 * 7919 + 1;
                    let mut next = |n: usize| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (seed >> 33) as usize % n
                    };
                    for _ in 0..500 {
                        let page = next(PAGES);
                        let from = page - next(page.min(3) + 1);
                        let to = page + 1 + next((PAGES - page).min(3));
                        // Written through one view, asked about at another.
                        let (through, asked) = (all[next(VIEWS)], next(VIEWS));
                        #[allow(unused_assignments)]
                        let mut how = 0;
                        let (at, last) = (all[asked], &mut last[asked]);
                        if next(4) != 0 {
                            // As in the test above, or after a word of ours,
                            // or past the guard.
                            let word = through + page * PAGE + t * 8;
                            // SAFETY (both): as above.
                            // (Waited for: other tests hold changes of mapping.)
                            // (Some as a copy of the title's, or a store of it, does.)
                            if next(3) == 0
                                && super::put_beside(word / PAGE, 1, |delta| unsafe {
                                    (word.wrapping_add(delta) as *mut u64).write_volatile(3);
                                }) == super::Beside::Done
                            {
                                title_beside.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let (now, written) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                                let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                                assert!(number > last[page], "page {page}, beside: {number} is not after {}", last[page]);
                                for l in &mut last[from..to] {
                                    *l = now;
                                }
                                continue;
                            }
                            let reading = (next(3) == 0).then(super::title_memory_reading);
                            how = usize::from(reading.is_some());
                            let beside = reading.as_ref().and_then(|_| crate::inplace::beside(word, 8));
                            if let Some(to) = beside {
                                unsafe { (to as *mut u64).write_volatile(2) };
                                super::landed_beside(&[word / 4096], &[(word, 8)]);
                                past.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                assert_eq!(unsafe { (word as *const u64).read_volatile() }, 2, "put elsewhere");
                            } else {
                                how += 2;
                                if next(4) == 0 {
                                    super::writing(word, 8);
                                    how += 4;
                                }
                                unsafe { (word as *mut u64).write_volatile(1) };
                            }
                        } else {
                            // Nothing written: what is asked counts as before.
                            by_bits.fetch_add(
                                usize::from(super::published(at + from * PAGE, at + to * PAGE)),
                                std::sync::atomic::Ordering::Relaxed,
                            );
                            let (now, _) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                            for l in &mut last[from..to] {
                                *l = now;
                            }
                            continue;
                        }
                        let (now, written) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                        let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                        assert!(
                            number > last[page],
                            "{VIEWS} views, page {page}, through {:x} ({how}), asked at {:x}: {number} is not after {}",
                            through / PAGE + page,
                            at / PAGE + page,
                            last[page]
                        );
                        for l in &mut last[from..to] {
                            *l = now;
                        }
                    }
                });
            }
        });
        assert!(by_bits.into_inner() > 0, "the bits answered none");
        assert!(past.into_inner() > 0, "nothing was put past the guards");
        assert!(title_beside.into_inner() > 0, "nothing of the title's was put in beside the guards");
        // (The view stays: at its address other tests' memory would be told
        // of these writes.)
    }

    /// A range of a placeholder with views in it is known whole, its holes
    /// among it, until something is mapped into one, unmapped from it or
    /// allocated there. A hole that is no placeholder's is asked about.
    #[test]
    fn holes_are_known_until_the_runtime_tells() {
        let _one = crate::watch::one_view_test();
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const BLOCKS: usize = 8;
        // SAFETY (all): a placeholder and a section of our own, which stay.
        let (at, section) = unsafe {
            let at = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                BLOCKS * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (BLOCKS * PAGE) as u32, std::ptr::null());
            (at, section)
        };
        let map = |block: usize| unsafe {
            let to = at + block * PAGE;
            VirtualFree(to as *mut _, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
            let view = MapViewOfFile3(
                section,
                GetCurrentProcess(),
                to as *const _,
                (block * PAGE) as u64,
                PAGE,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            );
            assert_eq!(view.Value as usize, to);
            super::title_memory_remapped(to, PAGE);
        };
        map(1);
        map(5);
        assert!(super::placeholder(at / PAGE) && super::placeholder(at / PAGE + 7) && !super::placeholder(at / PAGE + 5));
        let end = at + BLOCKS * PAGE;
        let ask = |since: u64| -> (u64, Vec<usize>) {
            let (now, written) = writes(at, end, true).expect("a view");
            (now, written.into_iter().filter(|w| w.1 > since).map(|w| w.0 - at / PAGE).collect())
        };
        let (first, all) = ask(0);
        assert_eq!(all, (0..BLOCKS).collect::<Vec<_>>());
        assert!(super::published(at, end), "with its holes");
        // Written; mapped into; unmapped.
        unsafe { ((at + 5 * PAGE) as *mut u8).write_volatile(1) };
        assert!(!super::published(at, end));
        let (second, all) = ask(first);
        assert_eq!(all, [5]);
        map(2);
        assert!(!super::published(at, end));
        let (third, all) = ask(second);
        assert_eq!(all, [2]);
        unsafe { ((at + 2 * PAGE) as *mut u8).write_volatile(1) };
        let (fourth, all) = ask(third);
        assert_eq!(all, [2]);
        super::title_memory_unmapping(at + 5 * PAGE, PAGE);
        unsafe {
            let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: (at + 5 * PAGE) as *mut _ };
            UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER);
        }
        let (fifth, all) = ask(fourth);
        assert_eq!(all, [5]);
        assert!(super::published(at, end));
        // Told of memory there, though there is none: asked about again.
        super::title_memory_allocated(at, PAGE);
        assert!(!super::published(at, end));
        let (_, all) = ask(fifth);
        assert_eq!(all, []);
        // A reservation of the ordinary kind is no placeholder.
        let plain = unsafe { VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert!(!super::placeholder(plain / PAGE));
        super::look_at_holes();
        assert!(!super::published(at, end), "block 0 stays asked about");
        assert!(super::published(at + PAGE, end), "the others are as they were");
        super::title_memory_unmapping(at, BLOCKS * PAGE);
    }

    /// Pages mapped into a placeholder, written and unmapped again, each by a
    /// thread of its own as the runtime does it, while others ask about all
    /// of it: what was written, and that a page came or went, is told to
    /// whoever asks after it, and blocks are known by their bits meanwhile.
    #[test]
    fn no_mapping_is_lost_between_askers() {
        let _one = crate::watch::one_view_test();
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const BLOCKS: usize = 12;
        // SAFETY (all): a placeholder and a section of our own, which stay.
        let (at, section) = unsafe {
            let at = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                BLOCKS * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            for block in 0..BLOCKS - 1 {
                VirtualFree((at + block * PAGE) as *mut _, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
            }
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (BLOCKS * PAGE) as u32, std::ptr::null());
            (at, section as usize)
        };
        let end = at + BLOCKS * PAGE;
        let (stop, by_bits) = (AtomicBool::new(false), AtomicUsize::new(0));
        let number = |written: &[(usize, u64)], block: usize| written.iter().find(|w| w.0 == at / PAGE + block).map_or(0, |w| w.1);
        std::thread::scope(|s| {
            let mappers: Vec<_> = (0..4usize)
                .map(|t| {
                    let number = &number;
                    s.spawn(move || {
                        for round in 0..120 {
                            let block = t * 3 + round % 3;
                            let to = at + block * PAGE;
                            let (before, _) = writes(at, end, true).expect("a view");
                            unsafe {
                                let view = MapViewOfFile3(
                                    section as _,
                                    GetCurrentProcess(),
                                    to as *const _,
                                    (block * PAGE) as u64,
                                    PAGE,
                                    MEM_REPLACE_PLACEHOLDER,
                                    PAGE_READWRITE,
                                    std::ptr::null_mut(),
                                    0,
                                );
                                assert_eq!(view.Value as usize, to);
                                super::title_memory_remapped(to, PAGE);
                                (to as *mut u8).write_volatile(round as u8);
                            }
                            let (mapped, written) = writes(at, end, true).expect("a view");
                            assert!(number(&written, block) > before, "mapped and written: not told");
                            unsafe { ((to + 9) as *mut u8).write_volatile(round as u8) };
                            let (again, written) = writes(to, to + PAGE, true).expect("a view");
                            assert!(number(&written, block) > mapped, "written again: not told");
                            super::title_memory_unmapping(to, PAGE);
                            unsafe {
                                let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: to as *mut _ };
                                assert_ne!(UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER), 0);
                            }
                            let _ = again;
                        }
                    })
                })
                .collect();
            for t in 0..3usize {
                let (stop, by_bits) = (&stop, &by_bits);
                s.spawn(move || {
                    let mut k = t;
                    while !stop.load(Ordering::Relaxed) {
                        k = (k * 5 + 3) % 64;
                        let (from, to) = (at + k % 6 * PAGE, end - k / 8 % 5 * PAGE);
                        by_bits.fetch_add(usize::from(super::published(from, to)), Ordering::Relaxed);
                        assert!(writes(from, to, true).is_some());
                    }
                });
            }
            let failed = mappers.into_iter().map(|m| m.join()).filter(Result::is_err).count();
            stop.store(true, Ordering::Relaxed);
            assert_eq!(failed, 0);
        });
        assert!(by_bits.into_inner() > 0, "the bits answered none");
        // All unmapped: known whole, and nothing but holes.
        writes(at, end, true).expect("a view");
        assert!(super::published(at, end));
        super::title_memory_unmapping(at, BLOCKS * PAGE);
    }

    /// The two tests around, with write faults that take no lock.
    #[test]
    fn bits_and_holes_with_faults_that_take_no_lock() {
        let _one = crate::watch::one_view_test();
        super::UNLOCKED_IN_TEST.set(true);
        bits_go_with_the_guard();
        holes_are_known_until_the_runtime_tells();
        super::UNLOCKED_IN_TEST.set(false);
    }

    /// A block's bit goes with everything that makes it the title's to write,
    /// or forgets it.
    #[test]
    fn bits_go_with_the_guard() {
        let _one = crate::watch::one_view_test();
        // SAFETY: a view of a section of our own, which stays.
        let at = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (2 * PAGE) as u32, std::ptr::null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * PAGE).Value as usize
        };
        let end = at + 2 * PAGE;
        let takes: [&dyn Fn(); 4] = [
            &|| super::title_memory_remapped(at, PAGE),
            // SAFETY: the view.
            &|| unsafe { ((at + 8) as *mut u8).write_volatile(1) },
            &|| super::writing(at, 1),
            // (Told again, as of a view mapped there next: it is read-only.)
            &|| {
                super::title_memory_unmapping(at, PAGE);
                assert!(!super::published(at, end), "forgotten");
                super::title_memory_remapped(at, PAGE);
                let mut old = 0;
                // SAFETY: the view.
                unsafe { VirtualProtect(at as *const _, PAGE, PAGE_READWRITE, &mut old) };
            },
        ];
        for (i, take) in takes.iter().enumerate() {
            writes(at, end, true).expect("a view");
            assert!(super::published(at, end), "{i}");
            take();
            assert!(!super::published(at, end), "{i}");
            assert!(super::published(at + PAGE, end), "{i}: the other block");
        }
        super::title_memory_unmapping(at, 2 * PAGE);
    }

    /// A range's bits are all of its blocks', whatever lies beside them.
    #[test]
    fn bits_of_ranges() {
        static BITS: super::Bits = super::Bits::new();
        let blocks = [0usize, 1, 63, 64, 65, 127, 128, 200, 65535, 65536, 65537, 1 << 20, (1 << 31) - 1];
        for &b in &blocks {
            assert!(!BITS.all(b, b + 1));
            BITS.set(b);
            assert!(BITS.all(b, b + 1));
        }
        assert!(BITS.all(0, 2) && BITS.all(63, 66) && BITS.all(127, 129) && BITS.all(65535, 65538));
        assert!(!BITS.all(0, 3) && !BITS.all(62, 64) && !BITS.all(65534, 65536) && !BITS.all(5, 5));
        for b in 300..700 {
            BITS.set(b);
        }
        assert!(BITS.all(300, 700) && !BITS.all(299, 700) && !BITS.all(300, 701));
        BITS.clear(511);
        assert!(!BITS.all(300, 700) && BITS.all(300, 511) && BITS.all(512, 700));
        assert!(!BITS.all(1 << 40, (1 << 40) + 1), "outside the address space");
        // Cleared by ranges, whatever lies beside them; to the end of all.
        BITS.clear_all(310, 400);
        assert!(!BITS.any(310, 400) && BITS.all(300, 310) && BITS.all(400, 511) && BITS.all(512, 700));
        BITS.clear_all(65535, 65536);
        assert!(!BITS.any(65535, 65536) && BITS.all(65536, 65538));
        BITS.clear_all(0, usize::MAX);
        assert!(!BITS.any(0, 1 << 31));
        assert!(!BITS.swap_on(70) && BITS.swap_on(70) && BITS.all(70, 71));
    }
}

#[cfg(test)]
mod ask_holds {
    use super::{
        Askings, PAGE, ask_ahead, ask_ahead_done, ask_once, ask_once_end, asked, is_kept, merged, one_view_test,
        overlaps,
    };
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::time::Duration;

    #[test]
    fn asking_kept_fast_path_guards_ask_ahead_and_done() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const MEM_WRITE_WATCH: u32 = 0x0020_0000;
        let _one = one_view_test();
        let alloc = || {
            // SAFETY: fresh write-watched test allocation, freed before returning.
            let p = unsafe {
                VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
            } as usize;
            assert_ne!(p, 0);
            p
        };
        let (p, q) = (alloc(), alloc());
        ask_once_end();
        assert!(!is_kept());

        ask_once(&[(p, p + 2 * PAGE)]);
        assert!(is_kept());
        assert!(asked(p, p + 2 * PAGE).is_some());

        // While `ask_once` stands, `ask_ahead` and `ask_ahead_done` are no-ops.
        ask_ahead(&[(q, q + PAGE), (q + PAGE, q + 2 * PAGE)]);
        assert!(asked(q, q + 2 * PAGE).is_none(), "ask_ahead overwrote kept asking");
        assert!(asked(p, p + 2 * PAGE).is_some(), "ask_ahead disturbed kept asking");

        ask_ahead_done();
        assert!(is_kept(), "ask_ahead_done cleared kept flag");
        assert!(asked(p, p + 2 * PAGE).is_some(), "ask_ahead_done cleared kept ranges");

        // Ending the kept asking re-enables `ask_ahead` and `ask_ahead_done`.
        ask_once_end();
        assert!(!is_kept());
        assert!(asked(p, p + 2 * PAGE).is_none());

        ask_ahead(&[(q, q + PAGE), (q + PAGE, q + 2 * PAGE)]);
        assert!(!is_kept());
        assert!(asked(q, q + 2 * PAGE).is_some(), "ask_ahead did not populate merged ranges");
        ask_ahead_done();
        assert!(asked(q, q + 2 * PAGE).is_none(), "ask_ahead_done did not clear unkept ranges");

        // SAFETY: freeing allocations created above.
        unsafe {
            VirtualFree(p as *mut _, 0, MEM_RELEASE);
            VirtualFree(q as *mut _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn ranges_are_merged_in_order_and_told_apart() {
        assert_eq!(merged(vec![(9, 12), (1, 3), (3, 5), (4, 4), (11, 20), (30, 31)]), [(1, 5), (9, 20), (30, 31)]);
        assert!(merged(vec![(5, 5)]).is_empty());
        let held = [(1, 5), (9, 20), (30, 31)];
        assert!(overlaps(&held, 0, 2));
        assert!(overlaps(&held, 4, 9));
        assert!(!overlaps(&held, 5, 9), "touching is not overlapping");
        assert!(!overlaps(&held, 20, 30));
        assert!(overlaps(&held, 19, 21));
        assert!(overlaps(&held, 0, usize::MAX));
        assert!(!overlaps(&held, 31, usize::MAX));
        assert!(!overlaps(&[], 0, usize::MAX));
    }

    /// Pages held by one asking hold up an asking of any of them, and of no
    /// other page; several are taken all at once.
    #[test]
    fn an_asking_waits_only_for_the_pages_it_asks_about() {
        // Far above any page the other tests' memory has.
        const AT: usize = usize::MAX / 2;
        let held = Askings::hold(vec![(AT, AT + 4), (AT + 10, AT + 12)]);
        // Other pages: at once.
        drop(Askings::hold(vec![(AT + 4, AT + 10), (AT + 12, AT + 20)]));
        drop(super::Asking::hold(AT + 5, AT + 6));
        // One page in common: not before the first lets go.
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                let _second = Askings::hold(vec![(AT + 6, AT + 8), (AT + 11, AT + 13)]);
                done.store(true, SeqCst);
            });
            std::thread::sleep(Duration::from_millis(100));
            assert!(!done.load(SeqCst), "an asking of a held page went ahead");
            drop(held);
        });
        assert!(done.load(SeqCst));
        // And all of them are let go.
        drop(Askings::hold(vec![(AT, AT + 20)]));
    }

    #[test]
    fn fault_again_caps_rapid_retries_and_resets_across_addresses_or_delay() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let addr_a = 0x1000_0000usize;
        let addr_b = 0x1000_1000usize;
        // Same address within 1 ms is allowed up to `most` times, then asks Windows.
        assert!(super::again_at(addr_a, 2, t0));
        assert!(super::again_at(addr_a, 2, t0 + Duration::from_micros(200)));
        assert!(!super::again_at(addr_a, 2, t0 + Duration::from_micros(400)));
        // After >= 1 ms at the same address, the counter resets.
        assert!(super::again_at(addr_a, 2, t0 + Duration::from_millis(2)));
        // A different address resets the counter immediately.
        assert!(super::again_at(addr_b, 1, t0 + Duration::from_millis(2)));
        assert!(!super::again_at(addr_b, 1, t0 + Duration::from_millis(2)));
        // Another thread's `AGAIN` state is isolated from this thread's exhaustion.
        std::thread::spawn(move || {
            assert!(super::again_at(addr_b, 1, t0 + Duration::from_millis(2)));
            assert!(!super::again_at(addr_b, 1, t0 + Duration::from_millis(2)));
        })
        .join()
        .expect("spawned thread completes");
        assert!(!super::again_at(addr_b, 1, t0 + Duration::from_millis(2)));
    }

    #[test]
    fn wait_open_done_covers_immediate_fast_spin_yield_cleared_and_timeout() {
        use super::{OpenWait, wait_open_done_with};

        // 1. Already cleared before any spin or clock read.
        assert_eq!(wait_open_done_with(8, 1_000, || false, || true), OpenWait::Cleared);

        // 2. Already done immediately on entry.
        assert_eq!(wait_open_done_with(8, 1_000, || true, || true), OpenWait::Done);

        // 3. Done during Phase 1 fast spin without entering Phase 2 yield.
        let mut checks = 0usize;
        let res = wait_open_done_with(
            8,
            1_000,
            || true,
            || {
                checks += 1;
                checks >= 4
            },
        );
        assert_eq!(res, OpenWait::Done);

        // 4. Done during Phase 2 cooperative yield after exhausting `fast_spins`.
        let mut polls = 0usize;
        let res = wait_open_done_with(
            2,
            10_000,
            || true,
            || {
                polls += 1;
                polls >= 6
            },
        );
        assert_eq!(res, OpenWait::Done);

        // 5. Opening bit cleared during Phase 2 without `OPEN_DONE` being set.
        let mut open_polls = 0usize;
        let res = wait_open_done_with(
            2,
            10_000,
            || {
                open_polls += 1;
                open_polls < 5
            },
            || false,
        );
        assert_eq!(res, OpenWait::Cleared);

        // 6. Times out once `longest_us` elapses while still opening.
        assert_eq!(wait_open_done_with(1, 500, || true, || false), OpenWait::TimedOut);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenWait {
    Done,
    Cleared,
    TimedOut,
}

const OPEN_FAST_SPINS: usize = 8;
const OPEN_LONGEST_US: u128 = 2_000;

/// Waits for another thread's block opening (`OPENING` -> `OPEN_DONE`) with a
/// bounded QPC-free fast spin (`OPEN_FAST_SPINS` rounds of 64 pauses) before
/// yielding cooperatively up to `OPEN_LONGEST_US` microseconds, avoiding
/// cross-CCD contention and `Instant::now()` overhead in the hot loop.
fn wait_open_done(is_opening: impl FnMut() -> bool, is_done: impl FnMut() -> bool) -> OpenWait {
    wait_open_done_with(OPEN_FAST_SPINS, OPEN_LONGEST_US, is_opening, is_done)
}

fn wait_open_done_with(
    fast_spins: usize,
    longest_us: u128,
    mut is_opening: impl FnMut() -> bool,
    mut is_done: impl FnMut() -> bool,
) -> OpenWait {
    if !is_opening() {
        return OpenWait::Cleared;
    }
    if is_done() {
        return OpenWait::Done;
    }
    for _ in 0..fast_spins {
        for _ in 0..64 {
            std::hint::spin_loop();
        }
        if !is_opening() {
            return OpenWait::Cleared;
        }
        if is_done() {
            return OpenWait::Done;
        }
    }
    let began = std::time::Instant::now();
    loop {
        if !is_opening() {
            return OpenWait::Cleared;
        }
        if is_done() {
            return OpenWait::Done;
        }
        if began.elapsed().as_micros() >= longest_us {
            return OpenWait::TimedOut;
        }
        std::thread::yield_now();
    }
}

#[cfg(test)]
mod blocks_all_tests {
    use super::Blocks;

    /// `Blocks::all` answers as counting the range block by block did, across words and pieces.
    #[test]
    fn all_is_the_count_of_the_range() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let span = Blocks::IN_PIECE * 2 + 300;
        for round in 0..200 {
            let mut set = Blocks::new();
            let start = Blocks::IN_PIECE - 150;
            let hole = next() as usize % (span * 2);
            for block in start..start + span {
                if block != start + hole && (round % 7 != 0 || next() % 50 != 0) {
                    set.insert(block);
                }
            }
            for _ in 0..200 {
                let a = start.saturating_sub(70) + next() as usize % (span + 140);
                let b = a + next() as usize % 300;
                let counted = set.range(a..b).count() == b - a;
                assert_eq!(set.all(a, b), counted, "round {round}, [{a}, {b})");
            }
        }
        assert!(Blocks::new().all(5, 5));
        assert!(!Blocks::new().all(5, 6));
    }
}
