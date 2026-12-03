//! `TIDEWALK_THIN_REPEAT=1`: what of a recording of 32 streams and more is
//! the same as in the one before it (the frame's long recording against the
//! last frame's). Off by default; it only counts.
//!
//! Why: that recording is translated anew every frame, 20 ms on one thread;
//! if most of its calls come again, a translation could be used again. How
//! much comes again, and what differs where it does not, was not known. The
//! thread that translates only copies the words when the recording closes;
//! a thread of the census compares.
//!
//! The same words are not the same translation: that also reads what the
//! words name (descriptor tables, constant and argument memory, resource
//! states). This counts words alone.

use super::*;
use std::collections::HashMap;
use std::sync::mpsc::SyncSender;

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TIDEWALK_THIN_REPEAT").is_some_and(|v| v == "1"))
}

/// One recording as it is compared.
#[derive(Default)]
struct Frame {
    words: Vec<u64>,
    /// Each call: where it begins in `words`, its words with the first, its hash.
    calls: Vec<(u32, u32, u64)>,
    /// Each draw with the calls since the draw before (and what follows the
    /// last draw): the hash of the calls, and how many.
    groups: Vec<(u64, u64)>,
    /// Each draw with all that is bound at it: all of it; but for root
    /// views; but for root views and constants.
    states: [Vec<u64>; 3],
}

/// Per pair of recordings compared, since the last line.
#[derive(Default)]
struct Counts {
    pairs: u64,
    whole: u64,
    calls: u64,
    place: u64,
    place_call: u64,
    anywhere: u64,
    in_order: u64,
    groups: u64,
    groups_anywhere: u64,
    groups_in_order: u64,
    draws: u64,
    states: [u64; 3],
    /// Calls with other words than the same call at that place before, by
    /// call and by the word (from 1; 15: that and later ones).
    other: HashMap<(u64, usize), u64>,
}

static COUNTS: std::sync::LazyLock<Mutex<Counts>> = std::sync::LazyLock::new(Mutex::default);

fn mix(h: u64, w: u64) -> u64 {
    (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95)
}

fn is_draw(op: u64) -> bool {
    [Plain::DRAW, Plain::DRAW_INDEXED, Plain::DISPATCH, Plain::DISPATCH_X, Plain::DISPATCH_MESH]
        .into_iter()
        .chain([Plain::DISPATCH_MESH_X, Plain::EXECUTE_INDIRECT])
        .any(|p| p as u64 == op)
}

/// The part of what is bound that call `op` sets (0: root views, 1: root
/// constants, 2: the rest) and where in it; none if it binds nothing.
fn binds(op: u64, w: &[u64]) -> Option<(usize, u64)> {
    let is = |ops: [u64; 2]| ops.contains(&op);
    let first = w.first().copied().unwrap_or(0);
    if is([Plain::COMPUTE_VIEW as u64, Plain::GRAPHICS_VIEW as u64]) {
        Some((0, first))
    } else if is([Plain::COMPUTE_CONSTANT as u64, Plain::GRAPHICS_CONSTANT as u64]) {
        Some((1, first | w.get(2).copied().unwrap_or(0) << 32))
    } else if is([COMPUTE_CONSTANTS, GRAPHICS_CONSTANTS]) {
        Some((1, first))
    } else if is([Plain::COMPUTE_TABLE as u64, Plain::GRAPHICS_TABLE as u64]) || op == VERTEX_BUFFERS {
        Some((2, first))
    } else if binds_only(op) || op == TARGETS {
        Some((2, 0))
    } else {
        None
    }
}

