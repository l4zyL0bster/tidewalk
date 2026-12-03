//! First-lane loops around one register-indexed move (`TIDEWALK_LANE_DIRECT=1`).
//!
//! The console indexes registers with M0, a scalar, so for an index that may differ between
//! lanes its compiler loops: each pass takes the first remaining lane's index
//! (`v_readfirstlane_b32`), runs the move with the lanes whose index is that one, and removes
//! them from EXEC until none is left. A host lane can index with its own value, so the loop is
//! emulation of a limit the host does not have. Matched here, the loop's compare holds in every
//! lane and its first-lane read is the lane's own index, as `resource::Waterfall` does for
//! descriptors: one pass serves every lane and the clean-up folds the loop away.

use std::collections::HashSet;

use crate::gfx10::{Fields, Operand};
use crate::ir::{EXEC, Exit, Inst, M0, Program, Reg, Value};

/// The loops found: their compares (block, instruction), true in every lane, and the
/// `v_readfirstlane_b32` results, each the lane's own index.
#[derive(Debug, Default)]
pub(super) struct Direct {
    pub compares: HashSet<(usize, usize)>,
    pub reads: HashSet<Value>,
}

/// Every loop of one block `h` that is exactly (`s_nop`s aside, which the IR drops)
///
/// ```text
/// h:  v_readfirstlane_b32 s, vI
///     v_cmp_eq_u32        m, s, vI        (either operand order; not v_cmpx)
///     s_and_saveexec_b*   d, m            } either order
///     s_mov_b32           m0, s           }
///     v_movrels_b32 / v_movreld_b32 / v_movrelsd_b32   (M0 from that s_mov)
///     s_xor_b*            exec, exec, d
///     s_cbranch_execnz    h
/// ```
///
/// entered from one other block, where no scalar the loop writes (s, m, d, M0, SCC, EXEC inside
/// the loop, and their joins in `h`) is read outside `h` or past the instruction the pattern
/// reads it in.
///
/// Why one pass with each lane's own index is the same program: a lane is in EXEC in exactly
/// one pass, the one whose first-lane index equals its own; there the move reads and writes
/// only that lane's registers, with M0 = its index; in every other pass EXEC leaves its
/// registers as they are. Its VGPRs after the loop are those of one move with M0 = its own
/// index. EXEC after the loop holds no lane either way (the xor removes every lane that
/// matched, and with the compare true that is every lane), and the other scalars the loop
/// writes are read by nobody after it.
pub(super) fn find(p: &Program) -> Direct {
    let mut out = Direct::default();
    for h in 0..p.blocks.len() {
        if let Some((cmp, read)) = loop_at(p, h) {
            out.compares.insert((h, cmp));
            out.reads.insert(read);
        }
    }
    out
}

