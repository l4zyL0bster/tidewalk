//! One dispatch of a captured frame timed alone: `tidewalk replay --bench`.
//!
//! The frame's statements of a dispatch's cost (`--timing detailed`) are
//! shares of a list, as work overlaps. Here each dispatch named is run on
//! its own: for every sample the frame's memory is put back and the frame
//! runs up to the dispatch, then the card waits for everything, and the
//! dispatch runs between two timestamps with a full wait after it. So every
//! sample starts from the very memory the title's dispatch saw.
//!
//! After that one, in the same list (on memory the first run already
//! changed, so only as exact as the program is free of read-modify-write):
//! `copies` copies back to back with no barrier between them (cost per
//! dispatch against cost per work), and for a dispatch of one record the
//! groups cut to one and to 1/8, 1/4, 1/2 of the largest dimension (the
//! fixed cost of a dispatch against its cost per group).
//!
//! Variants are other translations of the same program (`<hash>.dxil` in a
//! folder, as `--shaders` takes them): each sample sets the variant's
//! pipeline just before the timed dispatch, on the same root arguments.
//! Samples go round the variants, so what else the card does falls on all.

use super::*;

/// What `--bench` measures.
pub struct Bench {
    /// Pipelines whose name (the title's shader hash) or DXIL hash has one
    /// of these in it.
    pub programs: Vec<String>,
    /// Other translations: a name and a folder of `<hash>.dxil`.
    pub variants: Vec<(String, PathBuf)>,
    /// Dispatches of each pipeline, from the frame's first on.
    pub dispatches: usize,
    /// Samples per variant (one more first, left out).
    pub runs: u32,
    /// Copies run back to back.
    pub copies: u32,
}

/// A dispatch of the frame.
struct Target {
    pso: u32,
    /// Which of its pipeline's dispatches in the frame.
    nth: usize,
    /// List by its place in the frame, its submission, its place in that.
    place: u32,
    submit: usize,
    list: usize,
    command: usize,
    cmd: Cmd,
}

/// The parts of a timed list, in timestamp order: an empty wait, the
/// dispatch, the copies, the cut dispatches.
const EMPTY: usize = 0;
const ONE: usize = 1;
const COPIES: usize = 2;

impl Player {
    /// Times the dispatches `b` names; writes a line of tab-separated values
    /// per dispatch and variant (the first line names them).
    pub fn bench(&mut self, o: &Options, b: &Bench, say: &mut dyn FnMut(String)) -> Result<()> {
        let o = Options {
            detailed: false,
            one_submit: false,
            wait_lists: false,
            only: None,
            until: None,
            ..o.plain()
        };
        for n in &self.notes {
            say(format!("# {n}"));
        }
        if !o.restore {
            say("# --no-restore: samples after the first run on memory the ones before changed".into());
        }
        let targets = self.targets(b);
        if targets.is_empty() {
            bail!("no dispatch of a pipeline named {:?}", b.programs);
        }
        say("program\tdispatch\tat\tgroups\tvariant\tsamples\tempty_ms\tone_ms\tone_min_ms\tper_copy_ms\tcut (groups:ms)".into());
        for t in &targets {
            let name = self.pipeline_name(t.pso);
            let mut variants: Vec<(String, Option<ID3D12PipelineState>)> = vec![("recorded".into(), None)];
            for (v, dir) in &b.variants {
                match self.variant(t.pso, dir) {
                    Ok(p) => variants.push((v.clone(), Some(p))),
                    Err(e) => say(format!("# {name}: variant {v} not made: {e:#}")),
                }
            }
            let (prefix, head) = self.prefix(t, &o)?;
            // The groups, an indirect dispatch's as the frame left them.
            let (groups, text) = self.groups(t, &prefix, &head, &o)?;
            let cut: Vec<(u64, Cmd)> = match groups {
                Some(g) => cuts(g),
                None => Vec::new(),
            };
            let mut lists = Vec::new();
            for (_, pso) in &variants {
                lists.push(self.timed(t, &head, pso.as_ref(), b.copies, &cut)?);
            }
            let mut times: Vec<Vec<Vec<f64>>> = vec![Vec::new(); variants.len()];
            for round in 0..=b.runs {
                for (v, timed) in lists.iter().enumerate() {
                    let stamps = self.sample(&prefix, timed, &o)?;
                    if round > 0 {
                        let ms: Vec<f64> = stamps
                            .windows(2)
                            .map(|w| w[1].saturating_sub(w[0]) as f64 * 1e3 / self.frequency)
                            .collect();
                        times[v].push(ms);
                    }
                }
            }
            let short = name.split(" (DXIL").next().unwrap_or(&name).to_owned();
            for (v, (variant, _)) in variants.iter().enumerate() {
                let part = |i: usize| -> Vec<f64> { times[v].iter().map(|s| s[i]).collect() };
                let one = part(ONE);
                let least = one.iter().copied().fold(f64::INFINITY, f64::min);
                let cuts: Vec<String> = cut
                    .iter()
                    .enumerate()
                    .map(|(i, (g, _))| format!("{g}:{:.4}", median(&part(COPIES + 1 + i))))
                    .collect();
                say(format!(
                    "{short}\t{}\t{}:{}\t{text}\t{variant}\t{}\t{:.4}\t{:.4}\t{least:.4}\t{:.4}\t{}",
                    t.nth,
                    t.place,
                    t.command,
                    one.len(),
                    median(&part(EMPTY)),
                    median(&one),
                    median(&part(COPIES)) / f64::from(b.copies.max(1)),
                    cuts.join(" ")
                ));
            }
        }
        Ok(())
    }

