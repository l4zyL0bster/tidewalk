//! `--send-words <names>`: the frame's sends up as a send of only the words
//! the card does not hold would make them, to time on the card.
//!
//! Each send of a submission's bytes to a card side (`bytes a submission
//! sends up`) is cut, at the frame's state when it runs, to the runs of
//! words where what it brings differs from what the card holds: runs of more
//! than `TIDEWALK_SEND_SHORT` bytes (256) stay copies, shorter ones become
//! offset and value pairs stored by the host layer's own scatter pass, one
//! dispatch per card side and list, as `crate::host::send` records them.
//! Sends to card sides whose name has none of `<names>` in it (`all`: every
//! one) stay whole. What the card ends with is what the whole sends leave;
//! the run before the timing checks that after each list that sends.
//!
//! This is the least a changed-only send can bring (it knows the card's own
//! bytes); the host layer's knows the CPU side's, which the capture does not
//! hold.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::*;

const SENDS: &str = "bytes a submission sends up";
const SCATTER: &str = "tidewalk: changed words sent to the card";
/// The pairs' buffer among the frame's objects (no capture has this many).
const PAIRS: u32 = u32::MAX - 1;
const DEST_STATE: i32 = 0x400;
const UAV_STATE: i32 = 0x8;

/// A send of the frame: where its list is and what it copies.
struct Send {
    submit: usize,
    /// The list's place in the frame and in its submission.
    place: usize,
    nth: usize,
    cmd: usize,
    dst: u32,
    dst_at: u64,
    src: u32,
    src_at: u64,
    len: u64,
}

pub(super) struct SendPlan {
    /// By list place and command: what goes in place of a send.
    instead: HashMap<(usize, usize), Vec<Cmd>>,
    /// By list place: the scatter passes, after which command.
    after: HashMap<usize, (usize, Vec<Cmd>)>,
    _pairs: ID3D12Resource,
    pub(super) notes: Vec<String>,
}

impl SendPlan {
    /// A list's commands with its sends as planned.
    pub(super) fn apply(&self, place: usize, cmds: Vec<Cmd>) -> Vec<Cmd> {
        let after = self.after.get(&place);
        if after.is_none() && !self.instead.keys().any(|k| k.0 == place) {
            return cmds;
        }
        let mut out = Vec::with_capacity(cmds.len());
        for (i, c) in cmds.into_iter().enumerate() {
            match self.instead.get(&(place, i)) {
                Some(new) => out.extend(new.iter().cloned()),
                None => out.push(c),
            }
            if let Some((last, block)) = after
                && *last == i
            {
                out.extend(block.iter().cloned());
            }
        }
        out
    }
}

/// The runs of words where `card` and `new` differ, as (offset, bytes).
pub(super) fn differing_runs(card: &[u8], new: &[u8]) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for at in (0..new.len().min(card.len()) / 4 * 4).step_by(4) {
        if card[at..at + 4] != new[at..at + 4] {
            match runs.last_mut() {
                Some((a, n)) if *a + *n == at => *n += 4,
                _ => runs.push((at, 4)),
            }
        }
    }
    runs
}

impl Player {
    /// The frame's sends of a submission's bytes, in the order they run.
    fn send_list(&self) -> Vec<Send> {
        let name = |id: u32| self.objects.get(&id).map_or("", |o| self.frame.resources[o.index].name.as_str());
        let mut out = Vec::new();
        let mut place = 0;
        for (submit, s) in self.frame.submits.iter().enumerate() {
            for (nth, &l) in s.lists.iter().filter(|&&l| l != MISSING).enumerate() {
                for (cmd, c) in self.commands[l as usize].iter().enumerate() {
                    if let Cmd::CopyBuffer { dst, dst_at, src, src_at, len } = c
                        && name(*src) == SENDS
                    {
                        out.push(Send { submit, place, nth, cmd, dst: *dst, dst_at: *dst_at, src: *src, src_at: *src_at, len: *len });
                    }
                }
                place += 1;
            }
        }
        out
    }

    /// The buffers the sends name, by id.
    fn send_resources(&self, sends: &[Send]) -> HashMap<u32, ID3D12Resource> {
        sends.iter().flat_map(|s| [s.dst, s.src]).map(|id| (id, self.objects[&id].res.clone())).collect()
    }

