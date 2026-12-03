//! Clamps at the head of a list (`TIDEWALK_CLAMP_HEAD=1`; off by default):
//! records no shader of the list writes before they are read are clamped
//! once, in the list's prelude, before any of the title's work.
//!
//! A batched clamp ([`super::batch`]) runs where an execution needs it, in
//! the middle of the title's draws: a dispatch between two waits, where the
//! card drains its work twice. In a captured frame (Series X, heavy stand)
//! 236 such passes served 9,064 executions and cut the title's runs of work
//! 207 times; their own time was 0.88 ms, the frame without them 2.0-2.8 ms
//! shorter. 110 of them read records whose last writer (a view a shader of
//! the frame was declared to write) was in an earlier list, 4 records nothing
//! in the frame writes: those are as they will be read when the list starts.
//!
//! So while the list is recorded, an execution whose record lies in no range
//! the list's shaders were declared to write so far takes a place in a
//! table of the head; the prelude, recorded when the list is submitted
//! (`Host::submit`), clamps the table in one pass with one wait and one move
//! of the head's scratch buffer to indirect arguments, and the list moves it
//! back to the common state when it closes. A shader that may write where it
//! is not declared (by address, through views it picks from the heap, or
//! not known yet) and a copy into a buffer end the head for the rest of the
//! recording: later records go to batches as before.
//!
//! The head charges a budget of its own, zeroed in the prelude: a list may
//! run up to twice [`super`]'s budget, half of it from the head. Each record
//! is bounded as in a batch (the same pass).

use windows::Win32::Graphics::Direct3D12::*;

use super::batch::{JOBS, SLOT, SOURCES, Table, WriteLog};
use crate::host::transition;

/// `TIDEWALK_CLAMP_HEAD=1`.
pub(crate) fn on() -> bool {
    crate::asked_for!("TIDEWALK_CLAMP_HEAD")
}

/// The passes of a head: its scratch buffer holds this many tables' places.
pub(crate) const PASSES: usize = 8;
/// The bytes of the head's scratch buffer.
pub(crate) const BYTES: u64 = PASSES as u64 * JOBS as u64 * SLOT as u64;

/// One pass of the head: its table, where the table is on the card, and the
/// sources it reads (number, GPU address; the list keeps the buffers).
pub(crate) struct Pass {
    table: Table,
    jobs: u64,
    sources: Vec<(u64, u64)>,
}

/// What a recording clamps at its head.
#[derive(Default)]
pub(crate) struct Head {
    /// What its shaders were declared to write so far.
    written: WriteLog,
    /// A shader that may write anywhere, or a copy into a buffer, was
    /// recorded: no record is clamped at the head from here on.
    closed: bool,
    passes: Vec<Pass>,
}

/// Where a record goes.
#[derive(Debug, PartialEq)]
pub(crate) enum Place {
    /// Its place in the head's scratch buffer.
    At(u64),
    /// The head can take it in a pass of its own: give it a table
    /// ([`Head::open`]) and ask again.
    NeedsPass,
    /// Not at the head.
    No,
}

impl Head {
    /// Shaders of the list may write `len` bytes from title `address` on.
    pub(crate) fn wrote(&mut self, address: u64, len: u64) {
        self.written.note(address, len);
    }

    /// No more records at the head in this recording.
    pub(crate) fn close(&mut self) {
        self.closed = true;
    }

    /// Whether the prelude has passes to record.
    pub(crate) fn any(&self) -> bool {
        self.passes.iter().any(|p| !p.sources.is_empty())
    }

    /// The place of the record of `kind` at `offset` of the host copy `id`
    /// (title bytes `address`, `len`), read from `gpu`.
    pub(crate) fn place(&mut self, (id, gpu): (u64, u64), (address, len): (u64, u64), offset: u64, kind: u32) -> Place {
        if self.closed || self.written.touches(address, len) || id == 0 {
            return Place::No;
        }
        for p in &mut self.passes {
            let known = p.sources.iter().any(|s| s.0 == id);
            if !known && (p.sources.len() == SOURCES || !p.table.add_source(id)) {
                continue;
            }
            if !known {
                p.sources.push((id, gpu));
            }
            if let Some(at) = p.table.place(id, offset, kind) {
                return Place::At(at);
            }
        }
        if self.passes.len() == PASSES || super::batch::words(kind).is_none() {
            return Place::No;
        }
        Place::NeedsPass
    }

    /// A pass more, its table at `at` (host address `jobs`).
    ///
    /// # Safety
    /// As [`Table::new`]'s.
    pub(crate) unsafe fn open(&mut self, at: *mut u8, jobs: u64) {
        let base = self.passes.len() as u32 * JOBS * SLOT;
        // SAFETY: the caller's.
        let table = unsafe { Table::new(at, base, [0; SOURCES]) };
        self.passes.push(Pass { table, jobs, sources: Vec::new() });
    }

