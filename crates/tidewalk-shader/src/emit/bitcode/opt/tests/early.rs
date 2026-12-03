//! `early`'s rules against the interpreter of the clean-up's tests.

use super::*;

/// The kit with an input, a heap descriptor and a read through it.
struct Views {
    k: Kit,
    input: V,
    heap: V,
    annotate: V,
    props: V,
    uav: V,
}

fn views() -> Views {
    let mut k = kit();
    let i32t = k.m.int(32);
    let props_ty = k.m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
    let fty = k.m.func_ty(i32t, vec![i32t, i32t]);
    let input = k.m.function("dx.op.loadInput.i32", fty, Some(Attr::ReadNone), false);
    let heap_ty = k.m.func_ty(i32t, vec![i32t, i32t, i32t]);
    let heap = k.m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
    let ann_ty = k.m.func_ty(i32t, vec![i32t, i32t, props_ty]);
    let annotate = k.m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
    let (srv, uav_bits, zero) = (k.m.i32(0x0a), k.m.i32(0x100a), k.m.i32(0));
    let props = k.m.aggregate(props_ty, &[srv, zero]);
    let uav = k.m.aggregate(props_ty, &[uav_bits, zero]);
    Views { k, input, heap, annotate, props, uav }
}

impl Views {
    /// A view handle of heap slot `slot`, made in block `b`.
    fn view(&mut self, b: usize, slot: u32, props: V) -> V {
        let (op, s, f) = (self.k.m.i32(218), self.k.m.i32(slot), self.k.m.i32(0));
        let h = self.k.m.call(b, self.heap, vec![op, s, f]);
        let op = self.k.m.i32(216);
        self.k.m.call(b, self.annotate, vec![op, h, props])
    }
}

fn same_runs(before: &Module, after: &Module) {
    for x in [0, 3, 9, 10, 11, 20, 1 << 31] {
        assert_eq!(run(before, &[x, x ^ 5]), run(after, &[x, x ^ 5]), "input {x}");
    }
}

fn cond_brs(m: &Module) -> usize {
    let reached = m.reached();
    (0..m.blocks.len())
        .filter(|&b| reached[b] && matches!(m.blocks[b].term, Some(Term::CondBr(..))))
        .count()
}

/// entry: a read through slot 5, `c = x < 10`; then: a read at `x` through
/// slot 5, added; join: the sum, stored.
fn read_behind_if() -> Module {
    let mut v = views();
    let b = v.k.b;
    let (zero, ten) = (v.k.m.i32(0), v.k.m.i32(10));
    let x = v.k.m.call(b, v.input, vec![zero, zero]);
    let props = v.props;
    let h = v.view(b, 5, props);
    let r0 = v.k.m.call(b, v.k.reads, vec![zero, h]);
    let c = v.k.m.cmp(b, pred::IULT, x, ten);
    let (then, join) = (v.k.m.new_block(), v.k.m.new_block());
    v.k.m.terminate(b, Term::CondBr(c, then, join));
    let r1 = v.k.m.call(then, v.k.reads, vec![x, h]);
    let s = v.k.m.bin(then, Bin::Add, r1, r0);
    v.k.m.terminate(then, Term::Br(join));
    let i32t = v.k.m.int(32);
    let p = v.k.m.phi(join, i32t);
    v.k.m.set_phi(p, vec![(r0, b), (s, then)]);
    v.k.m.call(join, v.k.writes, vec![zero, p]);
    v.k.m.terminate(join, Term::Ret);
    v.k.m
}

#[test]
fn reads_outside_loops_stay_in_their_branches() {
    let mut m = read_behind_if();
    assert_eq!(m.hoist(), 0, "not in a loop");
    assert_eq!(m.unroll(1024), 0, "no loop");
    assert_eq!(cond_brs(&m), 1);
}

/// A read of the same place on passes where `i < 2` only, through slot
/// `slot` (a UAV if `uav`); slot 5 is read every pass.
fn read_behind_a_branch_in_a_loop(slot: u32, uav: bool) -> Module {
    let mut v = views();
    let b = v.k.b;
    let props = v.props;
    let h = v.view(b, 5, props);
    let p2 = if uav { v.uav } else { v.props };
    let h2 = v.view(b, slot, p2);
    let i32t = v.k.m.int(32);
    let (zero, one, two, four, seven) = (v.k.m.i32(0), v.k.m.i32(1), v.k.m.i32(2), v.k.m.i32(4), v.k.m.i32(7));
    let (head, arm, latch, exit) = (v.k.m.new_block(), v.k.m.new_block(), v.k.m.new_block(), v.k.m.new_block());
    v.k.m.terminate(b, Term::Br(head));
    let i = v.k.m.phi(head, i32t);
    let acc = v.k.m.phi(head, i32t);
    let r = v.k.m.call(head, v.k.reads, vec![i, h]);
    let acc1 = v.k.m.bin(head, Bin::Add, acc, r);
    let c = v.k.m.cmp(head, pred::IULT, i, two);
    v.k.m.terminate(head, Term::CondBr(c, arm, latch));
    let same = v.k.m.call(arm, v.k.reads, vec![seven, h2]);
    let acc2 = v.k.m.bin(arm, Bin::Add, acc1, same);
    v.k.m.terminate(arm, Term::Br(latch));
    let acc3 = v.k.m.phi(latch, i32t);
    v.k.m.set_phi(acc3, vec![(acc1, head), (acc2, arm)]);
    let next = v.k.m.bin(latch, Bin::Add, i, one);
    let more = v.k.m.cmp(latch, pred::IULT, next, four);
    v.k.m.terminate(latch, Term::CondBr(more, head, exit));
    v.k.m.set_phi(i, vec![(zero, b), (next, latch)]);
    v.k.m.set_phi(acc, vec![(zero, b), (acc3, latch)]);
    v.k.m.call(exit, v.k.writes, vec![zero, acc3]);
    v.k.m.terminate(exit, Term::Ret);
    v.k.m
}