    /// The dispatches named, in the frame's order: the first `dispatches`
    /// of each pipeline.
    fn targets(&self, b: &Bench) -> Vec<Target> {
        let wanted: HashSet<u32> = self
            .frame
            .pipelines
            .iter()
            .filter(|p| p.parts.iter().any(|part| matches!(part, wire::Part::Code { kind, .. } if *kind == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS.0)))
            .filter(|p| {
                let hashes = self.hashes(p);
                b.programs.iter().any(|s| {
                    !s.is_empty() && (p.name.contains(s.as_str()) || hashes.iter().any(|h| h.contains(s.as_str())))
                })
            })
            .map(|p| p.id)
            .collect();
        let dispatch: HashSet<u32> = self
            .frame
            .signatures
            .iter()
            .filter(|s| s.args.iter().any(|a| a[0] == D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32))
            .map(|s| s.id)
            .collect();
        let mut seen: HashMap<u32, usize> = HashMap::new();
        let mut out = Vec::new();
        let mut place = 0;
        for (submit, s) in self.frame.submits.iter().enumerate() {
            for (list, &l) in s.lists.iter().filter(|&&l| l != MISSING).enumerate() {
                let mut bound = NONE;
                for (command, c) in self.commands[l as usize].iter().enumerate() {
                    match c {
                        Cmd::Pipeline { pso } => bound = *pso,
                        Cmd::Dispatch { .. } | Cmd::Indirect { .. } if wanted.contains(&bound) => {
                            if let Cmd::Indirect { signature, .. } = c
                                && !dispatch.contains(signature)
                            {
                                continue;
                            }
                            let nth = seen.entry(bound).or_default();
                            if *nth < b.dispatches {
                                out.push(Target {
                                    pso: bound,
                                    nth: *nth,
                                    place,
                                    submit,
                                    list,
                                    command,
                                    cmd: c.clone(),
                                });
                            }
                            *nth += 1;
                        }
                        _ => {}
                    }
                }
                place += 1;
            }
        }
        out
    }

