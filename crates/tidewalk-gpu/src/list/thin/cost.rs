//! `TIDEWALK_THIN_COST=1`: where the translation of a recording of 32 streams
//! and more spends its time. Off by default; it only counts.
//!
//! Why: the frame's one long recording is translated for 20 ms on one thread
//! and bounds the heavy frame (traces of 2026-12-02); what in it costs the
//! time was not known. A clock around each of its 9,500 calls would cost more
//! than the calls, so the threads only say where they are (the recording, the
//! stream's index, the call: a store each) and one thread of the census looks
//! twice a millisecond at where each of them stands: the instruction, and the
//! first return address into our program on its stack (who called the host or
//! the system). Exact are the time per stream (the clock there was) and the
//! calls by kind (the streams are walked when the recording closes); the
//! samples give the shares. Addresses go into the log as offsets into our
//! program, to be named from its symbols afterwards.

use super::*;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize};

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TIDEWALK_THIN_COST").is_some_and(|v| v == "1"))
}

/// Streams handed over from which a recording is looked at: the long one has
/// them before its first is translated, the many short ones never.
const FROM: u64 = 8;
/// Stream indices in a band of the tables, and the bands (the last: the rest).
const BAND: usize = 6;
const BANDS: usize = 7;
const OPS: usize = EXTERNAL as usize + 1;
/// Marks a module's address among the offsets of our functions ([`Shared::ever`]).
const MODULE: usize = 1 << 63;

fn band(stream: usize) -> usize {
    (stream / BAND).min(BANDS - 1)
}

/// What a thread of ours says of itself.
struct Slot {
    thread: AtomicU32,
    /// The recording's number << 8 | the stream's index + 1 (0: not looked at).
    at: AtomicU64,
    op: AtomicU8,
    /// An address above the stack of all that is translated.
    top: AtomicUsize,
}

static SLOTS: [Slot; 32] = [const {
    Slot { thread: AtomicU32::new(0), at: AtomicU64::new(0), op: AtomicU8::new(0), top: AtomicUsize::new(0) }
}; 32];
static NUMBER: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static MINE: Cell<Option<&'static Slot>> = const { Cell::new(None) };
    static BEGAN: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
}

/// A recording's part of the census: its number, and the microseconds of
/// each of its streams.
#[derive(Default)]
pub(super) struct Of {
    number: u32,
    us: Vec<u32>,
}

struct Sample {
    at: u64,
    op: u8,
    leaf: usize,
    caller: usize,
}

#[derive(Default)]
struct Shared {
    samples: Vec<Sample>,
    /// Recordings closed: whether with 32 streams and more.
    done: HashMap<u32, bool>,
    /// Since the last line: recordings, microseconds and calls by band,
    /// samples by band and call, by call outside our program, by module (0:
    /// ours).
    recordings: u64,
    us: [u64; BANDS],
    calls: Vec<[u64; OPS]>,
    by: Vec<[u64; OPS]>,
    outside: Vec<[u64; OPS]>,
    modules: HashMap<usize, u64>,
    streams: [u64; 2],
    /// Since the start: samples by call, late band or not, where the
    /// instruction is (a function of ours by its offset, or a module by its
    /// address) and who of ours called.
    ever: HashMap<(u8, bool, usize, usize), u32>,
    lines: u64,
}

static SHARED: std::sync::LazyLock<Mutex<Shared>> = std::sync::LazyLock::new(|| {
    Mutex::new(Shared {
        calls: vec![[0; OPS]; BANDS],
        by: vec![[0; OPS]; BANDS],
        outside: vec![[0; OPS]; BANDS],
        ..Shared::default()
    })
});

/// This thread, the `i`th of ours that translate, is looked at from now on.
pub(super) fn thread(i: usize) {
    if on() {
        looked_at(i);
    }
}

fn looked_at(i: usize) {
    let slot = &SLOTS[i.min(SLOTS.len() - 1)];
    // SAFETY: no arguments.
    slot.thread.store(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }, Relaxed);
    MINE.set(Some(slot));
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("tidewalk-list-cost".into()).spawn(sample) {
            tracing::warn!(error = %e, "TIDEWALK_THIN_COST: no thread to look with");
        }
    });
}

/// This thread begins stream `nth` of a recording of which `handed` are
/// handed over; `top`: an address in a frame that outlives the translation.
pub(super) fn enter(of: &mut Of, nth: u64, handed: u64, top: usize) {
    if of.number == 0 {
        of.number = NUMBER.fetch_add(1, Relaxed).wrapping_add(1).max(1);
    }
    BEGAN.set(Some(std::time::Instant::now()));
    if handed >= FROM
        && let Some(slot) = MINE.get()
    {
        slot.top.store(top, Relaxed);
        slot.at.store(u64::from(of.number) << 8 | (nth.min(254) + 1), Release);
    }
}