fn loop_at(p: &Program, h: usize) -> Option<(usize, Value)> {
    let block = &p.blocks[h];
    if block.preds.len() != 2 || !block.preds.contains(&h) {
        return None;
    }
    let Exit::Branch { taken, not_taken } = block.exit else {
        return None;
    };
    if taken != h || not_taken == h {
        return None;
    }
    let [rfl, cmp, a, b, mv, xor, branch] = &block.insts[..] else {
        return None;
    };
    if branch.name() != "s_cbranch_execnz" {
        return None;
    }
    let is_exec = |r: &(Reg, Value)| matches!(r.0, Reg::S(c) if c == EXEC || c == EXEC + 1);
    // v_readfirstlane_b32 s, vI
    let Fields::Valu(f) = &rfl.fields else { return None };
    let Some(&Operand::Vector { reg: vi, .. }) = f.src.first() else {
        return None;
    };
    if rfl.name() != "v_readfirstlane_b32" {
        return None;
    }
    let x = rfl.read(Reg::V(vi))?;
    let [(Reg::S(_), s)] = rfl.writes[..] else { return None };
    // v_cmp_eq_u32 m, s, vI: reads s and x only (and EXEC), writes a mask that is not EXEC
    if cmp.name() != "v_cmp_eq_u32" || cmp.writes.iter().any(|w| is_exec(w)) {
        return None;
    }
    let mut operands: Vec<Value> = cmp.reads.iter().filter(|r| !is_exec(r)).map(|r| r.1).collect();
    operands.sort_unstable();
    let mut want = vec![s, x];
    want.sort_unstable();
    if operands != want {
        return None;
    }
    let m: Vec<Value> = cmp.writes.iter().map(|w| w.1).collect();
    // s_and_saveexec_b* d, m and s_mov_b32 m0, s, in either order
    let (save, mov) = if a.name().starts_with("s_and_saveexec_b") { (a, b) } else { (b, a) };
    if !save.name().starts_with("s_and_saveexec_b") || mov.name() != "s_mov_b32" {
        return None;
    }
    let save_reads: Vec<Value> = save.reads.iter().filter(|r| !is_exec(r)).map(|r| r.1).collect();
    if save_reads != m {
        return None;
    }
    let d: Vec<Value> = save
        .writes
        .iter()
        .filter(|w| !is_exec(w) && w.0 != Reg::Scc)
        .map(|w| w.1)
        .collect();
    let exec_in: Vec<Value> = save.writes.iter().filter(|w| is_exec(w)).map(|w| w.1).collect();
    let [(Reg::S(M0), m0)] = mov.writes[..] else { return None };
    if mov.reads[..] != [(rfl.writes[0].0, s)] {
        return None;
    }
    // the move, M0 from that s_mov
    if !matches!(mv.name(), "v_movrels_b32" | "v_movreld_b32" | "v_movrelsd_b32") || mv.read(Reg::S(M0)) != Some(m0) {
        return None;
    }
    // s_xor_b* exec, exec, d
    if !xor.name().starts_with("s_xor_b")
        || !xor.writes.iter().filter(|w| w.0 != Reg::Scc).all(is_exec)
        || xor.reads.iter().any(|r| !(is_exec(r) && exec_in.contains(&r.1) || d.contains(&r.1)))
    {
        return None;
    }
    let exec_out: Vec<Value> = xor.writes.iter().filter(|w| is_exec(w)).map(|w| w.1).collect();
    if d.is_empty() || exec_in.is_empty() || exec_out.is_empty() {
        return None;
    }
    // The loop's scalars, and which instruction of the pattern may read which.
    let mut scalars: HashSet<Value> = [rfl, cmp, save, mov, xor]
        .iter()
        .flat_map(|i| &i.writes)
        .filter(|w| !matches!(w.0, Reg::V(_)))
        .map(|w| w.1)
        .collect();
    scalars.extend(block.phis.iter().filter(|f| !matches!(f.reg, Reg::V(_))).map(|f| f.value));
    // (EXEC after the loop holds no lane in either form: whoever reads it may)
    for v in &exec_out {
        scalars.remove(v);
    }
    let ok = |i: &Inst, r: &(Reg, Value)| -> bool {
        let at = |q: &Inst| std::ptr::eq(i, q);
        let exec_phi = is_exec(r) && block.phis.iter().any(|f| f.value == r.1);
        (at(rfl) && exec_phi)
            || (at(cmp) && (r.1 == s || exec_phi))
            || (at(save) && (m.contains(&r.1) || exec_phi))
            || (at(mov) && r.1 == s)
            || (at(mv) && (r.1 == m0 || is_exec(r) && exec_in.contains(&r.1)))
            || (at(xor) && (d.contains(&r.1) || is_exec(r) && exec_in.contains(&r.1)))
            || (at(branch) && is_exec(r) && exec_out.contains(&r.1))
    };
    for (q, other) in p.blocks.iter().enumerate() {
        for i in &other.insts {
            if i.reads.iter().any(|r| scalars.contains(&r.1) && (q != h || !ok(i, r))) {
                return None;
            }
        }
        // (the loop's own joins take its back edge; no other join may)
        if q != h && other.phis.iter().any(|f| f.args.iter().any(|a| scalars.contains(a))) {
            return None;
        }
    }
    Some((1, s))
}
