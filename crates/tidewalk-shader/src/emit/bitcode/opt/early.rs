//! Reads started early (`TIDEWALK_READS_EARLY`, off unless set): the console
//! code has no branches, an EXEC mask only hides results, so every read of a
//! console program starts as soon as its address is known. The translation
//! recovers branches from the masks, and a read behind a branch cannot start
//! before the branch's condition is known (NVIDIA, "Advanced API Performance:
//! Shaders", 2023: "conditional branches can stop the compiler from hoisting
//! long-latency instructions such as texture fetches"). In a dispatch of few
//! warps a thread's time is its chain of dependent reads. Two rules, each
//! on its own:
//!
//! - [`Module::hoist`]: a read whose address is the same on every pass of a
//!   loop moves, with the arithmetic its address needs, to the block before
//!   the loop, from wherever it is in the loop (the clean-up's `LICM` takes
//!   only reads every pass runs, and no buffer read where the program
//!   stores). Buffer and image reads only from loops that store to no
//!   resource; constant-buffer reads from any. Reads outside loops stay in
//!   their branches: the card bench of 2026-12-01 measured reads out of
//!   branches (`TIDEWALK_ABLATE=skips`) 3-131% slower in 12 of 13 programs.
//! - [`Module::unroll`]: a loop whose trip count the program fixes (found
//!   by running its counters, as LLVM's `computeExitCountExhaustively`) and
//!   whose body reads is unrolled into a chain of copies.
//!
//! Exact: a read that runs where it did not is one of a view no thread can
//! write (an SRV that is not a UAV, a constant buffer); its descriptor is
//! one the program reads on every path through the block it moves to (or
//! a root constant buffer at a constant row: root views have no bounds
//! check); constant-buffer rows must be constants. A hoisted buffer or
//! image read leaves a loop with no resource store, atomic, barrier or
//! unknown call. Group-shared and volatile loads never move.

use super::*;
use crate::emit::ReadsEarly;
use std::cell::Cell;

thread_local! {
    /// What the last run on this thread did: reads hoisted, loops unrolled
    /// (for `census`; taken with [`take_done`]).
    static DONE: Cell<[u32; 2]> = const { Cell::new([0; 2]) };
}

/// [`DONE`], reset.
pub(crate) fn take_done() -> [u32; 2] {
    DONE.with(|d| d.replace([0; 2]))
}

/// The reads the rules move: none takes a derivative.
const READS: [&str; 10] = [
    "rawBufferLoad",
    "bufferLoad",
    "textureLoad",
    "sampleLevel",
    "sampleGrad",
    "sampleCmpLevelZero",
    "sampleCmpLevel",
    "textureGather",
    "textureGatherCmp",
    "cbufferLoadLegacy",
];

/// Calls without an effect that never fault: math, handles, thread ids.
const FREE: [&str; 6] = [
    "createHandleFromHeap",
    "createHandleFromBinding",
    "annotateHandle",
    "threadId",
    "groupId",
    "threadIdInGroup",
];

/// What moving an instruction to where it may run on more paths takes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Spec {
    No,
    /// Computes only.
    Free,
    /// A read: its descriptor must be valid there ([`Module::descriptor_ok`]).
    Read,
}

/// Where a read's descriptor comes from.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Desc {
    /// The heap: the index and whether it is the sampler heap.
    Heap(V, V),
    /// A root binding of this resource class (0 SRV, 1 UAV, 2 CBV, 3 sampler).
    Binding(i64),
}

/// The analyses the rules share.
struct Cfg {
    tree: Tree,
    /// Immediate post-dominator per block (`n` the virtual exit,
    /// `usize::MAX` none).
    pidom: Vec<usize>,
    /// Defining block per instruction (`usize::MAX` none).
    def_block: Vec<usize>,
    /// The blocks of reads through each descriptor.
    uses: HashMap<Desc, Vec<usize>>,
}

fn base(name: &str) -> &str {
    let n = name.strip_prefix("dx.op.").unwrap_or(name);
    n.split('.').next().unwrap_or(n)
}

