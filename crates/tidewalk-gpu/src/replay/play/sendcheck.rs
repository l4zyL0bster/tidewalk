//! `--send-check`: what sending only the changed words would leave on the
//! card, looked at on the replayed frame.
//!
//! A send up copies whole 4 KiB parts of a copy's CPU side, as the title
//! wrote them, to its card side. `TIDEWALK_SEND_CHANGED` sends only the
//! words where the CPU side changed: it rests on the card holding what the
//! CPU side held before (`was`). For each send of the frame this looks at
//! three things at the moment the copy runs: what the card holds (`card`),
//! what the CPU side held before the submission's take (`was`) and what is
//! sent (`new`). A word with `new == was` and `card != new` is one the
//! changed-only send would leave wrong. Each such word is put down to the
//! frame's start (the card held it already then: written in an earlier
//! frame) or to the list of this frame that wrote it.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::*;

const PIECE: u64 = 64 << 10;
const PAGE: u64 = 4 << 10;
/// Block sizes looked at for a send that compares with the card.
const BLOCKS: [usize; 5] = [64, 128, 256, 1024, 4096];
/// The name the host layer gives the memory a submission's sends come from.
const SENDS: &str = "bytes a submission sends up";

/// A send up: from a submission's own bytes to a card side, with the CPU
/// side of that card side if the frame has it.
struct Send {
    submit: usize,
    src: u32,
    src_at: u64,
    dst: u32,
    cpu: Option<u32>,
    at: u64,
    len: u64,
}

/// What a word looks like at a send, counted.
#[derive(Default, Debug, PartialEq)]
pub(super) struct Counts {
    pub(super) words: u64,
    /// `new != was`: the changed-only send takes it.
    pub(super) changed: u64,
    /// `new == card`: the send brings nothing new to the card.
    pub(super) same: u64,
    /// `new == was` and `card != new`: left wrong by a changed-only send.
    pub(super) wrong: u64,
}

/// Counts the words of one send: `card`, `was`, `new` as bytes of the same
/// length; calls `wrong` with the offset of each word left wrong.
pub(super) fn count(card: &[u8], was: &[u8], new: &[u8], counts: &mut Counts, mut wrong: impl FnMut(usize)) {
    let word = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    for at in (0..new.len() / 4 * 4).step_by(4) {
        let (c, w, n) = (word(card, at), word(was, at), word(new, at));
        counts.words += 1;
        counts.changed += u64::from(n != w);
        counts.same += u64::from(n == c);
        if n == w && c != n {
            counts.wrong += 1;
            wrong(at);
        }
    }
}

/// Of `len` bytes, by word offset: adds to `totals` the words `sent` says go
/// up, the runs they make, those runs of up to 256 bytes, and the words not
/// sent where the card holds another value (`differs`).
pub(super) fn tally(len: usize, sent: impl Fn(usize) -> bool, differs: impl Fn(usize) -> bool, totals: &mut [u64; 4]) {
    let mut run = 0u64;
    for i in (0..len).step_by(4) {
        if sent(i) {
            totals[0] += 1;
            run += 1;
        } else {
            totals[3] += u64::from(differs(i));
        }
        if run != 0 && (i + 4 >= len || !sent(i + 4)) {
            totals[1] += 1;
            totals[2] += u64::from(run * 4 <= 256);
            run = 0;
        }
    }
}

impl Player {
    fn sends(&self, submits: &[Vec<Vec<Cmd>>]) -> Vec<Send> {
        // CPU sides: committed buffers (placed ones of the same name are title
        // buffers in place, not CPU sides).
        let by_name: HashMap<(&str, u64), u32> = self
            .frame
            .resources
            .iter()
            .filter(|r| self.objects.contains_key(&r.id) && matches!(r.place, Place::Committed { .. }))
            .map(|r| ((r.name.as_str(), r.desc.width), r.id))
            .collect();
        let width = |id: u32| self.objects.get(&id).map_or(0, |o| self.frame.resources[o.index].desc.width);
        let name = |id: u32| self.objects.get(&id).map_or("", |o| self.frame.resources[o.index].name.as_str());
        let mut out = Vec::new();
        for (submit, lists) in submits.iter().enumerate() {
            for c in lists.iter().flatten() {
                if let Cmd::CopyBuffer { dst, dst_at, src, src_at, len } = c
                    && name(*src) == SENDS
                {
                    let cpu = name(*dst).strip_suffix(" on the card").and_then(|n| by_name.get(&(n, width(*dst))).copied());
                    out.push(Send { submit, src: *src, src_at: *src_at, dst: *dst, cpu, at: *dst_at, len: *len });
                }
            }
        }
        out
    }

