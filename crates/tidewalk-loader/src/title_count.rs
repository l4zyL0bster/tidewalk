//! Counts of calls in the title's code, at places a file outside the repository names
//! (`TIDEWALK_TITLE_COUNT=<file>`; off without it): what a change to the title does to its own
//! work, a frame.
//!
//! A line each, `#` starts a comment. `<offset> <bytes> <label>`: the function at that offset in
//! the image whose first bytes are these (whole instructions, position independent, 5 bytes or
//! more), or, when the bytes are a `call rel32`, that one call. `<offset> <label>`: the 32-bit
//! value at that offset, read at each report. Every 10 s one log line gives each place's calls
//! since the start, in all and by thread (the thread's id), and the values.

use std::cell::Cell;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

use crate::callhook::{self, Before, Regs};
use crate::title_patch::{hex, offset};

/// Places counted at most, and threads told apart at most.
const SITES: usize = 16;
const THREADS: usize = 64;

static COUNTS: [[AtomicU64; THREADS]; SITES] = [const { [const { AtomicU64::new(0) }; THREADS] }; SITES];
static IDS: [AtomicU32; THREADS] = [const { AtomicU32::new(0) }; THREADS];
static NEXT: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// This thread's column in [`COUNTS`], once it has one.
    static SLOT: Cell<usize> = const { Cell::new(usize::MAX) };
}

/// The routine a hook calls: one more call of place `SITE` on this thread.
unsafe extern "C" fn count<const SITE: usize>(_: *mut Regs) {
    let slot = SLOT.with(|slot| {
        if slot.get() == usize::MAX {
            // shortcut: threads past the 64th share the last column, more columns when a title
            // runs these places on more threads.
            let new = NEXT.fetch_add(1, Relaxed).min(THREADS - 1);
            // SAFETY: no arguments, cannot fail.
            IDS[new].store(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }, Relaxed);
            slot.set(new);
        }
        slot.get()
    });
    COUNTS[SITE][slot].fetch_add(1, Relaxed);
}

/// A hook routine of its own for each place: the thunk passes nothing that names the place.
const ROUTINES: [Before; SITES] = [
    count::<0>,
    count::<1>,
    count::<2>,
    count::<3>,
    count::<4>,
    count::<5>,
    count::<6>,
    count::<7>,
    count::<8>,
    count::<9>,
    count::<10>,
    count::<11>,
    count::<12>,
    count::<13>,
    count::<14>,
    count::<15>,
];

/// One line of the file.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    Calls { offset: usize, bytes: Vec<u8>, label: String },
    Value { offset: usize, label: String },
}

/// The file's lines, and the numbers (from 1) of those that are neither kind.
pub fn parse(text: &str) -> (Vec<Line>, Vec<usize>) {
    let (mut lines, mut bad) = (Vec::new(), Vec::new());
    for (n, line) in text.lines().enumerate() {
        let fields: Vec<&str> = line.split('#').next().unwrap_or_default().split_whitespace().collect();
        let read = match fields[..] {
            [] => continue,
            [at, label] => offset(at).map(|offset| Line::Value { offset, label: label.to_owned() }),
            [at, bytes, label] => offset(at).zip(hex(bytes)).map(|(offset, bytes)| Line::Calls { offset, bytes, label: label.to_owned() }),
            _ => None,
        };
        match read {
            Some(read) => lines.push(read),
            None => bad.push(n + 1),
        }
    }
    (lines, bad)
}

/// Each place's calls so far: `label=all [thread:calls ...]`.
fn report(labels: &[String]) -> String {
    let threads = NEXT.load(Relaxed).min(THREADS);
    let place = |(site, label): (usize, &String)| {
        let by: Vec<(u32, u64)> =
            (0..threads).map(|t| (IDS[t].load(Relaxed), COUNTS[site][t].load(Relaxed))).filter(|&(_, calls)| calls != 0).collect();
        let all: u64 = by.iter().map(|&(_, calls)| calls).sum();
        let by: Vec<String> = by.iter().map(|(id, calls)| format!("{id}:{calls}")).collect();
        format!("{label}={all} [{}]", by.join(" "))
    };
    labels.iter().enumerate().map(place).collect::<Vec<_>>().join("; ")
}