    /// The pipeline `pso` with its compute shader from `dir`.
    fn variant(&self, pso: u32, dir: &Path) -> Result<ID3D12PipelineState> {
        let p = self
            .frame
            .pipelines
            .iter()
            .find(|p| p.id == pso)
            .context("no such pipeline")?;
        let device: ID3D12Device2 = self.device.cast()?;
        let missing = std::cell::RefCell::new(None);
        let made = super::super::pso::make(
            &device,
            &p.parts,
            |id| self.roots.get(&id).cloned(),
            |i| {
                let own = || self.frame.codes.get(i as usize).map(|c| c.hash[..8].iter().map(|b| format!("{b:02x}")).collect());
                let hash: String = title_hash(p, i).map(str::to_owned).or_else(own)?;
                let path = dir.join(format!("{hash}.dxil"));
                let bytes = std::fs::read(&path).ok();
                if bytes.is_none() {
                    *missing.borrow_mut() = Some(path);
                }
                bytes
            },
        );
        if let Some(path) = missing.into_inner() {
            bail!("{} is not there", path.display());
        }
        made.map_err(|e| anyhow!("{e}"))
    }

    /// The frame up to the target's list, and that list's commands before
    /// the dispatch.
    fn prefix(&mut self, t: &Target, o: &Options) -> Result<(Sends, Vec<Cmd>)> {
        let mut report = Report::default();
        self.set_merging(o.merge)?;
        let mut submits = self.edited(o, &mut report, &[]);
        submits.truncate(t.submit + 1);
        let lists = &mut submits[t.submit];
        let mut head = lists[t.list].clone();
        lists.truncate(t.list);
        head.truncate(t.command);
        Ok((self.build(&submits, o)?, head))
    }

    /// The groups of the dispatch, and how they are reported. An indirect
    /// dispatch's are read after the frame ran up to it; only one of a
    /// signature of nothing but a dispatch can be cut.
    fn groups(&mut self, t: &Target, prefix: &Sends, head: &[Cmd], o: &Options) -> Result<(Option<[u32; 3]>, String)> {
        let (signature, most, args, at, count, count_at) = match t.cmd {
            Cmd::Dispatch { groups } => {
                return Ok((Some(groups), format!("{},{},{}", groups[0], groups[1], groups[2])));
            }
            Cmd::Indirect { signature, most, args, at, count, count_at } => (signature, most, args, at, count, count_at),
            _ => return Ok((None, "?".into())),
        };
        let probe = self.timed(t, head, None, 0, &[])?;
        self.sample(prefix, &probe, o)?;
        let word = |bytes: &[u8], at: u64| -> Option<u32> {
            let at = usize::try_from(at).ok()?;
            Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
        };
        let records = if count == NONE {
            most
        } else {
            let bytes = self.contents(count)?.unwrap_or_default();
            word(&bytes, count_at).map_or(most, |n| n.min(most))
        };
        let Some(s) = self.frame.signatures.iter().find(|s| s.id == signature).cloned() else {
            return Ok((None, "indirect, signature not there".into()));
        };
        let bytes = self.contents(args)?.unwrap_or_default();
        let only = s.args.len() == 1 && s.args[0][0] == D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32;
        // Where in a record the dispatch's arguments lie: the sizes of the
        // arguments before (it is the last).
        let before: u64 = s
            .args
            .iter()
            .take_while(|a| a[0] != D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32)
            .map(|a| match a[0] {
                0 | 3 | 4 => 16,
                1 => 20,
                5 => 4 * u64::from(a[3]),
                _ => 8,
            })
            .sum();
        let mut all = Vec::new();
        for r in 0..records.min(16) {
            let from = at + u64::from(r) * u64::from(s.stride) + before;
            let g = [word(&bytes, from), word(&bytes, from + 4), word(&bytes, from + 8)];
            all.push(g.map(|w| w.unwrap_or(0)));
        }
        let mut text = format!("indirect {records} of {most}:");
        for g in &all {
            let _ = write!(text, " {},{},{}", g[0], g[1], g[2]);
        }
        Ok(((only && records == 1).then(|| all[0]), text))
    }