/// The stream [`enter`] began is translated.
pub(super) fn leave(of: &mut Of) {
    let looked = MINE.get().is_some_and(|slot| slot.at.swap(0, Release) != 0);
    if let Some(began) = BEGAN.take() {
        of.us.push(began.elapsed().as_micros() as u32 | u32::from(looked) << 31);
    }
}

/// Where this thread says which call it translates, while it is looked at.
#[cfg_attr(test, allow(dead_code))]
pub(super) fn said() -> Option<&'static AtomicU8> {
    if !on() {
        return None;
    }
    MINE.get().filter(|slot| slot.at.load(Relaxed) != 0).map(|slot| &slot.op)
}

/// A recording closed; `kept` its streams.
pub(super) fn closed(kept: &[Vec<u64>], of: Of) {
    if of.number == 0 {
        return;
    }
    let long = kept.len() >= 32;
    let mut shared = held(&SHARED);
    let s = &mut *shared;
    s.done.insert(of.number, long);
    if !long {
        return;
    }
    s.recordings += 1;
    for (i, &us) in of.us.iter().enumerate() {
        s.us[band(i)] += u64::from(us & !(1 << 31));
        s.streams[0] += 1;
        s.streams[1] += u64::from(us >> 31);
    }
    for (n, stream) in kept.iter().enumerate() {
        let mut i = 0;
        while i < stream.len() {
            let (op, len) = ((stream[i] & 0xffff) as usize, (stream[i] >> 16) as usize);
            i += 1 + len;
            s.calls[band(n)][op.min(OPS - 1)] += 1;
        }
    }
}

/// The code of our program: its sections that run (from its headers).
fn code() -> (usize, Vec<std::ops::Range<usize>>) {
    // SAFETY: our own program's headers, mapped as long as it runs: the
    // section table follows the optional header, 40 bytes a section.
    unsafe {
        let base = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) as usize;
        let u32_at = |at: usize| (at as *const u32).read_unaligned() as usize;
        let u16_at = |at: usize| (at as *const u16).read_unaligned() as usize;
        let headers = base + u32_at(base + 0x3c);
        let table = headers + 0x18 + u16_at(headers + 0x14);
        let sections = (0..u16_at(headers + 6))
            .map(|n| table + 40 * n)
            .filter(|&s| u32_at(s + 36) & 0x2000_0000 != 0)
            .map(|s| base + u32_at(s + 12)..base + u32_at(s + 12) + u32_at(s + 8))
            .collect();
        (base, sections)
    }
}

/// Looks twice a millisecond where the threads that said so are.
fn sample() {
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_CONTROL_AMD64, GetThreadContext};
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME,
    };
    /// `GetThreadContext` wants a 16-byte aligned context.
    #[repr(C, align(16))]
    struct Aligned(CONTEXT);
    let (_, code) = code();
    let mut open = [std::ptr::null_mut::<std::ffi::c_void>(); 32];
    let mut got: Vec<Sample> = Vec::with_capacity(64);
    loop {
        std::thread::sleep(std::time::Duration::from_micros(500));
        for (slot, thread) in SLOTS.iter().zip(&mut open) {
            if slot.at.load(Relaxed) == 0 || got.len() == got.capacity() {
                continue;
            }
            if thread.is_null() {
                // SAFETY: a thread of our own process.
                *thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, 0, slot.thread.load(Relaxed)) };
                if thread.is_null() {
                    continue;
                }
            }
            // SAFETY: zeroed is a valid CONTEXT; the thread is another one of
            // this process and runs on before anything here allocates or
            // locks; its stack is read from its pointer up to a frame that
            // is there as long as it says it translates.
            unsafe {
                let mut context = Aligned(std::mem::zeroed());
                context.0.ContextFlags = CONTEXT_CONTROL_AMD64;
                if SuspendThread(*thread) == u32::MAX {
                    continue;
                }
                let known = GetThreadContext(*thread, &mut context.0) != 0;
                let (at, op) = (slot.at.load(Acquire), slot.op.load(Relaxed));
                let mut caller = 0;
                if known && at != 0 {
                    let mut sp = context.0.Rsp as usize & !7;
                    let top = slot.top.load(Relaxed).min(sp + (32 << 10));
                    while sp < top {
                        let word = (sp as *const usize).read_volatile();
                        if code.iter().any(|c| c.contains(&word)) {
                            caller = word;
                            break;
                        }
                        sp += 8;
                    }
                }
                ResumeThread(*thread);
                if known && at != 0 {
                    got.push(Sample { at, op, leaf: context.0.Rip as usize, caller });
                }
            }
        }
        if !got.is_empty() {
            held(&SHARED).samples.append(&mut got);
        }
    }
}