/// Hooks the places the file `TIDEWALK_TITLE_COUNT` names in the image at `base` and starts the
/// thread that reports them.
///
/// # Safety
/// `base..base + size` is the mapped image, which stays mapped, and none of its code runs yet.
pub unsafe fn apply_asked(base: usize, size: usize) {
    let Some(file) = std::env::var_os("TIDEWALK_TITLE_COUNT") else {
        return;
    };
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) => {
            tracing::warn!(file = %file.display(), %error, "TIDEWALK_TITLE_COUNT: the file cannot be read: nothing is counted");
            return;
        }
    };
    let (lines, bad) = parse(&text);
    for line in bad {
        tracing::warn!(line, "TIDEWALK_TITLE_COUNT: not `<offset> <bytes> <label>` nor `<offset> <label>`: line refused");
    }
    let inside = |offset: usize, len: usize| offset.checked_add(len).is_some_and(|end| end <= size);
    let (mut labels, mut values) = (Vec::new(), Vec::new());
    for line in lines {
        match line {
            Line::Value { offset, label } if inside(offset, 4) => values.push((base + offset, label)),
            Line::Calls { offset, bytes, label } if inside(offset, bytes.len()) && labels.len() < SITES => {
                let (at, routine) = (base + offset, ROUTINES[labels.len()]);
                let hooked = match bytes[..] {
                    // SAFETY: inside the image, whose code does not run yet; the bytes are checked there.
                    [0xe8, a, b, c, d] => unsafe {
                        callhook::redirect_call(at, (at + 5).wrapping_add_signed(i32::from_le_bytes([a, b, c, d]) as isize), routine)
                    },
                    // SAFETY: as above; that the bytes are whole instructions is the file's promise.
                    _ => unsafe { callhook::hook_entry(at, &bytes, routine) },
                };
                match hooked {
                    Ok(()) => labels.push(label),
                    Err(error) => tracing::warn!(label, %error, "TIDEWALK_TITLE_COUNT: place refused"),
                }
            }
            Line::Value { label, .. } | Line::Calls { label, .. } => {
                tracing::warn!(label, "TIDEWALK_TITLE_COUNT: outside the image, or more than 16 places: line refused");
            }
        }
    }
    tracing::info!(places = labels.len(), values = values.len(), "calls in the title's code are counted (TIDEWALK_TITLE_COUNT)");
    if labels.is_empty() && values.is_empty() {
        return;
    }
    let reporter = move || loop {
        std::thread::sleep(std::time::Duration::from_secs(10));
        // SAFETY: four bytes inside the image, which stays mapped; a value the title is writing
        // may be read half old.
        let values: Vec<String> = values.iter().map(|(at, label)| format!("{label}={}", unsafe { (*at as *const u32).read_unaligned() })).collect();
        tracing::info!("title counts: {}; values: {}", report(&labels), values.join(" "));
    };
    if let Err(error) = std::thread::Builder::new().name("tidewalk-title-count".into()).spawn(reporter) {
        tracing::warn!(%error, "TIDEWALK_TITLE_COUNT: no thread to report the counts");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_read_and_bad_ones_named() {
        let (lines, bad) = parse("# places\n10 4157 entry\n20 e801020304 call # one call\n0x30 value\n40\n50 4g x\n60 41 a b\nzz v\n");
        assert_eq!(
            lines,
            [
                Line::Calls { offset: 0x10, bytes: vec![0x41, 0x57], label: "entry".into() },
                Line::Calls { offset: 0x20, bytes: vec![0xe8, 1, 2, 3, 4], label: "call".into() },
                Line::Value { offset: 0x30, label: "value".into() },
            ]
        );
        assert_eq!(bad, [5, 6, 7, 8]);
    }

    #[test]
    fn calls_are_counted_by_place_and_thread() {
        // SAFETY: the routines read nothing through their argument.
        unsafe {
            count::<3>(std::ptr::null_mut());
            count::<3>(std::ptr::null_mut());
            std::thread::spawn(|| count::<3>(std::ptr::null_mut())).join().unwrap();
        }
        let line = report(&["a".into(), "b".into(), "c".into(), "d".into()]);
        // SAFETY: no arguments, cannot fail.
        let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        assert!(line.starts_with("a=0 []; b=0 []; c=0 []; d=3 ["), "{line}");
        assert!(line.contains(&format!("{me}:2")), "{line}");
    }
}