fn frame(kept: &[Vec<u64>]) -> Frame {
    let mut f = Frame::default();
    let mut bound: HashMap<(u64, u64), u64> = HashMap::new();
    let mut parts = [0u64; 3];
    let mut group = (0u64, 0u64);
    for stream in kept {
        let mut i = 0;
        while i < stream.len() {
            let head = stream[i];
            let (op, len) = (head & 0xffff, (head >> 16) as usize);
            // (Work of ours is named by an address this recording alone has.)
            let w = if op == EXTERNAL { &[][..] } else { &stream[i + 1..i + 1 + len] };
            i += 1 + len;
            // (An upload's block likewise, and it is no call of the title's.)
            if op == UPLOAD {
                continue;
            }
            let hash = w.iter().fold(mix(0, head), |h, &x| mix(h, x));
            f.calls.push((f.words.len() as u32, 1 + w.len() as u32, hash));
            f.words.push(head);
            f.words.extend_from_slice(w);
            group = (mix(group.0, hash), group.1 + 1);
            let set = if op == RESET || op == Plain::CLEAR_STATE as u64 {
                // Nothing is bound but the pipeline it names.
                bound.clear();
                parts = [0; 3];
                Some((2, Plain::SET_PIPELINE as u64, 0))
            } else {
                binds(op, w).map(|(part, slot)| (part, op, slot))
            };
            if let Some((part, op, slot)) = set {
                let now = w.iter().fold(mix(slot, op), |h, &x| mix(h, x));
                parts[part] ^= bound.insert((op, slot), now).unwrap_or(0) ^ now;
            } else if is_draw(op) {
                f.groups.push(std::mem::take(&mut group));
                for (states, bound) in f.states.iter_mut().zip([parts[0] ^ parts[1] ^ parts[2], parts[1] ^ parts[2], parts[2]]) {
                    states.push(mix(bound, hash));
                }
            }
        }
    }
    if group.1 > 0 {
        f.groups.push(group);
    }
    f
}

/// Of `now` (hashes with weights), the number and weight of those that are
/// in `was`, each of `was` taken once.
fn among(was: impl Iterator<Item = u64>, now: impl Iterator<Item = (u64, u64)>) -> (u64, u64) {
    let mut left: HashMap<u64, u32> = HashMap::new();
    for h in was {
        *left.entry(h).or_default() += 1;
    }
    let mut found = (0, 0);
    for (h, weight) in now {
        if let Some(n) = left.get_mut(&h).filter(|n| **n > 0) {
            *n -= 1;
            found = (found.0 + 1, found.1 + weight);
        }
    }
    found
}

/// Of `now`, the number and weight of the most that are in `was` in the
/// same order (the longest common subsequence; equal hashes weigh the same).
fn in_order(was: &[(u64, u64)], now: &[(u64, u64)]) -> (u64, u64) {
    // What both begin and end with is in it.
    let head = was.iter().zip(now).take_while(|(w, n)| w == n).count();
    let (was_rest, now_rest) = (&was[head..], &now[head..]);
    let tail = was_rest.iter().rev().zip(now_rest.iter().rev()).take_while(|(w, n)| w == n).count();
    let ends = now[..head].iter().chain(&now[now.len() - tail..]);
    let ends = ends.fold((0, 0), |f, g| (f.0 + 1, f.1 + g.1));
    let (was, now) = (&was_rest[..was_rest.len() - tail], &now_rest[..now_rest.len() - tail]);
    let mut row = vec![(0u64, 0u64); was.len() + 1];
    for n in now {
        let mut diagonal = (0, 0);
        for (i, w) in was.iter().enumerate() {
            let above = row[i + 1];
            row[i + 1] = if w.0 == n.0 { (diagonal.0 + 1, diagonal.1 + n.1) } else { above.max(row[i]) };
            diagonal = above;
        }
    }
    (ends.0 + row[was.len()].0, ends.1 + row[was.len()].1)
}