    /// What the prelude records, with the head's scratch buffer and budget.
    pub(crate) fn plan(&self, scratch: &ID3D12Resource, budget: &ID3D12Resource) -> Plan {
        Plan { passes: self.plan_passes(), scratch: scratch.clone(), budget: budget.clone() }
    }

    /// Per pass with sources: its table on the card and its sources' GPU
    /// addresses (the first again where it has fewer).
    fn plan_passes(&self) -> Vec<(u64, [u64; SOURCES])> {
        self.passes
            .iter()
            .filter(|p| !p.sources.is_empty())
            .map(|p| {
                let mut at = [p.sources[0].1; SOURCES];
                for (i, s) in p.sources.iter().enumerate() {
                    at[i] = s.1;
                }
                (p.jobs, at)
            })
            .collect()
    }
}

/// The head's passes as the prelude records them: per pass its table on the
/// card and its sources' GPU addresses.
pub(crate) struct Plan {
    passes: Vec<(u64, [u64; SOURCES])>,
    scratch: ID3D12Resource,
    budget: ID3D12Resource,
}

/// Records `plan` into `l` (a prelude): the scratch buffer and the budget
/// come and go in the common state.
pub(crate) fn record(l: &ID3D12GraphicsCommandList, plan: &Plan) {
    if let Some(c) = super::batch_clamp() {
        record_with(c, l, plan);
    }
}

