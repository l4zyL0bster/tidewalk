//! Diagnostics, `TIDEWALK_STAGE_OVERLAP=1`: whether a submission's memory
//! sync (its refreshes of host copies and of textures' staging buffers, and
//! the heaps' records, all read from title memory) could run while the
//! previous submission's steps run, on another thread (two stages of the
//! preparing). The title memory the previous submission's steps wrote on the
//! CPU is kept as exact byte ranges: its title buffer copies and its copies
//! at their place. A step of ours (`Step::Run`) may write anywhere, so a
//! submission behind one always waits. Per submission: its refreshes, those
//! whose range meets those writes, and the bytes where they meet.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use super::{HostList, Step};

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("TIDEWALK_STAGE_OVERLAP"))
}

/// What the steps of the submission being prepared wrote on the CPU.
struct Writes {
    /// Title memory: from, to.
    ranges: Vec<(usize, usize)>,
    /// Into a shader-visible heap's records (the next heap sync reads them).
    heaps: bool,
    /// A step of ours ran: it may write any title memory.
    anywhere: bool,
}

static WRITES: Mutex<Writes> = Mutex::new(Writes { ranges: Vec::new(), heaps: false, anywhere: false });

/// Since the last line: submissions, those that would wait, refreshes,
/// refreshes met, bytes met, textures, textures met, submissions behind
/// heap records written, behind a step of ours, ranges written, bytes written.
static SUMS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

/// A step wrote `len` bytes of title memory at `at`.
pub(super) fn wrote(at: usize, len: usize) {
    let mut w = WRITES.lock().unwrap_or_else(|e| e.into_inner());
    w.ranges.push((at, at + len));
    w.heaps |= crate::descriptor::in_shader_heap(at, len);
}

/// A step of ours ran.
pub(super) fn anywhere() {
    WRITES.lock().unwrap_or_else(|e| e.into_inner()).anywhere = true;
}

/// Sorted and joined where they overlap or touch.
fn merged(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (from, to) in ranges {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    out
}

/// The bytes of `from..to` inside `ranges` (as [`merged`] gives them).
fn met(ranges: &[(usize, usize)], from: usize, to: usize) -> u64 {
    let first = ranges.partition_point(|r| r.1 <= from);
    ranges[first..].iter().take_while(|r| r.0 < to).map(|r| (r.1.min(to) - r.0.max(from)) as u64).sum()
}

/// A submission begins: its refreshes against what the one before wrote.
pub(super) fn begin(runs: &[&HostList]) {
    let w = std::mem::replace(
        &mut *WRITES.lock().unwrap_or_else(|e| e.into_inner()),
        Writes { ranges: Vec::new(), heaps: false, anywhere: false },
    );
    let (count, written) = (w.ranges.len() as u64, w.ranges.iter().map(|r| (r.1 - r.0) as u64).sum::<u64>());
    let ranges = merged(w.ranges);
    let [mut n, mut hit, mut bytes, mut textures, mut textures_hit] = [0u64; 5];
    for list in runs {
        for step in &list.deferred().copies {
            match step {
                Step::Refresh(_, at, len) => {
                    let b = met(&ranges, *at, *at + *len);
                    n += 1;
                    hit += u64::from(b > 0);
                    bytes += b;
                }
                Step::Texture(staging) => {
                    let (at, len) = staging.memory();
                    textures += 1;
                    textures_hit += u64::from(met(&ranges, at, at + len) > 0);
                }
                _ => {}
            }
        }
    }
    let waits = hit + textures_hit > 0 || w.heaps || w.anywhere;
    for (sum, v) in SUMS.iter().zip([
        1,
        u64::from(waits),
        n,
        hit,
        bytes,
        textures,
        textures_hit,
        u64::from(w.heaps),
        u64::from(w.anywhere),
        count,
        written,
    ]) {
        sum.fetch_add(v, Relaxed);
    }
}

/// For the frame line.
pub(super) fn line(frames: f64) {
    let s = SUMS.each_ref().map(|a| a.swap(0, Relaxed));
    if s[0] == 0 {
        return;
    }
    let f = |i: usize| s[i] as f64 / frames;
    tracing::info!(
        "two stages of the preparing (TIDEWALK_STAGE_OVERLAP=1), per frame: {:.1} submissions, {:.1} would wait for the \
         previous one's steps ({:.0}%); refreshes {:.0}, {:.1} meet what the previous submission's steps wrote ({:.1} KiB); \
         textures {:.0}, {:.1} meet; behind heap records written {:.1}, behind a step of ours {:.1}; the steps wrote \
         {:.0} ranges, {:.1} KiB (exact byte ranges)",
        f(0),
        f(1),
        s[1] as f64 * 100.0 / s[0] as f64,
        f(2),
        f(3),
        f(4) / 1024.0,
        f(5),
        f(6),
        f(7),
        f(8),
        f(9),
        f(10) / 1024.0,
    );
}

#[cfg(test)]
mod tests {
    use super::{merged, met};

    #[test]
    fn overlap_counts_the_bytes_where_ranges_meet() {
        let ranges = merged(vec![(30, 40), (10, 20), (15, 25), (40, 45)]);
        assert_eq!(ranges, [(10, 25), (30, 45)]);
        assert_eq!(met(&ranges, 0, 10), 0);
        assert_eq!(met(&ranges, 25, 30), 0);
        assert_eq!(met(&ranges, 20, 35), 10);
        assert_eq!(met(&ranges, 0, 100), 30);
        assert_eq!(met(&[], 0, 100), 0);
    }
}