fn compare(was: &Frame, now: &Frame, c: &mut Counts) {
    c.pairs += 1;
    c.calls += now.calls.len() as u64;
    c.whole += u64::from(was.calls.len() == now.calls.len() && was.calls.iter().zip(&now.calls).all(|(w, n)| w.2 == n.2));
    for (w, n) in was.calls.iter().zip(&now.calls) {
        if w.2 == n.2 {
            c.place += 1;
            c.place_call += 1;
        } else if was.words[w.0 as usize] == now.words[n.0 as usize] {
            c.place_call += 1;
            let words = |call: &(u32, u32, u64)| call.0 as usize..(call.0 + call.1) as usize;
            let (w, n) = (&was.words[words(w)], &now.words[words(n)]);
            for (k, _) in w.iter().zip(n).enumerate().filter(|(_, (w, n))| w != n) {
                *c.other.entry((n[0] & 0xffff, k.min(15))).or_default() += 1;
            }
        }
    }
    c.anywhere += among(was.calls.iter().map(|c| c.2), now.calls.iter().map(|c| (c.2, 1))).0;
    c.groups += now.groups.len() as u64;
    c.groups_anywhere += among(was.groups.iter().map(|g| g.0), now.groups.iter().copied()).0;
    let aligned = in_order(&was.groups, &now.groups);
    c.groups_in_order += aligned.0;
    c.in_order += aligned.1;
    c.draws += now.states[0].len() as u64;
    for (k, (w, n)) in was.states.iter().zip(&now.states).enumerate() {
        c.states[k] += among(w.iter().copied(), n.iter().map(|&h| (h, 1))).0;
    }
}

/// A recording of 32 streams and more closed; `kept` its streams.
pub(super) fn closed(kept: &[Vec<u64>]) {
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    static TO: OnceLock<Option<SyncSender<(u64, Vec<Vec<u64>>)>>> = OnceLock::new();
    let to = TO.get_or_init(|| {
        let (to, from) = std::sync::mpsc::sync_channel::<(u64, Vec<Vec<u64>>)>(2);
        let compares = move || {
            let mut last: Option<(u64, Frame)> = None;
            for (number, kept) in from {
                let now = frame(&kept);
                // (One left out because the thread was behind: no pair.)
                if let Some((before, was)) = &last
                    && before + 1 == number
                {
                    compare(was, &now, &mut held(&COUNTS));
                }
                last = Some((number, now));
            }
        };
        std::thread::Builder::new().name("tidewalk-list-repeat".into()).spawn(compares).ok().map(|_| to)
    });
    if let Some(to) = to {
        let _ = to.try_send((NUMBER.fetch_add(1, Relaxed), kept.to_vec()));
    }
}

