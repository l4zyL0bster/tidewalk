//! Which processors our own threads, and the title's, are kept on when asked
//! (`TIDEWALK_OWN_CPUS`, `TIDEWALK_SUBMIT_CPU`, `TIDEWALK_SEND_CPU`, `TIDEWALK_TITLE_CPUS`),
//! or as worked out for this PC (`TIDEWALK_CPU_PLACEMENT`):
//! masks set with `SetThreadAffinityMask`, beside [`crate::cores`]'s processor sets.

/// A mask of logical processors, hexadecimal, with or without `0x`; none if
/// it does not parse or is 0. Processor group 0 only, and so at most 64
/// processors: the bits are those of `SetThreadAffinityMask`.
fn mask_of(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
    u64::from_str_radix(digits, 16).ok().filter(|&m| m != 0)
}

/// A logical processor of group 0, decimal.
fn processor_of(text: &str) -> Option<u32> {
    text.trim().parse().ok().filter(|&n| n < 64)
}

/// The mask in the variable `name` ([`mask_of`]); a value that does not
/// parse is said once and taken as not given.
pub fn cpus_asked(name: &str) -> Option<u64> {
    let text = std::env::var(name).ok()?;
    let mask = mask_of(&text);
    if mask.is_none() {
        tracing::warn!(name, text, "not a hexadecimal mask of processors: ignored");
    }
    mask
}

/// Where our threads are kept: the submitting thread, the sending thread, every other one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Placement {
    submit: Option<u64>,
    send: Option<u64>,
    other: Option<u64>,
}

/// `own` less the processors given to the submitting and sending threads
/// alone, so that they have them to themselves among ours (all of `own` if
/// nothing would be left).
fn placement_of(own: Option<u64>, submit: Option<u32>, send: Option<u32>) -> Placement {
    let bit = |n: Option<u32>| n.map_or(0, |n| 1u64 << n);
    let other = own.map(|m| m & !bit(submit) & !bit(send)).filter(|&m| m != 0).or(own);
    Placement { submit: submit.map(|n| 1 << n).or(other), send: send.map(|n| 1 << n).or(other), other }
}

/// The first of our switches given with a value that parses, for
/// [`crate::cores::place_process`] to step aside: hard masks and the process's
/// processor sets would otherwise narrow each other.
pub(crate) fn asked() -> Option<&'static str> {
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    let mask = ["TIDEWALK_OWN_CPUS", "TIDEWALK_TITLE_CPUS"].into_iter().find(|n| mask_of(&var(n)).is_some());
    mask.or_else(|| ["TIDEWALK_SUBMIT_CPU", "TIDEWALK_SEND_CPU"].into_iter().find(|n| processor_of(&var(n)).is_some()))
}

/// `TIDEWALK_CPU_PLACEMENT`: `auto`: our threads' processors are worked out
/// from this PC's ([`auto_of`]) unless a placement variable is given; `off`:
/// nothing of ours is pinned, whatever else is given; `manual`, or not
/// given: the variables alone, as before.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Mode {
    Auto,
    Off,
    Manual,
}

fn mode_of(text: &str) -> Option<Mode> {
    match text.trim() {
        "auto" => Some(Mode::Auto),
        "off" => Some(Mode::Off),
        "manual" | "" => Some(Mode::Manual),
        _ => None,
    }
}

pub(crate) fn mode() -> Mode {
    static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let text = std::env::var("TIDEWALK_CPU_PLACEMENT").unwrap_or_default();
        mode_of(&text).unwrap_or_else(|| {
            tracing::warn!(text, "TIDEWALK_CPU_PLACEMENT: not `auto`, `off` or `manual`: taken as `manual`");
            Mode::Manual
        })
    })
}

/// The title pins its threads to its processors 0-13: the first 14 the process may use.
const TITLE_PROCESSORS: usize = 14;
/// The fewest processors `auto` keeps our threads other than the submitting and sending ones on.
const OTHER_MIN: usize = 8;