#[test]
fn a_read_behind_a_branch_in_a_loop_leaves_it_where_its_descriptor_is_read_anyway() {
    let before = read_behind_a_branch_in_a_loop(5, false);
    let mut m = read_behind_a_branch_in_a_loop(5, false);
    assert_eq!(m.hoist(), 1);
    same_runs(&before, &m);
    m.write();
    // A descriptor read on no other path: its slot may hold anything.
    let mut m = read_behind_a_branch_in_a_loop(7, false);
    assert_eq!(m.hoist(), 0, "a descriptor read only behind the branch");
    // A UAV: another thread may write it.
    let mut m = read_behind_a_branch_in_a_loop(5, true);
    assert_eq!(m.hoist(), 0, "a UAV");
}

#[test]
fn a_read_of_the_same_place_each_pass_leaves_the_loop() {
    let reads_in = |m: &Module, b: usize| {
        m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Call(f, _) if m.funcs[f as usize].name == "dx.op.bufferLoad.i32"))
            .count()
    };
    let before = counted_reads(4, Extra::Invariant);
    let mut m = counted_reads(4, Extra::Invariant);
    assert_eq!(m.hoist(), 1);
    assert_eq!(reads_in(&m, 0), 1, "the read of the same place, before the loop");
    same_runs(&before, &m);
    m.write();
    // A store in the loop may change what a buffer read sees on the next pass.
    let mut m = counted_reads(4, Extra::InvariantAndStore);
    assert_eq!(m.hoist(), 0);
}

#[derive(Clone, Copy, PartialEq)]
enum Extra {
    None,
    Invariant,
    InvariantAndStore,
}

/// entry -> head (4 passes: `i` 0..4, a read at `i` each, and what `extra`
/// says) -> exit: the sum, stored.
fn counted_reads(passes: u32, extra: Extra) -> Module {
    let mut v = views();
    let b = v.k.b;
    let props = v.props;
    let h = v.view(b, 5, props);
    let i32t = v.k.m.int(32);
    let (zero, one, n) = (v.k.m.i32(0), v.k.m.i32(1), v.k.m.i32(passes));
    let (head, exit) = (v.k.m.new_block(), v.k.m.new_block());
    v.k.m.terminate(b, Term::Br(head));
    let i = v.k.m.phi(head, i32t);
    let acc = v.k.m.phi(head, i32t);
    let r = v.k.m.call(head, v.k.reads, vec![i, h]);
    let mut acc2 = v.k.m.bin(head, Bin::Add, acc, r);
    if extra != Extra::None {
        let seven = v.k.m.i32(7);
        let same = v.k.m.call(head, v.k.reads, vec![seven, h]);
        acc2 = v.k.m.bin(head, Bin::Add, acc2, same);
    }
    if extra == Extra::InvariantAndStore {
        v.k.m.call(head, v.k.writes, vec![i, acc2]);
    }
    let next = v.k.m.bin(head, Bin::Add, i, one);
    let more = v.k.m.cmp(head, pred::IULT, next, n);
    v.k.m.terminate(head, Term::CondBr(more, head, exit));
    v.k.m.set_phi(i, vec![(zero, b), (next, head)]);
    v.k.m.set_phi(acc, vec![(zero, b), (acc2, head)]);
    v.k.m.call(exit, v.k.writes, vec![zero, acc2]);
    v.k.m.terminate(exit, Term::Ret);
    v.k.m
}

#[test]
fn a_loop_of_fixed_trips_that_reads_is_unrolled() {
    let before = counted_reads(4, Extra::None);
    let mut m = counted_reads(4, Extra::None);
    assert_eq!(m.unroll(1024), 1);
    assert_eq!(cond_brs(&m), 0, "no loop left");
    same_runs(&before, &m);
    m.write();
    // Too many instructions for the limit: kept.
    let mut m = counted_reads(4, Extra::None);
    assert_eq!(m.unroll(8), 0);
}

#[test]
fn the_switch_parses() {
    use crate::emit::{ReadsEarly, parse_reads_early};
    let all = ReadsEarly { hoist: true, unroll: 1024 };
    assert_eq!(parse_reads_early(None), None);
    assert_eq!(parse_reads_early(Some("0")), None);
    assert_eq!(parse_reads_early(Some("1")), Some(all));
    assert_eq!(parse_reads_early(Some("all")), Some(all));
    assert_eq!(parse_reads_early(Some("hoist,unroll:512")), Some(ReadsEarly { hoist: true, unroll: 512 }));
    assert_eq!(parse_reads_early(Some("unroll")), Some(ReadsEarly { hoist: false, unroll: 1024 }));
    assert_eq!(parse_reads_early(Some("flatten")), None, "no such rule");
    assert_eq!(parse_reads_early(Some("nonsense")), None);
}