/// Immediate dominators by Cooper, Harvey and Kennedy over `order` (reverse
/// postorder, root first) and `preds`.
fn idoms(order: &[usize], preds: &[Vec<usize>], n: usize) -> Vec<usize> {
    let mut number = vec![usize::MAX; n];
    for (k, &b) in order.iter().enumerate() {
        number[b] = k;
    }
    let mut idom = vec![usize::MAX; n];
    let Some(&root) = order.first() else { return idom };
    idom[root] = root;
    let mut changed = true;
    while changed {
        changed = false;
        for &b in &order[1..] {
            let mut new = usize::MAX;
            for &p in &preds[b] {
                if idom[p] == usize::MAX {
                    continue;
                }
                if new == usize::MAX {
                    new = p;
                    continue;
                }
                let (mut x, mut y) = (p, new);
                while x != y {
                    while number[x] > number[y] {
                        x = idom[x];
                    }
                    while number[y] > number[x] {
                        y = idom[y];
                    }
                }
                new = x;
            }
            if new != usize::MAX && idom[b] != new {
                idom[b] = new;
                changed = true;
            }
        }
    }
    idom
}

impl Module {
    /// Runs the rules `rules` names; returns whether anything changed.
    pub(crate) fn reads_early(&mut self, rules: ReadsEarly) -> bool {
        let mut done = [0u32; 2];
        if rules.unroll > 0 {
            done[1] = self.unroll(rules.unroll);
        }
        if rules.hoist {
            done[0] = self.hoist();
        }
        DONE.with(|d| d.set(done));
        done.iter().any(|&n| n > 0)
    }