/// [`record`] with the batched clamp `c`.
fn record_with(c: &super::Clamp, l: &ID3D12GraphicsCommandList, plan: &Plan) {
    let Ok(l2) = windows::core::Interface::cast::<ID3D12GraphicsCommandList2>(l) else {
        return;
    };
    // Earlier lists' shader writes first: nothing of this list runs yet.
    let first = [
        super::uav_barrier(),
        transition(&plan.scratch, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        transition(&plan.budget, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST),
    ];
    // SAFETY: live buffers.
    let (scratch, budget) = unsafe { (plan.scratch.GetGPUVirtualAddress(), plan.budget.GetGPUVirtualAddress()) };
    let zeros = [0u64, 4, 8, 12, 16].map(|offset| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: budget + offset, Value: 0 });
    // SAFETY: an open list; our root signature and pipeline; the buffers
    // live until the list has run (the list keeps the sources, the head's
    // own are the list's); the tables are the list's upload memory.
    unsafe {
        crate::barstat::rb(l, &first);
        l2.WriteBufferImmediate(zeros.len() as u32, zeros.as_ptr(), None);
        crate::barstat::rb(l, &[transition(&plan.budget, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        l.SetComputeRootSignature(&c.root);
        l.SetPipelineState(&c.pso);
        for (jobs, sources) in &plan.passes {
            for (i, source) in sources.iter().enumerate() {
                l.SetComputeRootShaderResourceView(i as u32, *source);
            }
            l.SetComputeRootShaderResourceView(SOURCES as u32, *jobs);
            l.SetComputeRootUnorderedAccessView(SOURCES as u32 + 1, scratch);
            l.SetComputeRootUnorderedAccessView(SOURCES as u32 + 2, budget);
            l.Dispatch(JOBS.div_ceil(64), 1, 1);
        }
        crate::barstat::rb(l, &[
            transition(&plan.scratch, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT),
            transition(&plan.budget, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON),
        ]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(n: usize) -> Vec<u32> {
        vec![0u32; n * (4 + 4 * JOBS as usize)]
    }

    #[test]
    fn head_places_what_no_shader_wrote() {
        let mut head = Head::default();
        let mut table = words(1);
        let src = |id| (id, 0x1000 * id);
        // No pass yet: one is asked for.
        assert_eq!(head.place(src(1), (0x8000, 12), 0, 2), Place::NeedsPass);
        // SAFETY: a table's worth of words that outlive the head.
        unsafe { head.open(table.as_mut_ptr().cast(), 0x100) };
        assert_eq!(head.place(src(1), (0x8000, 12), 0, 2), Place::At(0));
        // The same record again: the same place.
        assert_eq!(head.place(src(1), (0x8000, 12), 0, 2), Place::At(0));
        assert_eq!(head.place(src(1), (0x8020, 12), 32, 10), Place::At(u64::from(SLOT)));
        // Four sources a pass.
        for id in 2..=4 {
            assert_eq!(head.place(src(id), (0x9000, 12), 0, 2), Place::At(u64::from(SLOT) * id));
        }
        assert_eq!(head.place(src(5), (0x9000, 12), 0, 2), Place::NeedsPass);
        // A record a shader of the list was declared to write: not at the head.
        head.wrote(0x8008, 4);
        assert_eq!(head.place(src(1), (0x8000, 12), 0, 2), Place::No);
        assert_eq!(head.place(src(1), (0x8020, 12), 32, 10), Place::At(u64::from(SLOT)));
        // Closed: nothing more.
        head.close();
        assert_eq!(head.place(src(1), (0x8020, 12), 32, 10), Place::No);
        assert!(head.any());
        // The table: the count, then each job (source, kind, words, times;
        // offset; place).
        assert_eq!(table[0], 5);
        assert_eq!(&table[4..7], &[super::super::batch::job(0, 2, 2), 0, 0]);
        assert_eq!(&table[8..11], &[super::super::batch::job(0, 10, 2), 32, SLOT]);
        assert_eq!(&table[12..15], &[super::super::batch::job(1, 2, 1), 0, 2 * SLOT]);
        let plan = head.plan_passes();
        assert_eq!(plan, [(0x100, [0x1000, 0x2000, 0x3000, 0x4000])]);
    }

    /// The prelude's pass bounds what records ask for, four billion
    /// vertices or groups among them, and makes mesh records x,1,1.
    #[test]
    fn warp_head_bounds_huge_counts() {
        use super::super::batch;
        let Some(mut warp) = crate::indirect::tests::WarpHarness::new() else {
            return;
        };
        let pass = super::super::make_from(&warp.device, batch::SOURCE).expect("the batched clamp must compile on WARP");
        let records: [(u32, [u32; 5], &[u32]); 6] = [
            (0, [u32::MAX, 1, 5, 6, 0], &[0, 0, 5, 6]),
            (1, [3, u32::MAX, 7, 8, 9], &[3, (1 << 26) / 3, 7, 8, 9]),
            (2, [u32::MAX, u32::MAX, u32::MAX, 0, 0], &[0, 0, 0]),
            (10, [u32::MAX, 7, 7, 0, 0], &[0, 0, 0]),
            (10, [12, 0xdead, 0xbeef, 0, 0], &[12, 1, 1]),
            (2, [4, 2, 1, 0, 0], &[4, 2, 1]),
        ];
        let (_src, src_ptr, src_gpu) = warp.shared_buffer(64 << 10);
        for (i, (_, words, _)) in records.iter().enumerate() {
            for (w, word) in words.iter().enumerate() {
                // SAFETY: six records of 32 bytes in 64 KiB.
                unsafe { src_ptr.cast::<u32>().add(i * 8 + w).write_volatile(*word) };
            }
        }
        let (_table, table_ptr, table_gpu) = warp.shared_buffer(batch::TABLE);
        let mut head = Head::default();
        // SAFETY: the mapped table, which outlives the list's run.
        unsafe { head.open(table_ptr, table_gpu) };
        for (i, (kind, _, _)) in records.iter().enumerate() {
            let at = i as u64 * 32;
            assert_eq!(head.place((1, src_gpu), (0x1000 + at, 20), at, *kind), Place::At(i as u64 * u64::from(SLOT)));
        }
        let scratch = warp.default_uav(BYTES);
        let budget = warp.default_uav(64 << 10);
        let (back, back_ptr, _) = warp.shared_buffer(64 << 10);
        record_with(&pass, &warp.list, &head.plan(&scratch, &budget));
        // SAFETY: an open list; the clamped records are readable as arguments.
        unsafe {
            crate::barstat::rb(&warp.list, &[transition(&scratch, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            warp.list.CopyBufferRegion(&back, 0, &scratch, 0, records.len() as u64 * u64::from(SLOT));
            crate::barstat::rb(&warp.list, &[transition(&scratch, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        }
        warp.submit_and_wait();
        for (i, (kind, input, want)) in records.iter().enumerate() {
            // SAFETY: the list has run; mapped words.
            let got: Vec<u32> = (0..want.len()).map(|w| unsafe { back_ptr.cast::<u32>().add(i * SLOT as usize / 4 + w).read_volatile() }).collect();
            assert_eq!(got, *want, "record {i} of kind {kind}: {input:x?}");
        }
    }

    #[test]
    fn head_takes_no_more_passes_than_its_buffer_holds() {
        let mut head = Head::default();
        let mut tables = words(PASSES);
        for n in 0..PASSES as u64 {
            let src = (1 + n, 0x1000);
            assert_eq!(head.place(src, (0x8000, 16), 0, 0), Place::NeedsPass);
            // SAFETY: a table's worth of words that outlive the head.
            unsafe { head.open(tables.as_mut_ptr().add(n as usize * (4 + 4 * JOBS as usize)).cast(), 0x100) };
            // A pass full of one source's records.
            for r in 0..u64::from(JOBS) {
                assert_eq!(head.place(src, (0x8000 + r * 16, 16), r * 16, 0), Place::At((n * u64::from(JOBS) + r) * u64::from(SLOT)));
            }
        }
        assert_eq!(head.place((99, 0x1000), (0x100000, 16), 0, 0), Place::No);
        assert_eq!(head.plan_passes().len(), PASSES);
    }
}