    /// Runs the frame as `o` says without the plan, cutting each send to what
    /// the card does not hold; then runs it with the plan and checks it.
    pub(super) fn plan_sends(&mut self, o: &Options, names: &str) -> Result<SendPlan> {
        let short: u64 = std::env::var("TIDEWALK_SEND_SHORT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(256u64).min(64 << 10);
        let base = Options { send_words: None, ..o.clone() };
        let mut report = Report::default();
        let submits = self.edited(&base, &mut report, &[]);
        let built = self.build(&submits, &base)?;
        let sends = self.send_list();
        let Some(&pso) = self.pipelines_named(SCATTER).iter().next() else {
            bail!("the frame has no scatter pass to take the pairs");
        };
        let root = self
            .commands
            .iter()
            .flat_map(|c| c.windows(2))
            .find_map(|w| match w {
                [Cmd::RootSignature { graphics: false, root }, Cmd::Pipeline { pso: p }] if *p == pso => Some(*root),
                _ => None,
            })
            .context("no root signature for the scatter pass")?;
        let ress = self.send_resources(&sends);
        let res = |id: u32| ress[&id].clone();
        let whole: std::collections::HashSet<u32> = sends
            .iter()
            .map(|s| s.dst)
            .filter(|&id| names != "all" && !names.split(',').any(|n| self.frame.resources[self.objects[&id].index].name.contains(n)))
            .collect();
        let whole = |id: u32| whole.contains(&id);
        self.restore(true)?;
        self.fresh = false;
        let mut instead = HashMap::new();
        // By list place and card side: the pairs; by list place: its last send.
        let mut pairs: BTreeMap<(usize, u32), Vec<[u32; 2]>> = BTreeMap::new();
        let mut last: HashMap<usize, usize> = HashMap::new();
        let (mut copies, mut copied, mut kept_whole) = (0u64, 0u64, 0u64);
        for (i, (delta, lists)) in built.steps.iter().enumerate() {
            if let Some(d) = delta {
                self.run_lists(std::slice::from_ref(d))?;
            }
            let here: Vec<&Send> = sends.iter().filter(|s| s.submit == i).collect();
            let asked: Vec<_> = here.iter().flat_map(|s| [(res(s.dst), s.dst_at, s.len), (res(s.src), s.src_at, s.len)]).collect();
            let bytes = self.slices(&asked)?;
            for (k, s) in here.iter().enumerate() {
                let (card, new) = (&bytes[2 * k], &bytes[2 * k + 1]);
                let e = last.entry(s.place).or_default();
                *e = (*e).max(s.cmd);
                let copy = |at: u64, len: u64| Cmd::CopyBuffer { dst: s.dst, dst_at: s.dst_at + at, src: s.src, src_at: s.src_at + at, len };
                if whole(s.dst) || s.len % 4 != 0 || s.dst_at % 4 != 0 {
                    instead.insert((s.place, s.cmd), vec![copy(0, s.len)]);
                    copies += 1;
                    copied += s.len;
                    kept_whole += s.len;
                    continue;
                }
                let mut cmds = Vec::new();
                for (a, n) in differing_runs(card, new) {
                    if n as u64 > short {
                        cmds.push(copy(a as u64, n as u64));
                        copies += 1;
                        copied += n as u64;
                    } else {
                        let p = pairs.entry((s.place, s.dst)).or_default();
                        for w in (a..a + n).step_by(4) {
                            p.push([(s.dst_at + w as u64) as u32, u32::from_le_bytes([new[w], new[w + 1], new[w + 2], new[w + 3]])]);
                        }
                    }
                }
                instead.insert((s.place, s.cmd), cmds);
            }
            self.run_lists(lists)?;
        }
        let count: u64 = pairs.values().map(|p| p.len() as u64).sum();
        let (buffer, data) = gpu::buffer(&self.device, D3D12_HEAP_TYPE_UPLOAD, (count * 8).max(256), D3D12_RESOURCE_FLAG_NONE)?;
        let index = self.objects[&sends.first().context("no sends")?.src].index;
        // SAFETY: a live buffer of ours.
        let va = unsafe { buffer.GetGPUVirtualAddress() };
        self.objects.insert(PAIRS, Object { res: buffer.clone(), va, index, subs: 1 });
        let mut after: HashMap<usize, (usize, Vec<Cmd>)> = HashMap::new();
        let (mut at, mut dispatches) = (0u64, 0u64);
        const MOST: u64 = 64 * 65535;
        for ((place, dst), p) in &pairs {
            // SAFETY: inside the mapping (`count` pairs).
            unsafe { std::ptr::copy_nonoverlapping(p.as_ptr().cast::<u8>(), data.add(at as usize), p.len() * 8) };
            let move_to = |before, after| Cmd::Barriers { all: vec![Barrier::Transition { flags: 0, res: *dst, sub: ALL, before, after }] };
            let block = &mut after.entry(*place).or_insert((last[place], Vec::new())).1;
            block.extend([
                move_to(DEST_STATE, UAV_STATE),
                Cmd::RootSignature { graphics: false, root },
                Cmd::Pipeline { pso },
                Cmd::RootView { graphics: false, kind: 2, param: 1, va: Va::At { res: PAIRS, offset: 0 } },
                Cmd::RootView { graphics: false, kind: 3, param: 2, va: Va::At { res: *dst, offset: 0 } },
            ]);
            let mut done = 0;
            while done < p.len() as u64 {
                let n = (p.len() as u64 - done).min(MOST);
                block.push(Cmd::Constants { graphics: false, param: 0, offset: 0, values: vec![(at + done * 8) as u32, n as u32] });
                block.push(Cmd::Dispatch { groups: [n.div_ceil(64) as u32, 1, 1] });
                dispatches += 1;
                done += n;
            }
            block.push(move_to(UAV_STATE, DEST_STATE));
            at += p.len() as u64 * 8;
        }
        let recorded: u64 = sends.iter().map(|s| s.len).sum();
        let mut notes = vec![format!(
            "--send-words {names}: {} sends of {:.2} MB became {copies} copies of {:.2} MB ({:.2} MB of them sends kept whole) and {count} \
             pairs ({:.2} MB) in {dispatches} dispatches",
            sends.len(),
            recorded as f64 / 1e6,
            copied as f64 / 1e6,
            kept_whole as f64 / 1e6,
            (count * 8) as f64 / 1e6
        )];
        let plan = SendPlan { instead, after, _pairs: buffer, notes: Vec::new() };
        let (words, whole) = self.check_sends(o, None, &sends)?;
        let (_, cut) = self.check_sends(o, Some(&plan), &sends)?;
        let only: Vec<&(u32, u64)> = cut.difference(&whole).collect();
        notes.push(format!(
            "--send-words check, after each list that sends: of {words} words sent, {} differ from what is sent with the sends whole \
             (the title's words under flights' writes, put in after the sends), {} with the sends cut; {} of those where the whole \
             sends leave none{}",
            whole.len(),
            cut.len(),
            only.len(),
            only.first().map_or(String::new(), |(dst, at)| format!(", the first {} +{at:#x}", self.called(*dst)))
        ));
        Ok(SendPlan { notes, ..plan })
    }

    /// Runs the frame with the plan (or as recorded), list by list, and
    /// after each list that sends compares every range sent with what the
    /// whole send brings: the words sent, and the words that differ.
    fn check_sends(&mut self, o: &Options, plan: Option<&SendPlan>, sends: &[Send]) -> Result<(u64, BTreeSet<(u32, u64)>)> {
        let base = Options { send_words: None, ..o.clone() };
        let mut report = Report::default();
        let submits: Vec<Vec<Vec<Cmd>>> = {
            let edited = self.edited(&base, &mut report, &[]);
            let mut place = 0;
            edited
                .into_iter()
                .map(|lists| {
                    lists
                        .into_iter()
                        .map(|cmds| {
                            place += 1;
                            match plan {
                                Some(plan) => plan.apply(place - 1, cmds),
                                None => cmds,
                            }
                        })
                        .collect()
                })
                .collect()
        };
        let built = self.build(&submits, &base)?;
        let ress = self.send_resources(sends);
        let res = |id: u32| ress[&id].clone();
        self.restore(true)?;
        self.fresh = false;
        let (mut words, mut wrong) = (0u64, BTreeSet::new());
        for (i, (delta, lists)) in built.steps.iter().enumerate() {
            if let Some(d) = delta {
                self.run_lists(std::slice::from_ref(d))?;
            }
            for (nth, list) in lists.iter().enumerate() {
                self.run_lists(std::slice::from_ref(list))?;
                let here: Vec<&Send> = sends.iter().filter(|s| s.submit == i && s.nth == nth).collect();
                let asked: Vec<_> = here.iter().flat_map(|s| [(res(s.dst), s.dst_at, s.len), (res(s.src), s.src_at, s.len)]).collect();
                let bytes = self.slices(&asked)?;
                for (k, s) in here.iter().enumerate() {
                    let (card, new) = (&bytes[2 * k], &bytes[2 * k + 1]);
                    words += s.len / 4;
                    for (a, n) in differing_runs(card, new) {
                        wrong.extend((a..a + n).step_by(4).map(|w| (s.dst, s.dst_at + w as u64)));
                    }
                }
            }
        }
        Ok((words, wrong))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_are_the_words_that_differ() {
        let card: Vec<u8> = [1u32, 2, 3, 4, 5].iter().flat_map(|w| w.to_le_bytes()).collect();
        let new: Vec<u8> = [1u32, 9, 9, 4, 0x105].iter().flat_map(|w| w.to_le_bytes()).collect();
        assert_eq!(differing_runs(&card, &new), [(4, 8), (16, 4)]);
        assert_eq!(differing_runs(&card, &card), []);
    }
}