/// The function of our program `address` is in, as its offset there (the
/// address's own if it has no entry); 0 for none.
fn function(base: usize, address: usize) -> usize {
    if address == 0 {
        return 0;
    }
    let mut image = 0u64;
    // SAFETY: looks an address up in the loaded modules' function tables.
    let entry = unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::RtlLookupFunctionEntry(address as u64, &mut image, std::ptr::null_mut())
    };
    // SAFETY: an entry of a loaded module's table.
    match unsafe { entry.as_ref() } {
        Some(entry) if image as usize == base => entry.BeginAddress as usize,
        _ => address - base,
    }
}

/// The module `address` is in (1: none).
fn module(address: usize) -> usize {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW,
    };
    const FLAGS: u32 = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    let mut module = std::ptr::null_mut();
    // SAFETY: asks which module an address is in.
    if unsafe { GetModuleHandleExW(FLAGS, address as *const u16, &mut module) } == 0 { 1 } else { module as usize }
}

fn module_name(module: usize) -> String {
    let mut name = [0u16; 260];
    // SAFETY: a module found loaded, and room for its path.
    let n = match module {
        0 => return "ours".into(),
        1 => return "no module".into(),
        m => unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW(m as _, name.as_mut_ptr(), 260) },
    };
    let path = String::from_utf16_lossy(&name[..n as usize]);
    path.rsplit(['\\', '/']).next().unwrap_or("?").to_string()
}