    /// The target's list: what comes before the dispatch in it, then (with a
    /// pipeline or `copies` > 0, or always but for a probe) the timed parts.
    fn timed(
        &self,
        t: &Target,
        head: &[Cmd],
        pso: Option<&ID3D12PipelineState>,
        copies: u32,
        cut: &[(u64, Cmd)],
    ) -> Result<Timed> {
        let stamps = 3 + cut.len() as u32 + 1;
        let mut heap: Option<ID3D12QueryHeap> = None;
        let desc = D3D12_QUERY_HEAP_DESC {
            Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
            Count: stamps,
            NodeMask: 0,
        };
        // SAFETY: plain creation.
        unsafe { self.device.CreateQueryHeap(&desc, &mut heap)? };
        let heap = heap.context("no timestamps")?;
        let (back, data) = gpu::buffer(&self.device, D3D12_HEAP_TYPE_READBACK, u64::from(stamps) * 8, D3D12_RESOURCE_FLAG_NONE)?;
        let (allocator, list) = self.plain_list()?;
        let version = self.version_of.get(t.submit).copied().unwrap_or(0);
        self.translate(&list, head, t.submit, None, false);
        let probe = pso.is_none() && copies == 0 && cut.is_empty();
        let mut next = 0;
        // SAFETY: an open list; the objects are the frame's, alive with the
        // player; the pipeline is of the bound root signature.
        unsafe {
            let mut stamp = |list: &ID3D12GraphicsCommandList| {
                self.wait_for_all(list);
                list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, next);
                next += 1;
            };
            if !probe {
                if let Some(p) = pso {
                    list.SetPipelineState(p);
                }
                stamp(&list);
                stamp(&list);
                self.command(&list, &t.cmd, version);
                stamp(&list);
                for _ in 0..copies {
                    self.command(&list, &t.cmd, version);
                }
                stamp(&list);
                for (_, c) in cut {
                    self.command(&list, c, version);
                    stamp(&list);
                }
                list.ResolveQueryData(&heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, next, &back, 0);
            }
            list.Close().context("the timed list could not be recorded")?;
        }
        Ok(Timed {
            _allocator: allocator,
            list,
            _heap: heap,
            _back: back,
            data: data as usize,
            count: next,
        })
    }

    /// One sample: the frame put back, run up to the target, then its list;
    /// the timestamps.
    fn sample(&mut self, prefix: &Sends, timed: &Timed, o: &Options) -> Result<Vec<u64>> {
        self.restore(o.restore).context("restoring the recorded frame")?;
        self.fresh = false;
        self.send(prefix, o).context("running the frame up to the dispatch")?;
        // SAFETY: a closed list whose last run has finished.
        unsafe {
            self.worker
                .queue
                .ExecuteCommandLists(&[Some(timed.list.cast::<ID3D12CommandList>()?)]);
        }
        self.worker.idle().context("the card was lost running the dispatch")?;
        // SAFETY: the mapping of `count` resolved timestamps.
        Ok(unsafe { std::slice::from_raw_parts(timed.data as *const u64, timed.count as usize) }.to_vec())
    }
}

/// The target's list with its timestamps.
struct Timed {
    _allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    _heap: ID3D12QueryHeap,
    _back: ID3D12Resource,
    data: usize,
    count: u32,
}

/// The dispatch with one group, and with 1/8, 1/4 and 1/2 of its largest
/// dimension; with the number of groups each has.
fn cuts(g: [u32; 3]) -> Vec<(u64, Cmd)> {
    let total = |g: [u32; 3]| g.iter().map(|&n| u64::from(n)).product::<u64>();
    let big = (0..3).max_by_key(|&i| g[i]).unwrap_or(0);
    let mut out = vec![(1, Cmd::Dispatch { groups: [1, 1, 1] })];
    for part in [8, 4, 2] {
        let mut c = g;
        c[big] = (g[big] / part).max(1);
        if total(c) > out.last().map_or(0, |l| l.0) && c != g {
            out.push((total(c), Cmd::Dispatch { groups: c }));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn cuts_grow_and_stop_before_the_whole() {
        let c: Vec<u64> = super::cuts([297, 1, 1]).iter().map(|c| c.0).collect();
        assert_eq!(c, [1, 37, 74, 148]);
        let c: Vec<u64> = super::cuts([2, 2, 1]).iter().map(|c| c.0).collect();
        assert_eq!(c, [1, 2]);
    }
}
