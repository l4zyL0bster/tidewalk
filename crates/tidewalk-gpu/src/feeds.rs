//! Diagnostics (`TIDEWALK_SHADER_STUB_FEEDS=1`, off by default): the compute pipelines whose
//! declared writes are later read as indirect arguments or counts, for the keep list of
//! `TIDEWALK_SHADER_STUB` (`tidewalk_shader::emit::stub`). Whether a program writes what draws
//! read so is not known when it is translated: the buffers are picked at the dispatch.
//!
//! A line the first time each such pipeline is seen, naming its shader's hash as
//! `TIDEWALK_SHADER_STUB_KEEP` takes it. Needs no stub and no warm: run with the switch alone.
//!
//! shortcut: "declared writes" are the ranges of the views a dispatch binds as writable,
//! not what it wrote: a pipeline writing anywhere in a large buffer that also holds arguments
//! is named too. The last pipeline to declare a range is the one named for it.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TIDEWALK_SHADER_STUB_FEEDS").is_some_and(|v| v == "1"))
}

thread_local! {
    /// The shader hash of the compute pipeline binding its views on this thread ("": none).
    static BINDING: Cell<&'static str> = const { Cell::new("") };
}

/// While it lives, writes declared on this thread are the compute pipeline's.
pub(crate) struct Binding(&'static str);

impl Drop for Binding {
    fn drop(&mut self) {
        BINDING.set(self.0);
    }
}

/// A compute pipeline `p` binds its views (`compute` false: a draw, not followed).
pub(crate) fn binding(p: &crate::pipeline::host::HostPipeline, compute: bool) -> Option<Binding> {
    if !compute || !on() {
        return None;
    }
    let hash = p.stages.first().map_or("", |s| intern(&s.shader.hash));
    Some(Binding(BINDING.replace(hash)))
}

/// The hashes, kept for the life of the process (one per program).
fn intern(hash: &str) -> &'static str {
    static ALL: Mutex<Option<HashSet<&'static str>>> = Mutex::new(None);
    let mut all = ALL.lock().unwrap_or_else(|e| e.into_inner());
    let all = all.get_or_insert_with(Default::default);
    if let Some(&h) = all.get(hash) {
        return h;
    }
    let h: &'static str = Box::leak(hash.to_owned().into_boxed_str());
    all.insert(h);
    h
}

/// The last compute pipeline to declare a write of each range.
static WRITERS: Mutex<Option<HashMap<(u64, u64), &'static str>>> = Mutex::new(None);

/// The pipeline binding on this thread declares that it writes `len` bytes at `address`.
pub(crate) fn wrote(address: u64, len: u64) {
    let hash = BINDING.get();
    if hash.is_empty() || len == 0 {
        return;
    }
    WRITERS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert((address, len), hash);
}

/// An indirect execution of `kind` (0 draw, 1 indexed draw, 2 dispatch, 10 mesh, 105
/// single-pass dispatch) reads `len` bytes at `address` as its arguments (`count`: as its
/// count).
pub(crate) fn read(address: u64, len: u64, kind: u32, count: bool) {
    if !on() {
        return;
    }
    let writers: Vec<&'static str> = {
        let all = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(all) = all.as_ref() else { return };
        all.iter()
            .filter(|((a, n), _)| *a < address + len && address < a + n)
            .map(|(_, h)| *h)
            .collect()
    };
    static NAMED: Mutex<Option<HashSet<(&'static str, u32, bool)>>> = Mutex::new(None);
    let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
    let named = named.get_or_insert_with(Default::default);
    for shader in writers {
        if named.insert((shader, kind, count)) {
            tracing::info!(
                shader,
                kind,
                read_as = if count { "count" } else { "arguments" },
                address = format_args!("{address:#x}"),
                "TIDEWALK_SHADER_STUB_FEEDS: a compute pipeline's declared writes are read by an indirect execution (TIDEWALK_SHADER_STUB_KEEP=<shader> keeps it real)"
            );
        }
    }
}