/// For the frame-rate line.
pub(super) fn line(frames: f64) {
    let (base, code) = code();
    let ours = |a: usize| code.iter().any(|c| c.contains(&a));
    let mut shared = held(&SHARED);
    let s = &mut *shared;
    let newest = NUMBER.load(Relaxed);
    let recent = |n: u32| newest.wrapping_sub(n) < 4096;
    let mut samples = 0u64;
    for sample in std::mem::take(&mut s.samples) {
        let number = (sample.at >> 8) as u32;
        match s.done.get(&number) {
            None if recent(number) => s.samples.push(sample),
            None | Some(false) => {}
            Some(true) => {
                samples += 1;
                let (b, op) = (band((sample.at & 0xff) as usize - 1), usize::from(sample.op).min(OPS - 1));
                s.by[b][op] += 1;
                let (leaf, caller) = if ours(sample.leaf) {
                    *s.modules.entry(0).or_default() += 1;
                    (function(base, sample.leaf), function(base, sample.caller))
                } else {
                    s.outside[b][op] += 1;
                    let module = module(sample.leaf);
                    *s.modules.entry(module).or_default() += 1;
                    (module | MODULE, sample.caller.saturating_sub(base))
                };
                *s.ever.entry((sample.op, b >= BANDS / 2, leaf, caller)).or_default() += 1;
            }
        }
    }
    s.done.retain(|&n, _| recent(n));
    let total_us: u64 = s.us.iter().sum();
    let ms = |n: u64| if samples == 0 { 0.0 } else { n as f64 / samples as f64 * total_us as f64 / 1000.0 / frames };
    let mut bands = String::new();
    for b in 0..BANDS {
        let (calls, by, out): (u64, u64, u64) = (s.calls[b].iter().sum(), s.by[b].iter().sum(), s.outside[b].iter().sum());
        bands += &format!(
            " {}-{}{} {:.2} ms ({:.0} calls, {by} samples, {out} of them outside our program);",
            b * BAND,
            b * BAND + BAND - 1,
            if b == BANDS - 1 { " and on" } else { "" },
            s.us[b] as f64 / 1000.0 / frames,
            calls as f64 / frames
        );
    }
    let mut calls: Vec<(u64, u64, u64, usize)> = (0..OPS)
        .map(|op| (s.by.iter().map(|b| b[op]).sum(), s.outside.iter().map(|b| b[op]).sum(), s.calls.iter().map(|b| b[op]).sum(), op))
        .filter(|c| c.0 + c.2 > 0)
        .collect();
    calls.sort_unstable_by(|a, b| b.cmp(a));
    let by_call: Vec<String> = calls
        .iter()
        .map(|&(by, out, calls, op)| {
            let per = if calls == 0 { 0.0 } else { ms(by) * 1000.0 / (calls as f64 / frames) };
            format!("{} {:.1} {per:.2} {:.2} {:.2}", op_name(op as u64), calls as f64 / frames, ms(by), ms(out))
        })
        .collect();
    let mut modules: Vec<(u64, usize)> = s.modules.drain().map(|(m, n)| (n, m)).collect();
    modules.sort_unstable_by(|a, b| b.cmp(a));
    let by_module: Vec<String> = modules.iter().map(|&(n, m)| format!("{} {:.2} ms", module_name(m), ms(n))).collect();
    tracing::info!(
        "the translation of recordings of 32 streams and more per frame (TIDEWALK_THIN_COST): {:.2} recordings in {:.2} ms, {samples} samples, {} waiting for their recording's end, streams looked at {} of {}; by stream index:{bands} by call (calls, us a call, ms, of that ms outside our program): {}; by where the instruction is: {}",
        s.recordings as f64 / frames,
        total_us as f64 / 1000.0 / frames,
        s.samples.len(),
        s.streams[1],
        s.streams[0],
        by_call.join(", "),
        by_module.join(", ")
    );
    (s.recordings, s.us, s.streams) = (0, [0; BANDS], [0; 2]);
    for table in [&mut s.calls, &mut s.by, &mut s.outside] {
        table.fill([0; OPS]);
    }
    s.lines += 1;
    if s.lines % 4 != 0 {
        return;
    }
    // Every fourth line: all samples so far, the most first, to be named
    // from the program's symbols.
    let mut ever: Vec<(u32, (u8, bool, usize, usize))> = s.ever.iter().map(|(&k, &n)| (n, k)).collect();
    ever.sort_unstable_by(|a, b| b.cmp(a));
    let all: u64 = ever.iter().map(|e| u64::from(e.0)).sum();
    let mut seen: Vec<usize> = Vec::new();
    for (part, entries) in ever[..ever.len().min(1200)].chunks(100).enumerate() {
        let text: Vec<String> = entries
            .iter()
            .map(|&(n, (op, late, leaf, caller))| {
                let leaf = if leaf & MODULE == 0 {
                    format!("x{leaf:x}")
                } else {
                    let leaf = leaf & !MODULE;
                    let at = seen.iter().position(|&m| m == leaf).unwrap_or_else(|| {
                        seen.push(leaf);
                        seen.len() - 1
                    });
                    format!("m{at}")
                };
                format!("{},{},{leaf},{caller:x},{n}", op_name(u64::from(op)), u8::from(late))
            })
            .collect();
        tracing::info!("TIDEWALK_THIN_COST samples so far ({all} in {} places; call, late, where, called from, samples) part {part}: {}", ever.len(), text.join(" "));
    }
    let names: Vec<String> = seen.iter().enumerate().map(|(i, &m)| format!("m{i}={}", module_name(m))).collect();
    tracing::info!("TIDEWALK_THIN_COST modules: {}", names.join(" "));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[inline(never)]
    fn busy(until: std::time::Instant) -> u64 {
        let mut n = 0u64;
        while std::time::Instant::now() < until {
            n = std::hint::black_box(n.wrapping_mul(31).wrapping_add(7));
        }
        n
    }

    /// A thread that says it translates a long recording is looked at where
    /// it stands, and what is seen is counted once the recording closed with
    /// 32 streams; one that closed with fewer is not counted.
    #[test]
    fn a_thread_in_a_long_recording_is_seen_where_it_is() {
        let seen = |streams: usize, slot: usize| {
            std::thread::spawn(move || {
                looked_at(slot);
                let mut of = Of::default();
                let top = 0u8;
                enter(&mut of, 0, FROM, std::ptr::from_ref(&top) as usize);
                assert!(MINE.get().is_some_and(|slot| slot.at.load(Relaxed) & 0xff == 1));
                busy(std::time::Instant::now() + std::time::Duration::from_millis(300));
                leave(&mut of);
                assert_eq!(of.us.len(), 1);
                assert!(of.us[0] >> 31 == 1 && of.us[0] & !(1 << 31) >= 300_000);
                closed(&vec![vec![CLOSE]; streams], of);
            })
            .join()
            .unwrap();
            line(1.0);
            let s = held(&SHARED);
            assert!(s.samples.is_empty());
            s.ever.values().map(|&n| u64::from(n)).sum::<u64>()
        };
        // (A slot each: the census keeps a thread open by its slot.)
        assert_eq!(seen(31, 30), 0);
        let n = seen(32, 31);
        assert!(n >= 20, "{n} samples in 300 ms");
        // Where the instruction was: a function of ours by its offset, or a module.
        let (base, code) = code();
        for &(op, _, leaf, _) in held(&SHARED).ever.keys() {
            assert_eq!(op, 0);
            assert!(leaf & MODULE != 0 || code.iter().any(|c| c.contains(&(base + leaf))), "{leaf:x}");
        }
    }
}