/// `auto`'s rule: our threads on the processors past the title's 14, the
/// submitting thread alone on the first of them, the sending thread alone on
/// the second, when 8 or more are left for the rest: (ours, submitting,
/// sending). `processors`: the logical processors the process may use
/// (number, efficiency class). Measured on 16 cores with 32 logical
/// processors only (mean fps 33.1 against 29.9 unpinned, 32.1 without the two
/// alone); every other shape is the same rule or, as the reason given says,
/// not pinned.
fn auto_of(groups: u16, processors: &[(u8, u8)]) -> Result<(u64, u32, u32), &'static str> {
    if groups > 1 {
        return Err("more than one processor group (over 64 logical processors) is not supported: our threads are not pinned");
    }
    if processors.iter().any(|p| p.1 != processors[0].1) {
        return Err("performance and efficiency cores, not measured: our threads are not pinned, the fast cores are asked for as before (TIDEWALK_FAST_CORES)");
    }
    let mut numbers: Vec<u8> = processors.iter().map(|p| p.0).filter(|&n| n < 64).collect();
    numbers.sort_unstable();
    numbers.dedup();
    let ours = numbers.get(TITLE_PROCESSORS..).unwrap_or(&[]);
    if ours.len() < 2 + OTHER_MIN {
        return Err("fewer than 24 logical processors, not measured: our threads are not pinned");
    }
    Ok((ours.iter().fold(0, |m, &n| m | 1u64 << n), ours[0].into(), ours[1].into()))
}

/// What was asked for, cut to the processors the process may use: a mask
/// with none of them, or a processor that is not one, is as if not given.
fn within(allowed: u64, (own, submit, send): (Option<u64>, Option<u32>, Option<u32>)) -> (Option<u64>, Option<u32>, Option<u32>) {
    let on = |n: Option<u32>| n.filter(|&n| allowed >> n & 1 == 1);
    (own.map(|m| m & allowed).filter(|&m| m != 0), on(submit), on(send))
}

/// The processors of group 0 the process may run on; all if the system does not say.
pub fn cpus_allowed() -> u64 {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
    let (mut process, mut system) = (0usize, 0usize);
    // SAFETY: this process's own masks, into locals.
    let ok = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) } != 0;
    if ok && process != 0 { process as u64 } else { u64::MAX }
}

/// `TIDEWALK_OWN_CPUS=<mask>`, `TIDEWALK_SUBMIT_CPU=<n>`, `TIDEWALK_SEND_CPU=<n>`
/// ([`place_own_thread`]); none given: nothing is asked, as before. With
/// [`mode`] `auto` and no placement variable given, [`auto_of`]'s; with
/// `off`, nothing. Says the processors found and what was chosen, once.
pub(crate) fn placement() -> Placement {
    static PLACEMENT: std::sync::OnceLock<Placement> = std::sync::OnceLock::new();
    *PLACEMENT.get_or_init(|| {
        let processor = |name: &str| {
            let text = std::env::var(name).ok()?;
            let n = processor_of(&text);
            if n.is_none() {
                tracing::warn!(name, text, "not a processor from 0 to 63: ignored");
            }
            n
        };
        let given = (cpus_asked("TIDEWALK_OWN_CPUS"), processor("TIDEWALK_SUBMIT_CPU"), processor("TIDEWALK_SEND_CPU"));
        let allowed = cpus_allowed();
        let sets = crate::cores::cpu_sets();
        let ours: Vec<&(u32, u8, u8, u8)> = sets.iter().filter(|s| s.2 < 64 && allowed >> s.2 & 1 == 1).collect();
        // SAFETY: no arguments.
        let groups = unsafe { windows_sys::Win32::System::Threading::GetActiveProcessorGroupCount() };
        // A variable that places threads, or moves the title off its first 14, is an explicit request: `auto` leaves it alone.
        let is = |name: &str, value: &str| std::env::var(name).is_ok_and(|v| v == value);
        let explicit = asked().or_else(|| {
            [("TIDEWALK_CACHE_CORES", "1"), ("TIDEWALK_SUBMIT_CORE_ALONE", "1"), ("TIDEWALK_TITLE_CPU_MAP", "spread")].into_iter().find(|(n, v)| is(n, v)).map(|(n, _)| n)
        });
        let (asked, rule) = match (mode(), explicit) {
            (Mode::Off, Some(name)) => ((None, None, None), format!("nothing of ours is pinned, {name} is not followed")),
            (Mode::Off, None) => ((None, None, None), "nothing of ours is pinned".to_owned()),
            (Mode::Auto, Some(name)) => (given, format!("{name} is given: the variables place the threads")),
            (Mode::Auto, None) => match auto_of(groups, &ours.iter().map(|s| (s.2, s.1)).collect::<Vec<_>>()) {
                Ok((own, submit, send)) => {
                    let measured = if ours.len() == 32 { "" } else { " (measured with 32 logical processors only)" };
                    ((Some(own), Some(submit), Some(send)), format!("ours past the title's first {TITLE_PROCESSORS}{measured}"))
                }
                Err(why) => ((None, None, None), why.to_owned()),
            },
            (Mode::Manual, _) => (given, "the variables place the threads".to_owned()),
        };
        let hex = |m: Option<u64>| m.map_or("as made".to_owned(), |m| format!("{m:#x}"));
        let cut = within(allowed, asked);
        if cut != asked {
            let said = |(own, submit, send): (Option<u64>, Option<u32>, Option<u32>)| format!("own {} submit {submit:?} send {send:?}", hex(own));
            tracing::warn!(
                allowed = format!("{allowed:#x}"),
                asked = said(asked),
                kept = said(cut),
                "our threads were asked onto processors this process may not use: those are left out (TIDEWALK_CPU_PLACEMENT=auto works them out)"
            );
        }
        let p = placement_of(cut.0, cut.1, cut.2);
        if p != Placement::default() {
            tracing::info!(
                submit = hex(p.submit),
                send = hex(p.send),
                other = hex(p.other),
                "our threads are kept on these processors (TIDEWALK_OWN_CPUS, TIDEWALK_SUBMIT_CPU, TIDEWALK_SEND_CPU; group 0 only)"
            );
        }
        let mut cores: Vec<u8> = ours.iter().map(|s| s.3).collect();
        cores.sort_unstable();
        cores.dedup();
        let mut classes: Vec<u8> = ours.iter().map(|s| s.1).collect();
        classes.sort_unstable();
        classes.dedup();
        let caches: Vec<String> = crate::cores::last_level_caches().iter().map(|c| format!("{:#x}:{}MB", c.0, c.1 >> 20)).collect();
        tracing::info!(
            "cpu placement: mode={:?} logical={} of {} cores={} classes={} groups={groups} allowed={allowed:#x} last-level caches=[{}]; submit={} send={} other={}; {rule}",
            mode(),
            ours.len(),
            sets.len(),
            cores.len(),
            classes.len(),
            caches.join(" "),
            hex(p.submit),
            hex(p.send),
            hex(p.other),
        );
        p
    })
}