    fn cfg(&self) -> Cfg {
        let tree = self.dominator_tree();
        let n = self.blocks.len();
        // Post-dominators: the reversed graph from a virtual exit `n` that
        // every returning block leads to.
        let mut rpreds = vec![Vec::new(); n + 1];
        let mut rsuccs = vec![Vec::new(); n + 1];
        for &b in &tree.order {
            let succ = successors(self.blocks[b].term);
            if succ.is_empty() {
                rpreds[b].push(n);
                rsuccs[n].push(b);
            }
            for &s in succ.iter() {
                rpreds[b].push(s);
                rsuccs[s].push(b);
            }
        }
        let mut seen = vec![false; n + 1];
        let mut post = Vec::new();
        let mut stack = vec![(n, 0usize)];
        seen[n] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match rsuccs[b].get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let pidom = idoms(&post, &rpreds, n + 1);
        let mut def_block = vec![usize::MAX; self.insts.len()];
        let mut uses: HashMap<Desc, Vec<usize>> = HashMap::new();
        for &b in &tree.order {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                def_block[i as usize] = b;
                if let Op::Call(f, args) = &self.insts[i as usize].op
                    && READS.contains(&base(&self.funcs[*f as usize].name))
                {
                    for &h in args.iter().skip(1).take(2) {
                        if let Some(d) = self.desc(h) {
                            uses.entry(d).or_default().push(b);
                        }
                    }
                }
            }
        }
        Cfg {
            tree,
            pidom,
            def_block,
            uses,
        }
    }

    /// Whether `a` post-dominates `b`.
    fn post_dominates(pidom: &[usize], a: usize, b: usize) -> bool {
        let mut cur = b;
        for _ in 0..pidom.len() {
            if cur == a {
                return true;
            }
            match pidom.get(cur) {
                Some(&p) if p != usize::MAX && p != cur => cur = p,
                _ => return false,
            }
        }
        false
    }

    /// The descriptor handle `h` reads through, if it is a heap index or a
    /// root binding.
    fn desc(&self, h: V) -> Option<Desc> {
        let call = |v: V| match v {
            V::Inst(i) => match &self.insts[i as usize].op {
                Op::Call(f, args) => Some((base(&self.funcs[*f as usize].name), args)),
                _ => None,
            },
            _ => None,
        };
        let (mut name, mut args) = call(h)?;
        if name == "annotateHandle" {
            (name, args) = call(*args.get(1)?)?;
        }
        match name {
            "createHandleFromHeap" => Some(Desc::Heap(*args.get(1)?, *args.get(2)?)),
            "createHandleFromBinding" => {
                let V::Const(c) = *args.get(1)? else { return None };
                let Const::Aggregate(fields) = &self.consts[c as usize].1 else { return None };
                let Const::Int(class) = self.consts[*fields.get(3)? as usize].1 else { return None };
                Some(Desc::Binding(class))
            }
            _ => None,
        }
    }

    /// What it takes to run instruction `i` on paths it did not run on.
    fn spec(&self, effects: &[Effect], i: u32) -> Spec {
        match &self.insts[i as usize].op {
            Op::Call(f, _) => {
                let name = self.funcs[*f as usize].name.as_str();
                let b = base(name);
                if READS.contains(&b) {
                    Spec::Read
                } else if effects[*f as usize] == Effect::Pure
                    && (Self::is_speculatable_pure_call(name.strip_prefix("dx.op.").unwrap_or(name))
                        || FREE.contains(&b))
                {
                    Spec::Free
                } else {
                    Spec::No
                }
            }
            Op::Phi(_) => Spec::No,
            // Arithmetic that cannot trap, and constant-table loads in bounds.
            _ if self.can_hoist(effects, i, false, false) => Spec::Free,
            _ => Spec::No,
        }
    }

    /// Whether read `i` may run at the end of block `at` on paths it did
    /// not run on: views no thread writes, descriptors valid there.
    fn descriptor_ok(&self, cfg: &Cfg, i: u32, at: usize) -> bool {
        let Op::Call(f, args) = &self.insts[i as usize].op else { return false };
        let name = base(&self.funcs[*f as usize].name);
        let samples = name.starts_with("sample") || name.starts_with("textureGather");
        let handles = if samples { 2 } else { 1 };
        let rest_const = args
            .iter()
            .skip(1 + handles)
            .all(|v| !matches!(v, V::Inst(_)));
        if name == "cbufferLoadLegacy" && !rest_const {
            return false;
        }
        for (k, &h) in args.iter().enumerate().skip(1).take(handles) {
            let sampler = k == 2;
            if !sampler && !self.is_readonly_srv_handle(h) {
                return false;
            }
            let ok = match self.desc(h) {
                Some(Desc::Binding(3)) => sampler,
                // Root views have no bounds check: constant buffers at constant rows only.
                Some(Desc::Binding(2)) => name == "cbufferLoadLegacy" && rest_const,
                Some(Desc::Binding(_)) | None => false,
                Some(d @ Desc::Heap(..)) => cfg.uses.get(&d).is_some_and(|blocks| {
                    blocks.iter().any(|&a| {
                        dominates(&cfg.tree.idom, a, at) || Self::post_dominates(&cfg.pidom, a, at)
                    })
                }),
            };
            if !ok {
                return false;
            }
        }
        true
    }

    /// Whether instruction `i` may change what a read of a view sees, or
    /// orders it against other threads (stores to resources, atomics,
    /// barriers, unknown calls; not outputs, not group-shared stores).
    fn blocks_reads(&self, effects: &[Effect], i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Call(f, _) => {
                effects[*f as usize] == Effect::Writes
                    && write_kind(&self.funcs[*f as usize]) != WriteKind::OutputOnly
            }
            _ => false,
        }
    }

    /// [`Module`]'s hoist rule: returns how many reads moved.
    pub(crate) fn hoist(&mut self) -> u32 {
        if self.blocks.is_empty() {
            return 0;
        }
        let effects = self.effects();
        let mut count = 0;
        let mut done = std::collections::HashSet::new();
        'again: loop {
            let mut cfg = self.cfg();
            let n = self.blocks.len();
            // Natural loops, innermost first: (blocks, header).
            let mut loops: Vec<(Vec<bool>, usize)> = Vec::new();
            for &b in &cfg.tree.order {
                for &h in successors(self.blocks[b].term).iter() {
                    if h == 0 || !dominates(&cfg.tree.idom, h, b) {
                        continue;
                    }
                    let mut inside = vec![false; n];
                    inside[h] = true;
                    let mut stack = vec![b];
                    while let Some(x) = stack.pop() {
                        if !inside[x] {
                            inside[x] = true;
                            stack.extend(cfg.tree.preds[x].iter().copied());
                        }
                    }
                    match loops.iter_mut().find(|l| l.1 == h) {
                        Some(l) => l.0.iter_mut().zip(&inside).for_each(|(a, b)| *a |= *b),
                        None => loops.push((inside, h)),
                    }
                }
            }
            loops.sort_by_key(|l| (l.0.iter().filter(|&&x| x).count(), l.1));
            for (inside, h) in &loops {
                let h = *h;
                if done.contains(&h) {
                    continue;
                }
                let outside: Vec<usize> = cfg.tree.preds[h].iter().copied().filter(|&p| !inside[p]).collect();
                let [pre] = outside[..] else {
                    done.insert(h);
                    continue;
                };
                if successors(self.blocks[pre].term).len() != 1 {
                    // A block of its own on the way in.
                    let ph = self.new_block();
                    self.blocks[ph].term = Some(Term::Br(h));
                    if let Some(Term::CondBr(c, t, f)) = self.blocks[pre].term {
                        let to = |s: usize| if s == h { ph } else { s };
                        self.blocks[pre].term = Some(Term::CondBr(c, to(t), to(f)));
                    }
                    for &p in &self.blocks[h].phis {
                        if let Op::Phi(inc) = &mut self.insts[p as usize].op {
                            inc.iter_mut().filter(|x| x.1 == pre).for_each(|x| x.1 = ph);
                        }
                    }
                    continue 'again;
                }
                done.insert(h);
                // A view another pass's store may change: constant buffers only.
                let writes = (0..n)
                    .filter(|&b| inside[b])
                    .any(|b| self.blocks[b].body.iter().any(|&i| self.blocks_reads(&effects, i)));
                let blocks: Vec<usize> = cfg.tree.order.iter().copied().filter(|&b| inside[b]).collect();
                for b in blocks {
                    for i in self.blocks[b].body.clone() {
                        if self.spec(&effects, i) != Spec::Read {
                            continue;
                        }
                        let Op::Call(f, _) = self.insts[i as usize].op else { continue };
                        if writes && base(&self.funcs[f as usize].name) != "cbufferLoadLegacy" {
                            continue;
                        }
                        let mut moved = Vec::new();
                        if !self.placeable(&effects, &cfg, V::Inst(i), pre, true, &mut moved)
                            || !self.descriptor_ok(&cfg, i, pre)
                        {
                            continue;
                        }
                        // Out of their blocks, operands first.
                        for &m in &moved {
                            let from = cfg.def_block[m as usize];
                            self.blocks[from].body.retain(|&x| x != m);
                            self.blocks[pre].body.push(m);
                            cfg.def_block[m as usize] = pre;
                        }
                        count += 1;
                    }
                }
            }
            break;
        }
        count
    }

    /// Whether `v` is known at the end of block `at`, moving the computing
    /// instructions it needs there (`moved`, operands first) if they may.
    fn placeable(&self, effects: &[Effect], cfg: &Cfg, v: V, at: usize, top: bool, moved: &mut Vec<u32>) -> bool {
        let V::Inst(o) = v else { return true };
        if moved.contains(&o) {
            return true;
        }
        let def = cfg.def_block[o as usize];
        if def == usize::MAX {
            return false;
        }
        if dominates(&cfg.tree.idom, def, at) {
            return true;
        }
        if !top && self.spec(effects, o) != Spec::Free {
            return false;
        }
        if !dominates(&cfg.tree.idom, at, def) || matches!(self.insts[o as usize].op, Op::Phi(_)) {
            return false;
        }
        let mut ok = true;
        for_each_operand(&self.insts[o as usize].op, |x| {
            ok = ok && self.placeable(effects, cfg, x, at, false, moved);
        });
        if ok {
            moved.push(o);
        }
        ok
    }

    /// [`Module`]'s unroll rule: returns how many loops were unrolled.
    pub(crate) fn unroll(&mut self, limit: u32) -> u32 {
        let mut count = 0;
        'again: loop {
            let cfg = self.cfg();
            let n = self.blocks.len();
            for &h in &cfg.tree.order {
                let latches: Vec<usize> = cfg.tree.preds[h]
                    .iter()
                    .copied()
                    .filter(|&p| dominates(&cfg.tree.idom, h, p))
                    .collect();
                let [latch] = latches[..] else { continue };
                let outside: Vec<usize> = cfg.tree.preds[h].iter().copied().filter(|&p| p != latch).collect();
                let [pre] = outside[..] else { continue };
                if h == 0 || self.blocks[pre].term.map(|t| successors(Some(t)).len()) != Some(1) {
                    continue;
                }
                let mut inside = vec![false; n];
                inside[h] = true;
                let mut stack = vec![latch];
                while let Some(x) = stack.pop() {
                    if !inside[x] {
                        inside[x] = true;
                        stack.extend(cfg.tree.preds[x].iter().copied());
                    }
                }
                let blocks: Vec<usize> = cfg.tree.order.iter().copied().filter(|&b| inside[b]).collect();
                // No inner loop, nothing that must not be copied, and a read.
                let inner = blocks.iter().any(|&b| {
                    b != h && cfg.tree.preds[b].iter().any(|&p| dominates(&cfg.tree.idom, b, p))
                });
                let insts: usize = blocks.iter().map(|&b| self.blocks[b].body.len() + self.blocks[b].phis.len()).sum();
                let mut reads = false;
                let mut copyable = true;
                for &i in blocks.iter().flat_map(|&b| &self.blocks[b].body) {
                    match &self.insts[i as usize].op {
                        Op::VolatileLoad(_) => copyable = false,
                        Op::Call(f, _) => {
                            let func = &self.funcs[*f as usize];
                            copyable &= func.attr != Some(Attr::NoDuplicate) && write_kind(func) != WriteKind::Barrier;
                            reads |= READS.contains(&base(&func.name));
                        }
                        _ => {}
                    }
                }
                if inner || !reads || !copyable {
                    continue;
                }
                // Exits: from blocks on every pass (dominating the latch).
                let mut exiting = Vec::new();
                for &b in &blocks {
                    let out: Vec<usize> = successors(self.blocks[b].term).iter().copied().filter(|&s| !inside[s]).collect();
                    if out.is_empty() {
                        continue;
                    }
                    if !dominates(&cfg.tree.idom, b, latch) || !matches!(self.blocks[b].term, Some(Term::CondBr(..))) {
                        exiting.clear();
                        break;
                    }
                    exiting.push(b);
                }
                if exiting.is_empty() {
                    continue;
                }
                let max_trips = (limit as usize / insts.max(1)).min(64);
                let Some((trips, exit_at, exit_to)) = self.trip_count(h, latch, pre, &blocks, &exiting, max_trips)
                else {
                    continue;
                };
                self.unroll_loop(&cfg, h, latch, pre, &blocks, &exiting, trips, exit_at, exit_to);
                count += 1;
                continue 'again;
            }
            break;
        }
        count
    }

    /// Runs loop `h`'s values that follow from constants alone; the first
    /// exit taken: (passes run, exiting block, exit target), if one is taken
    /// within `max` passes and every exit's condition is known on each.
    fn trip_count(
        &self,
        h: usize,
        latch: usize,
        pre: usize,
        blocks: &[usize],
        exiting: &[usize],
        max: usize,
    ) -> Option<(usize, usize, usize)> {
        let mut known: HashMap<u32, u64> = HashMap::new();
        let value = |known: &HashMap<u32, u64>, v: V| -> Option<u64> {
            match v {
                V::Inst(i) => known.get(&i).copied(),
                V::Const(_) => self.int_k(v).map(|(_, x)| x),
                _ => None,
            }
        };
        let phis = self.blocks[h].phis.clone();
        let entry_of = |p: u32, from: usize| -> Option<V> {
            let Op::Phi(inc) = &self.insts[p as usize].op else { return None };
            inc.iter().find(|x| x.1 == from).map(|x| x.0)
        };
        for &p in &phis {
            if let Some(x) = entry_of(p, pre).and_then(|v| value(&known, v)) {
                known.insert(p, x);
            }
        }
        for pass in 0..max {
            for &b in blocks {
                for &i in &self.blocks[b].body {
                    let inst = &self.insts[i as usize];
                    let Some(bits) = self.int_bits(inst.ty) else {
                        known.remove(&i);
                        continue;
                    };
                    let x = match &inst.op {
                        Op::Bin(op, a, c) => {
                            match (value(&known, *a), value(&known, *c)) {
                                (Some(a), Some(c)) => {
                                    let m = mask(bits);
                                    match op {
                                        Bin::Add => Some(a.wrapping_add(c) & m),
                                        Bin::Sub => Some(a.wrapping_sub(c) & m),
                                        Bin::Mul => Some(a.wrapping_mul(c) & m),
                                        Bin::And => Some(a & c),
                                        Bin::Or => Some(a | c),
                                        Bin::Xor => Some(a ^ c),
                                        Bin::Shl if c < u64::from(bits) => Some((a << c) & m),
                                        Bin::LShr if c < u64::from(bits) => Some(a >> c),
                                        _ => None,
                                    }
                                }
                                _ => None,
                            }
                        }
                        Op::Cmp(p, a, c) if *p >= pred::EQ => {
                            match (value(&known, *a), value(&known, *c), self.int_bits(self.type_of(*a))) {
                                (Some(a), Some(c), Some(w)) => {
                                    let (sa, sc) = (signed(w, a), signed(w, c));
                                    Some(u64::from(match *p {
                                        pred::EQ => a == c,
                                        pred::NE => a != c,
                                        pred::IUGT => a > c,
                                        pred::IUGE => a >= c,
                                        pred::IULT => a < c,
                                        pred::IULE => a <= c,
                                        pred::SGT => sa > sc,
                                        pred::SGE => sa >= sc,
                                        pred::SLT => sa < sc,
                                        pred::SLE => sa <= sc,
                                        _ => return None,
                                    }))
                                }
                                _ => None,
                            }
                        }
                        Op::Select(s, a, c) => match value(&known, *s) {
                            Some(s) => value(&known, if s != 0 { *a } else { *c }),
                            None => None,
                        },
                        Op::Cast(Cast::ZExt, a) => value(&known, *a),
                        Op::Cast(Cast::Trunc, a) => value(&known, *a).map(|x| x & mask(bits)),
                        _ => None,
                    };
                    match x {
                        Some(x) => known.insert(i, x),
                        None => known.remove(&i),
                    };
                }
                if exiting.contains(&b) {
                    let Some(Term::CondBr(c, t, f)) = self.blocks[b].term else { return None };
                    let go = if value(&known, c)? != 0 { t } else { f };
                    if !blocks.contains(&go) {
                        return Some((pass + 1, b, go));
                    }
                }
            }
            // Round the back edge: every join takes its value from the latch together.
            let next: Vec<(u32, Option<u64>)> = phis
                .iter()
                .map(|&p| (p, entry_of(p, latch).and_then(|v| value(&known, v))))
                .collect();
            for (p, x) in next {
                match x {
                    Some(x) => known.insert(p, x),
                    None => known.remove(&p),
                };
            }
        }
        None
    }

    /// Copies loop `h` `trips` times in a chain; the last copy leaves from
    /// `exit_at` to `exit_to`. Every other exit of every copy is dropped:
    /// [`Module::trip_count`] ran them and none is taken before.
    #[allow(clippy::too_many_arguments)]
    fn unroll_loop(
        &mut self,
        cfg: &Cfg,
        h: usize,
        latch: usize,
        pre: usize,
        blocks: &[usize],
        exiting: &[usize],
        trips: usize,
        exit_at: usize,
        exit_to: usize,
    ) {
        let inside = |b: usize| blocks.contains(&b);
        let header_phis = self.blocks[h].phis.clone();
        // Per pass: old instruction to new value, old block to new block.
        let mut prev: HashMap<u32, V> = HashMap::new();
        let mut last_map: HashMap<u32, V> = HashMap::new();
        let mut last_blocks: HashMap<usize, usize> = HashMap::new();
        let mut next_head: Option<usize> = None;
        let mut prev_latch: Option<usize> = None;
        for pass in 0..trips {
            let bmap: HashMap<usize, usize> = blocks.iter().map(|&b| (b, self.new_block())).collect();
            let mut vmap: HashMap<u32, V> = HashMap::new();
            for &p in &header_phis {
                let Op::Phi(inc) = &self.insts[p as usize].op else { continue };
                let v = if pass == 0 {
                    inc.iter().find(|x| x.1 == pre).map(|x| x.0)
                } else {
                    inc.iter().find(|x| x.1 == latch).map(|x| match x.0 {
                        V::Inst(i) => prev.get(&i).copied().unwrap_or(x.0),
                        v => v,
                    })
                };
                vmap.insert(p, v.expect("a join value for each way in"));
            }
            // Make every copy first (blocks in order: operands come first, joins after).
            for &b in blocks {
                let nb = bmap[&b];
                let list: Vec<u32> = if b == h {
                    self.blocks[b].body.clone()
                } else {
                    self.blocks[b].phis.iter().chain(&self.blocks[b].body).copied().collect()
                };
                for i in list {
                    let inst = self.insts[i as usize].clone();
                    let ni = self.insts.len() as u32;
                    self.insts.push(inst);
                    if matches!(self.insts[ni as usize].op, Op::Phi(_)) {
                        self.blocks[nb].phis.push(ni);
                    } else {
                        self.blocks[nb].body.push(ni);
                    }
                    vmap.insert(i, V::Inst(ni));
                }
            }
            let map = |vmap: &HashMap<u32, V>, v: V| match v {
                V::Inst(i) => vmap.get(&i).copied().unwrap_or(v),
                v => v,
            };
            for &b in blocks {
                let nb = bmap[&b];
                for &ni in self.blocks[nb].phis.iter().chain(&self.blocks[nb].body).copied().collect::<Vec<_>>().iter() {
                    let mut op = self.insts[ni as usize].op.clone();
                    map_operands(&mut op, |v| map(&vmap, v));
                    if let Op::Phi(inc) = &mut op {
                        for x in inc.iter_mut() {
                            x.1 = bmap.get(&x.1).copied().unwrap_or(x.1);
                        }
                    }
                    self.insts[ni as usize].op = op;
                }
                let term = self.blocks[b].term.expect("a terminator");
                let stay = |s: usize| if s == h { usize::MAX } else { bmap.get(&s).copied().unwrap_or(s) };
                let new = match term {
                    Term::CondBr(_, t, f) if exiting.contains(&b) => {
                        let (inn, out) = if inside(t) { (t, f) } else { (f, t) };
                        if pass + 1 == trips && b == exit_at {
                            debug_assert_eq!(out, exit_to);
                            Term::Br(out)
                        } else {
                            Term::Br(stay(inn))
                        }
                    }
                    Term::CondBr(c, t, f) => Term::CondBr(map(&vmap, c), stay(t), stay(f)),
                    Term::Br(t) => Term::Br(stay(t)),
                    Term::Ret => Term::Ret,
                };
                self.blocks[nb].term = Some(new);
            }
            // Wire the previous pass's back edge (`usize::MAX`) to this head.
            let head = bmap[&h];
            if let Some(pl) = prev_latch {
                self.patch_back(pl, head);
            } else {
                next_head = Some(head);
            }
            prev_latch = Some(bmap[&latch]);
            prev = vmap.clone();
            last_map = vmap;
            last_blocks = bmap;
        }
        // The last pass's back edge is never taken (the exit dominating it was).
        if let Some(pl) = prev_latch
            && successors(self.blocks[pl].term).contains(&usize::MAX)
        {
            self.blocks[pl].term = Some(Term::Ret);
        }
        // Into the first copy.
        let first = next_head.expect("a pass");
        self.blocks[pre].term = match self.blocks[pre].term {
            Some(Term::Br(_)) => Some(Term::Br(first)),
            t => t,
        };
        // The exit target's joins: one way in, from the last copy of `exit_at`.
        let from = last_blocks[&exit_at];
        for &p in &self.blocks[exit_to].phis.clone() {
            let Op::Phi(inc) = self.insts[p as usize].op.clone() else { continue };
            let v = inc.iter().find(|x| x.1 == exit_at).map(|x| x.0);
            let mut kept: Vec<(V, usize)> = inc.into_iter().filter(|x| !inside(x.1)).collect();
            if let Some(v) = v {
                kept.push((match v {
                    V::Inst(i) => last_map.get(&i).copied().unwrap_or(v),
                    v => v,
                }, from));
            }
            self.insts[p as usize].op = Op::Phi(kept);
        }
        // Other exits' targets: no way in from the loop now.
        for &e in exiting {
            for &s in successors(self.blocks[e].term).iter() {
                if inside(s) || s == exit_to {
                    continue;
                }
                for &p in &self.blocks[s].phis.clone() {
                    if let Op::Phi(inc) = &mut self.insts[p as usize].op {
                        inc.retain(|x| !inside(x.1));
                    }
                }
            }
        }
        // Readers outside the loop read the last copy.
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        for (&old, &new) in &last_map {
            repl[old as usize] = Some(new);
        }
        let outside: Vec<u32> = (0..self.blocks.len())
            .filter(|&b| !inside(b) && cfg.tree.idom.get(b).is_some_and(|&d| d != usize::MAX))
            .flat_map(|b| self.blocks[b].phis.iter().chain(&self.blocks[b].body).copied().collect::<Vec<_>>())
            .collect();
        for i in outside {
            map_operands(&mut self.insts[i as usize].op, |v| resolve(&repl, v));
        }
        for b in 0..cfg.tree.idom.len() {
            if inside(b) || cfg.tree.idom[b] == usize::MAX {
                continue;
            }
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                self.blocks[b].term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        // The old loop: no way in.
        for &b in blocks {
            self.blocks[b].phis.clear();
            self.blocks[b].body.clear();
            self.blocks[b].term = Some(Term::Ret);
        }
    }

    /// The back edge of a copy (`usize::MAX`) now goes to `to`.
    fn patch_back(&mut self, latch: usize, to: usize) {
        let fix = |s: usize| if s == usize::MAX { to } else { s };
        self.blocks[latch].term = match self.blocks[latch].term {
            Some(Term::Br(s)) => Some(Term::Br(fix(s))),
            Some(Term::CondBr(c, t, f)) => Some(Term::CondBr(c, fix(t), fix(f))),
            t => t,
        };
    }

    /// For `census`: reads (of [`READS`]) in blocks that do not run on
    /// every run of the program, and the longest chain of reads each of
    /// which needs the one before (back edges not followed).
    pub(crate) fn read_shape(&self) -> (u32, u32) {
        if self.blocks.is_empty() {
            return (0, 0);
        }
        let cfg = self.cfg();
        let is_read = |i: u32| match &self.insts[i as usize].op {
            Op::Call(f, _) => READS.contains(&base(&self.funcs[*f as usize].name)),
            _ => false,
        };
        let mut rank = vec![usize::MAX; self.blocks.len()];
        for (k, &b) in cfg.tree.order.iter().enumerate() {
            rank[b] = k;
        }
        let mut depth = vec![0u32; self.insts.len()];
        let (mut behind, mut longest) = (0, 0);
        for &b in &cfg.tree.order {
            let always = Self::post_dominates(&cfg.pidom, b, 0);
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                let mut d = 0;
                match &self.insts[i as usize].op {
                    Op::Phi(inc) => {
                        for &(v, from) in inc {
                            if let V::Inst(o) = v
                                && rank[from] < rank[b]
                            {
                                d = d.max(depth[o as usize]);
                            }
                        }
                    }
                    op => for_each_operand(op, |v| {
                        if let V::Inst(o) = v {
                            d = d.max(depth[o as usize]);
                        }
                    }),
                }
                if is_read(i) {
                    d += 1;
                    if !always {
                        behind += 1;
                    }
                }
                depth[i as usize] = d;
                longest = longest.max(d);
            }
        }
        (behind, longest)
    }
}