    pub(super) fn run_lists(&mut self, lists: &[Built]) -> Result<()> {
        let all: Vec<Option<ID3D12CommandList>> =
            lists.iter().map(|l| l.list.cast::<ID3D12CommandList>().map(Some)).collect::<std::result::Result<_, _>>()?;
        if !all.is_empty() {
            // SAFETY: closed lists, waited for.
            unsafe { self.worker.queue.ExecuteCommandLists(&all) };
            self.worker.idle().context("the card was lost")?;
        }
        Ok(())
    }

    /// Runs the frame once, submission by submission, and says what a send
    /// of only the changed words would have left wrong, and who wrote it.
    pub fn send_check(&mut self, o: &Options, say: &mut dyn FnMut(String)) -> Result<()> {
        let mut report = Report::default();
        self.set_merging(o.merge)?;
        let submits = self.edited(o, &mut report, &[]);
        let built = self.build(&submits, o)?;
        let sends = self.sends(&submits);
        let ress: HashMap<u32, ID3D12Resource> = sends
            .iter()
            .flat_map(|s| [Some(s.src), Some(s.dst), s.cpu])
            .flatten()
            .map(|id| (id, self.objects[&id].res.clone()))
            .collect();
        let res = |id: u32| ress[&id].clone();
        let unpaired: u64 = sends.iter().filter(|s| s.cpu.is_none()).map(|s| s.len).sum();
        say(format!(
            "{} sends of {} MB; {} of them ({} MB) to card sides without a CPU side in the frame (not looked at)",
            sends.len(),
            sends.iter().map(|s| s.len).sum::<u64>() as f64 / 1e6,
            sends.iter().filter(|s| s.cpu.is_none()).count(),
            unpaired as f64 / 1e6
        ));
        let paired: Vec<&Send> = sends.iter().filter(|s| s.cpu.is_some()).collect();
        self.restore(true)?;
        self.fresh = false;
        // The frame's start: card and CPU side of every range sent.
        let mut asked = Vec::new();
        for s in &paired {
            asked.push((res(s.dst), s.at, s.len));
            asked.push((res(s.cpu.unwrap_or_default()), s.at, s.len));
        }
        let start = self.slices(&asked)?;
        // The frame's start, whole copies: where the card side holds what
        // the CPU side does not, by 4 KiB page, 64 KiB piece and copy.
        let mut copies: Vec<(u32, u32)> = paired.iter().map(|s| (s.dst, s.cpu.unwrap_or_default())).collect();
        copies.sort_unstable();
        copies.dedup();
        let (mut pages, mut pieces, mut whole) = (HashSet::new(), HashSet::new(), HashSet::new());
        let mut zeros = 0;
        for &(dst, cpu) in &copies {
            let len = self.frame.resources[self.objects[&dst].index].desc.width;
            let both = self.slices(&[(res(dst), 0, len), (res(cpu), 0, len)])?;
            zeros += usize::from(both[1].iter().all(|&b| b == 0));
            for page in 0..len.div_ceil(PAGE) {
                let (a, b) = ((page * PAGE) as usize, ((page + 1) * PAGE).min(len) as usize);
                if both[0][a..b] != both[1][a..b] {
                    pages.insert((dst, page));
                    pieces.insert((dst, page * PAGE / PIECE));
                    whole.insert(dst);
                }
            }
        }
        say(format!(
            "at the frame's start, of {} copies sent to: {} hold other bytes on the card than on the CPU side, in {} pieces of 64 KiB and {} pages of 4 KiB",
            copies.len(),
            whole.len(),
            pieces.len(),
            pages.len()
        ));
        // The recorder keeps what the CPU writes only where the card reads it:
        // a CPU side the card never reads (with `TIDEWALK_SEND_OWN`, on by
        // default, sends come from a submission's own bytes) is zeros here,
        // and `was` below means nothing for it.
        say(format!(
            "{zeros} of the {} CPU sides hold only zeros in the capture: not recorded (the card does not read them); what follows \
             of `was` holds only for the others",
            copies.len()
        ));
        for &dst in &whole {
            say(format!(
                "  {}: {} pieces, {} pages",
                self.called(dst),
                pieces.iter().filter(|p| p.0 == dst).count(),
                pages.iter().filter(|p| p.0 == dst).count()
            ));
        }
        // What goes up by each rule: whole (today), changed words only, and
        // changed words but whole where the card may differ by page, piece
        // or copy: words, runs, runs of up to 256 bytes, words left wrong.
        let names = ["whole pages (today)", "changed words only", "changed, whole pages that differ", "changed, whole pieces that differ", "changed, whole copies that differ"];
        let mut rules = [[0u64; 4]; 5];
        let mut blocks = [[0u64; 3]; BLOCKS.len()];
        let mut all = Counts::default();
        // Wrong words by (card side, piece): count, of them the card held at
        // the start, a few examples; and every wrong word (send, offset).
        let mut by: BTreeMap<(u32, u64), (u64, u64, Vec<String>)> = BTreeMap::new();
        let mut wrong_words: Vec<(u32, u64, u32)> = Vec::new();
        for (i, (delta, lists)) in built.steps.iter().enumerate() {
            let here: Vec<usize> = (0..paired.len()).filter(|&k| paired[k].submit == i).collect();
            let was = self.slices(&here.iter().map(|&k| (res(paired[k].cpu.unwrap_or_default()), paired[k].at, paired[k].len)).collect::<Vec<_>>())?;
            if let Some(d) = delta {
                self.run_lists(std::slice::from_ref(d))?;
            }
            let mut asked = Vec::new();
            for &k in &here {
                let s = paired[k];
                asked.push((res(s.dst), s.at, s.len));
                asked.push((res(s.src), s.src_at, s.len));
            }
            let now = self.slices(&asked)?;
            for (j, &k) in here.iter().enumerate() {
                let s = paired[k];
                let (card, new, was) = (&now[2 * j], &now[2 * j + 1], &was[j]);
                let word = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
                // Blocks of each size (from the copy's offset 0) that hold a
                // word the card does not have: what a send that compares
                // with the card's own bytes block by block must bring.
                for (n, size) in BLOCKS.iter().enumerate() {
                    let mut at = 0usize;
                    while at < new.len() {
                        let end = (((s.at as usize + at) / size + 1) * size - s.at as usize).min(new.len());
                        blocks[n][0] += 1;
                        if card[at..end] != new[at..end] {
                            blocks[n][1] += 1;
                            blocks[n][2] += (end - at) as u64;
                        }
                        at = end;
                    }
                }
                for (r, totals) in rules.iter_mut().enumerate() {
                    let sent = |i: usize| {
                        let at = s.at + i as u64;
                        match r {
                            0 => true,
                            1 => word(new, i) != word(was, i),
                            _ => {
                                word(new, i) != word(was, i)
                                    || match r {
                                        2 => pages.contains(&(s.dst, at / PAGE)),
                                        3 => pieces.contains(&(s.dst, at / PIECE)),
                                        _ => whole.contains(&s.dst),
                                    }
                            }
                        }
                    };
                    tally(new.len() / 4 * 4, sent, |i| word(card, i) != word(new, i), totals);
                }
                let (c0, w0) = (&start[2 * k], &start[2 * k + 1]);
                count(card, was, new, &mut all, |at| {
                    let w = |b: &[u8]| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
                    let e = by.entry((s.dst, (s.at + at as u64) / PIECE)).or_default();
                    e.0 += 1;
                    e.1 += u64::from(w(c0) == w(card) && w(c0) != w(w0));
                    if e.2.len() < 4 {
                        e.2.push(format!(
                            "submission {i} +{:#x}: card {:#x} (at the start {:#x}), was {:#x} (at the start {:#x}), sent {:#x}",
                            s.at + at as u64,
                            w(card),
                            w(c0),
                            w(was),
                            w(w0),
                            w(new)
                        ));
                    }
                    wrong_words.push((s.dst, s.at + at as u64, w(card)));
                });
            }
            self.run_lists(lists)?;
        }
        say(format!(
            "words sent {}: {} changed since the CPU side's last take ({:.1}%), {} the card held already ({:.1}%); {} left wrong by a \
             changed-only send",
            all.words,
            all.changed,
            100.0 * all.changed as f64 / all.words.max(1) as f64,
            all.same,
            100.0 * all.same as f64 / all.words.max(1) as f64,
            all.wrong
        ));
        for (name, [words, runs, short, wrong]) in names.iter().zip(rules) {
            say(format!(
                "  {name}: {:.2} MB in {runs} runs ({short} of up to 256 bytes), {wrong} words left wrong",
                (words * 4) as f64 / 1e6
            ));
        }
        for (size, [n, differ, bytes]) in BLOCKS.iter().zip(blocks) {
            say(format!(
                "  blocks of {size} bytes: {differ} of {n} hold a word the card does not have, {:.2} MB",
                bytes as f64 / 1e6
            ));
        }
        let held: u64 = by.values().map(|e| e.1).sum();
        say(format!(
            "of the wrong words, {held} the card held already at the frame's start (an earlier frame wrote them), {} written in this frame",
            all.wrong - held
        ));
        let mut ranked: Vec<_> = by.iter().collect();
        ranked.sort_by_key(|b| std::cmp::Reverse(b.1.0));
        for ((id, piece), (n, early, some)) in ranked.iter().take(40) {
            say(format!("  {} piece {piece:#x}: {n} words, {early} held at the start", self.called(*id)));
            for line in some {
                say(format!("      {line}"));
            }
        }
        if wrong_words.is_empty() {
            return Ok(());
        }
        // Again, list by list: which list of this frame put each wrong
        // word's value on the card.
        let mut look: Vec<(u32, u64, u32)> = wrong_words;
        look.sort_unstable();
        look.dedup_by_key(|w| (w.0, w.1));
        look.truncate(1 << 16);
        self.restore(true)?;
        self.fresh = false;
        let asked: Vec<_> = look.iter().map(|w| (res(w.0), w.1, 4)).collect();
        let mut last = self.slices(&asked)?;
        let mut who: BTreeMap<(usize, usize, usize), (u64, BTreeMap<u32, u64>)> = BTreeMap::new();
        let mut place = 0usize;
        for (i, (delta, lists)) in built.steps.iter().enumerate() {
            if let Some(d) = delta {
                self.run_lists(std::slice::from_ref(d))?;
            }
            for (j, l) in lists.iter().enumerate() {
                self.run_lists(std::slice::from_ref(l))?;
                let now = self.slices(&asked)?;
                for (k, (a, b)) in last.iter().zip(&now).enumerate() {
                    if a != b {
                        let e = who.entry((i, place, j)).or_default();
                        e.0 += 1;
                        *e.1.entry(look[k].0).or_default() += 1;
                    }
                }
                last = now;
                place += 1;
            }
        }
        say(format!("lists of this frame that changed the wrong words on the card ({} words looked at):", look.len()));
        for ((submit, list, j), (n, ids)) in &who {
            let names: Vec<String> = submits[*submit].get(*j).map_or(Vec::new(), |cmds| {
                let mut seen: Vec<String> = Vec::new();
                for c in cmds {
                    if let Cmd::Pipeline { pso } = c
                        && let Some(p) = self.frame.pipelines.iter().find(|p| p.id == *pso)
                        && !seen.contains(&p.name)
                    {
                        seen.push(p.name.clone());
                    }
                }
                seen
            });
            say(format!("  submission {submit} list {list}: {n} word changes, in {}", ids.len()));
            for (id, n) in ids.iter().take(4) {
                say(format!("      {n} of {}", self.called(*id)));
            }
            say(format!("      its pipelines: {}", names.iter().take(8).cloned().collect::<Vec<_>>().join("; ")));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn a_word_the_title_left_and_the_card_changed_is_wrong() {
        // Words: unchanged everywhere; changed by the title; same value
        // rewritten while the card holds a shader's; the card already has
        // the title's new value.
        let (card, was, new) = (bytes(&[1, 2, 9, 4]), bytes(&[1, 2, 3, 3]), bytes(&[1, 5, 3, 4]));
        let mut c = Counts::default();
        let mut at = Vec::new();
        count(&card, &was, &new, &mut c, |a| at.push(a));
        assert_eq!(c, Counts { words: 4, changed: 2, same: 2, wrong: 1 });
        assert_eq!(at, [8]);
    }

    #[test]
    fn runs_are_counted_where_words_go() {
        // Words 0, 1 and 3 go; word 2 stays and differs on the card.
        let mut t = [0; 4];
        tally(16, |i| i != 8, |i| i == 8, &mut t);
        assert_eq!(t, [3, 2, 2, 1]);
    }
}