/// The processors the calling thread may run on, as the system says.
fn affinity_now() -> u64 {
    use windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadGroupAffinity};
    let mut now = GROUP_AFFINITY::default();
    // SAFETY: our own thread, into a local.
    unsafe { GetThreadGroupAffinity(GetCurrentThread(), &mut now) };
    now.Mask as u64
}

/// Keeps the calling thread, one of ours (`what`: its name), on the
/// processors [`placement`] gives it: called first thing in each thread our
/// code makes. Not for threads that run the title's code (its main thread,
/// the task queues' threads): those are the title's to place. A timeline had
/// ours on the processors the title pins itself to in 18-40 % of their
/// spans, woken and not running for 2.1-2.6 ms a frame.
pub fn place_own_thread(what: &str) {
    let p = placement();
    let mask = match what {
        "tidewalk-submit" => p.submit,
        "tidewalk-send" => p.send,
        _ => p.other,
    };
    if let Some(mask) = mask {
        keep_on(what, mask);
    }
}

/// [`place_own_thread`] with its mask; each `what` says once what the system reads back.
fn keep_on(what: &str, mask: u64) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadAffinityMask};
    #[cfg(feature = "diagnostics")]
    // SAFETY: our own thread's pseudo handle.
    RUST_START.get_or_init(|| start_of(unsafe { GetCurrentThread() }));
    // SAFETY: our own thread; a mask the process may not allow fails and says so.
    let set = unsafe { SetThreadAffinityMask(GetCurrentThread(), mask as usize) } != 0;
    let error = std::io::Error::last_os_error();
    static SAID: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.iter().any(|s| s == what) {
        said.push(what.to_owned());
        let now = format!("{:#x}", affinity_now());
        if set {
            tracing::info!(what, asked = format!("{mask:#x}"), now, "our thread's processors");
        } else {
            tracing::warn!(what, asked = format!("{mask:#x}"), now, %error, "our thread's processors could not be set");
        }
    }
}