/// For the frame-rate line.
pub(super) fn line() {
    let c = std::mem::take(&mut *held(&COUNTS));
    if c.pairs == 0 {
        return;
    }
    let pair = |n: u64| n as f64 / c.pairs as f64;
    let of = |n: u64, all: u64| if all == 0 { 0.0 } else { 100.0 * n as f64 / all as f64 };
    let mut other: Vec<(u64, (u64, usize))> = c.other.iter().map(|(&k, &n)| (n, k)).collect();
    other.sort_unstable_by(|a, b| b.cmp(a));
    let other: Vec<String> =
        other.iter().take(16).map(|&(n, (op, word))| format!("{} word {word} {:.1}", op_name(op), pair(n))).collect();
    tracing::info!(
        "a recording of 32 streams and more against the one before it, per pair (TIDEWALK_THIN_REPEAT): {} pairs, {} the same throughout; calls {:.0}: the same at the same place {:.2} %, the same call there {:.2} %, the same anywhere {:.2} %, in draw groups the same in order {:.2} %; draw groups {:.0}: the same anywhere {:.2} %, in order {:.2} %; draws {:.0}: all that is bound the same as at a draw before {:.2} %, but for root views {:.2} %, but for root views and constants {:.2} %; calls with other words than the same call there before, by call and word: {}",
        c.pairs,
        c.whole,
        pair(c.calls),
        of(c.place, c.calls),
        of(c.place_call, c.calls),
        of(c.anywhere, c.calls),
        of(c.in_order, c.calls),
        pair(c.groups),
        of(c.groups_anywhere, c.groups),
        of(c.groups_in_order, c.groups),
        pair(c.draws),
        of(c.states[0], c.draws),
        of(c.states[1], c.draws),
        of(c.states[2], c.draws),
        other.join(", ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(op: u64, args: &[u64]) -> Vec<u64> {
        let mut words = vec![op | (args.len() as u64) << 16];
        words.extend_from_slice(args);
        words
    }

    /// A draw of `vertices` with root view `view` bound at slot 1 and a
    /// table at slot 0.
    fn drawn(view: u64, vertices: u64) -> Vec<u64> {
        [
            call(Plain::GRAPHICS_TABLE as u64, &[0, 0x40]),
            call(Plain::GRAPHICS_VIEW as u64, &[1, view]),
            call(Plain::DRAW as u64, &[vertices, 1, 0, 0]),
        ]
        .concat()
    }

    fn compared(was: &[Vec<u64>], now: &[Vec<u64>]) -> Counts {
        let mut c = Counts::default();
        compare(&frame(was), &frame(now), &mut c);
        c
    }

    #[test]
    fn the_same_recording_is_the_same_in_every_count() {
        let streams = [drawn(0x100, 3), [drawn(0x200, 6), call(CLOSE, &[])].concat()];
        let c = compared(&streams, &streams);
        assert_eq!((c.pairs, c.whole, c.calls), (1, 1, 7));
        assert_eq!((c.place, c.place_call, c.anywhere, c.in_order), (7, 7, 7, 7));
        assert_eq!((c.groups, c.groups_anywhere, c.groups_in_order), (3, 3, 3));
        assert_eq!((c.draws, c.states), (2, [2, 2, 2]));
        assert!(c.other.is_empty());
        // Where the streams are cut makes no difference.
        let one = [streams.concat()];
        assert_eq!(compared(&streams, &one).whole, 1);
    }

    #[test]
    fn a_draw_put_in_front_shifts_the_places_and_not_the_order() {
        let was = [drawn(0x100, 3), drawn(0x200, 6)];
        let now = [drawn(0x300, 9), drawn(0x100, 3), drawn(0x200, 6)];
        let c = compared(&was, &now);
        assert_eq!((c.whole, c.calls), (0, 9));
        // (The table call is the same in every draw.)
        assert_eq!(c.place, 2);
        assert_eq!((c.anywhere, c.in_order), (6, 6));
        assert_eq!((c.groups, c.groups_anywhere, c.groups_in_order), (3, 2, 2));
        assert_eq!((c.draws, c.states), (3, [2, 2, 2]));
    }

    #[test]
    fn another_root_view_is_told_from_the_rest_of_what_is_bound() {
        let was = [drawn(0x100, 3), drawn(0x200, 6)];
        let now = [drawn(0x108, 3), drawn(0x200, 6)];
        let c = compared(&was, &now);
        assert_eq!((c.place, c.place_call), (5, 6));
        assert_eq!(c.other.get(&(Plain::GRAPHICS_VIEW as u64, 2)), Some(&1));
        assert_eq!(c.other.len(), 1);
        assert_eq!(c.states, [1, 2, 2]);
        // Another constant: bound, and no root view.
        let constant = |value| [call(Plain::GRAPHICS_CONSTANT as u64, &[2, value, 0]), drawn(0x100, 3)].concat();
        assert_eq!(compared(&[constant(7)], &[constant(8)]).states, [0, 0, 1]);
        // What a draw before bound stays bound, and a reset unbinds it.
        let then = |reset: bool| {
            let between = if reset { call(RESET, &[0]) } else { Vec::new() };
            [call(Plain::STENCIL_REF as u64, &[5]), drawn(0x100, 3), between, drawn(0x100, 3)].concat()
        };
        assert_eq!(compared(&[then(false)], &[then(true)]).states, [1, 1, 1]);
    }

    #[test]
    fn the_longest_run_in_order_is_found_between_equal_ends() {
        let g = |hashes: &[u64]| hashes.iter().map(|&h| (h, h * 10)).collect::<Vec<_>>();
        assert_eq!(in_order(&g(&[1, 2, 3, 4]), &g(&[2, 9, 3, 4, 1])), (3, 90));
        // (Of two as long, the one that weighs more.)
        assert_eq!(in_order(&g(&[1, 2, 3, 4, 5]), &g(&[1, 3, 2, 4, 5])), (4, 130));
        assert_eq!(in_order(&g(&[1, 2]), &g(&[1, 2])), (2, 30));
        assert_eq!(in_order(&g(&[]), &g(&[1])), (0, 0));
        assert_eq!(in_order(&g(&[1, 1]), &g(&[1])), (1, 10));
        assert_eq!(among([1, 1, 2].into_iter(), [(1, 5), (1, 5), (1, 5), (3, 1)].into_iter()), (2, 10));
    }
}