/// Where the threads that Rust's thread start makes begin: every thread of
/// our code, and the title's main thread and task queues' threads.
#[cfg(feature = "diagnostics")]
static RUST_START: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// A thread's start address (`ThreadQuerySetWin32StartAddress`), 0 if unknown.
#[cfg(feature = "diagnostics")]
fn start_of(thread: windows_sys::Win32::Foundation::HANDLE) -> usize {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    type Query = unsafe extern "system" fn(windows_sys::Win32::Foundation::HANDLE, i32, *mut std::ffi::c_void, u32, *mut u32) -> i32;
    static QUERY: std::sync::OnceLock<Option<Query>> = std::sync::OnceLock::new();
    let query = QUERY.get_or_init(|| {
        // SAFETY: ntdll is always loaded; the export has this signature.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            GetProcAddress(ntdll, c"NtQueryInformationThread".as_ptr().cast()).map(|f| std::mem::transmute::<_, Query>(f))
        }
    });
    let mut start = 0usize;
    if let Some(query) = query {
        // SAFETY: class 9 writes one pointer-sized start address.
        unsafe { query(thread, 9, (&raw mut start).cast(), size_of::<usize>() as u32, std::ptr::null_mut()) };
    }
    start
}

/// With the copy statistics: how many threads Rust's thread start made exist
/// now and how many carry a mask of [`placement`], and the names of those
/// that do not (the title's main thread and task queues' threads among
/// them, by design), to catch ours that escaped.
#[cfg(feature = "diagnostics")]
pub(crate) fn log_placed() {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
    use windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY;
    use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetThreadDescription, GetThreadGroupAffinity, OpenThread, THREAD_QUERY_INFORMATION};
    let p = placement();
    let (Some(&rust_start), true) = (RUST_START.get(), p != Placement::default()) else {
        return;
    };
    let masks = [p.submit, p.send, p.other];
    // The other threads by mask: the title's show the processors it was given; the system's and the driver's, as made.
    let (mut ours, mut placed, mut others, mut not) = (0, 0, std::collections::BTreeMap::<u64, u32>::new(), Vec::new());
    // SAFETY: a snapshot of the system's threads, walked and closed here.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return;
        }
        let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..std::mem::zeroed() };
        let mut more = Thread32First(snap, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == GetCurrentProcessId() {
                let thread = OpenThread(THREAD_QUERY_INFORMATION, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    let mut now = GROUP_AFFINITY::default();
                    GetThreadGroupAffinity(thread, &mut now);
                    if start_of(thread) == rust_start {
                        ours += 1;
                        if masks.contains(&Some(now.Mask as u64)) {
                            placed += 1;
                        } else {
                            let mut text = std::ptr::null_mut();
                            let name = if GetThreadDescription(thread, &mut text) >= 0 && !text.is_null() {
                                let len = (0..).take_while(|&i| *text.add(i) != 0).count();
                                let name = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
                                LocalFree(text.cast());
                                name
                            } else {
                                String::new()
                            };
                            not.push(format!("{} {}", entry.th32ThreadID, if name.is_empty() { "(unnamed)" } else { &name }));
                        }
                    } else {
                        *others.entry(now.Mask as u64).or_default() += 1;
                    }
                    CloseHandle(thread);
                }
            }
            more = Thread32Next(snap, &mut entry) != 0;
        }
        CloseHandle(snap);
    }
    tracing::info!("  our threads' processors: {placed} of {ours} threads made by Rust's thread start carry a mask of ours; not: {}; other threads (the title's, the system's, the driver's) by mask: {}", not.join(", "), others.iter().map(|(m, n)| format!("{m:#x} x{n}")).collect::<Vec<_>>().join(", "));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_of_processors_are_hexadecimal_with_or_without_0x() {
        assert_eq!(mask_of("ffff0000"), Some(0xffff_0000));
        assert_eq!(mask_of(" 0xFFFFC000 "), Some(0xffff_c000));
        assert_eq!(mask_of("0Xf"), Some(0xf));
        assert_eq!(mask_of("ffffffffffffffff"), Some(u64::MAX));
        for bad in ["", "0", "0x", "g", "1ffffffffffffffff", "-1"] {
            assert_eq!(mask_of(bad), None, "{bad:?}");
        }
        assert_eq!(processor_of("14"), Some(14));
        assert_eq!(processor_of("63"), Some(63));
        assert_eq!(processor_of("64"), None);
        assert_eq!(processor_of("0x10"), None);
    }

    #[test]
    fn the_submitting_and_sending_processors_are_theirs_alone() {
        let all = Placement::default();
        assert_eq!(placement_of(None, None, None), all);
        // Ours on 14-31, submitting alone on 14, sending alone on 15.
        let p = placement_of(Some(0xffff_c000), Some(14), Some(15));
        assert_eq!(p, Placement { submit: Some(1 << 14), send: Some(1 << 15), other: Some(0xffff_0000) });
        // Only the submitting thread pinned: the rest as made.
        assert_eq!(placement_of(None, Some(16), None), Placement { submit: Some(1 << 16), ..all });
        // No sending processor: it goes with the rest.
        let p = placement_of(Some(0xffff_0000), Some(16), None);
        assert_eq!(p, Placement { submit: Some(1 << 16), send: Some(0xfffe_0000), other: Some(0xfffe_0000) });
        // Nothing left for the rest: they keep the whole mask.
        assert_eq!(placement_of(Some(1 << 16), Some(16), None).other, Some(1 << 16));
    }

    #[test]
    fn auto_places_ours_past_the_titles_processors_or_not_at_all() {
        // `n` logical processors of one class, numbered from `first`.
        let like = |first: u8, n: u8| (first..first + n).map(|i| (i, 0u8)).collect::<Vec<_>>();
        let placed = |p: &[(u8, u8)]| auto_of(1, p).map(|(own, submit, send)| placement_of(Some(own), Some(submit), Some(send)));
        // 9950X3D, 7950X3D (16 cores, 32): the measured layout, to the bit.
        assert_eq!(auto_of(1, &like(0, 32)), Ok((0xffff_c000, 14, 15)));
        assert_eq!(placed(&like(0, 32)), Ok(Placement { submit: Some(1 << 14), send: Some(1 << 15), other: Some(0xffff_0000) }));
        // 9900X3D, 7900X3D (12 cores, 24): the same rule, 8 left for the rest.
        assert_eq!(placed(&like(0, 24)), Ok(Placement { submit: Some(1 << 14), send: Some(1 << 15), other: Some(0xff_0000) }));
        // 8 cores with SMT, 16 cores without, 10 with (20), 6 with, 4 with and without: not pinned.
        for n in [16, 20, 12, 8, 4, 1, 0] {
            assert!(auto_of(1, &like(0, n)).is_err(), "{n}");
        }
        // Two kinds of cores, however many: not pinned.
        let mut hybrid = like(0, 32);
        hybrid[16..].iter_mut().for_each(|p| p.1 = 1);
        assert!(auto_of(1, &hybrid).is_err());
        // Over 64 logical processors, in groups: not pinned.
        assert!(auto_of(2, &like(0, 32)).is_err());
        // A process started on processors 8-39: the title's are its first 14, ours the rest.
        assert_eq!(auto_of(1, &like(8, 32)), Ok((0xffff_c000 << 8, 22, 23)));
        // The submitting and sending threads never share a processor, with each other or the rest, and the rest keep 8 or more.
        for n in 24..=64 {
            let p = placed(&like(0, n)).unwrap();
            let (submit, send, other) = (p.submit.unwrap(), p.send.unwrap(), p.other.unwrap());
            assert!(submit != send && other.count_ones() >= 8 && other & (submit | send) == 0, "{n}");
        }
    }

    #[test]
    fn what_is_asked_is_cut_to_the_processors_the_process_may_use() {
        let tuned = (Some(0xffff_c000), Some(14), Some(15));
        // All 32: as asked.
        assert_eq!(within(0xffff_ffff, tuned), tuned);
        // 16 logical processors: the two that exist stay; nobody is left with none.
        assert_eq!(within(0xffff, tuned), (Some(0xc000), Some(14), Some(15)));
        // 12: nothing of the mask exists, so it is as if not given.
        assert_eq!(within(0xfff, tuned), (None, None, None));
        // A process kept on 16-31: the mask is cut, the two processors are not its own.
        assert_eq!(within(0xffff_0000, tuned), (Some(0xffff_0000), None, None));
        assert_eq!(within(u64::MAX, (None, Some(63), None)), (None, Some(63), None));
        assert_eq!(mode_of(" auto "), Some(Mode::Auto));
        assert_eq!(mode_of("off"), Some(Mode::Off));
        assert_eq!(mode_of(""), Some(Mode::Manual));
        assert_eq!(mode_of("manual"), Some(Mode::Manual));
        assert_eq!(mode_of("on"), None);
        assert_ne!(cpus_allowed(), 0);
    }

    #[test]
    fn a_thread_placed_reads_back_its_mask() {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
        let (mut process, mut system) = (0usize, 0usize);
        // SAFETY: our own process, into locals.
        assert_ne!(unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) }, 0);
        // The highest processor this process may use, alone.
        let mask = 1u64 << (63 - (process as u64).leading_zeros());
        let now = std::thread::spawn(move || {
            keep_on("test", mask);
            affinity_now()
        });
        assert_eq!(now.join().unwrap(), mask);
    }
}
