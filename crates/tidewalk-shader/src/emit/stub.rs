//! `TIDEWALK_SHADER_STUB=pixel,compute` (a measurement; off by default): the title's pixel and
//! compute programs keep their bindings, signatures and thread-group sizes but lose their
//! bodies. A pixel program writes a constant to each of its targets, a compute program
//! returns. Everything around the title's shaders stays (its lists, barriers, waits, state
//! changes, our copies of what the shaders are declared to write), so one run shows the
//! card's time without the content of the shaders. The picture is wrong on purpose.
//!
//! The heavy scene (Series X mode, RTX 4090, 2026-12-01) kept the card busy about 30 ms a
//! frame, yet drawing it at 1080p instead of 1440p changed the frame by 0.4 ms: how much of
//! that time is in the title's shaders was not known.
//!
//! A stub is made from the real translation ([`super::translate`] runs first): its
//! `HostShader` fields are kept as they are, so the host builds the same root signature and
//! binds and declares the same views; only the DXIL is emitted again, from the real one's
//! input and output signatures and its `PSV0` thread-group and wave size. A program that does
//! not translate is dropped as before. The shader cache keys on both switches.
//!
//! Kept real:
//! * vertex, hull, domain, geometry and mesh programs, and our own passes (those never come
//!   through [`super::translate`]);
//! * pixel programs that write depth, coverage or stencil (what later draws test against)
//!   or store to memory (UAVs, ROVs): counted apart;
//! * compute programs that `TIDEWALK_SHADER_STUB_KEEP=<text>,...` names: a text the container
//!   holds (matched as `TIDEWALK_WAVE_FOLDED_SKIP` matches, `*` holds all) or its 16-digit
//!   hash as the logs print it.
//!
//! Whether a compute program writes what later draws read as arguments or counts cannot be
//! known when it is translated: the buffers are picked at the dispatch and the draw. In
//! diagnostics builds tidewalk-gpu's `feeds` names the compute pipelines whose declared writes
//! were read so, for the keep list. A stubbed pixel program no longer discards: alpha-tested
//! surfaces cover their whole triangles.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use super::bitcode::{Attr, Term};
use super::shader::Shader;
use super::{HostShader, default_interp, holds_any, signature, signature_interpolation};
use crate::ShaderError;
use crate::dxbc::{Container, FourCC};
use crate::gfx10::Encoding;
use crate::native::{HwStage, NativeProgram};

/// `TIDEWALK_SHADER_STUB=pixel`.
pub const PIXEL: u8 = 1;
/// `TIDEWALK_SHADER_STUB=compute`.
pub const COMPUTE: u8 = 2;

/// `TIDEWALK_SHADER_STUB`'s modes ([`PIXEL`], [`COMPUTE`]). Pure, for testing.
fn parse_modes(value: Option<&str>) -> u8 {
    value.map_or(0, |v| {
        v.split(',').map(str::trim).fold(0, |m, t| {
            m | match t {
                "pixel" => PIXEL,
                "compute" => COMPUTE,
                _ => 0,
            }
        })
    })
}

/// The modes on (0: off).
pub fn modes() -> u8 {
    static ON: OnceLock<u8> = OnceLock::new();
    *ON.get_or_init(|| parse_modes(std::env::var("TIDEWALK_SHADER_STUB").ok().as_deref()))
}

/// `TIDEWALK_SHADER_STUB_KEEP`'s texts.
pub fn keep() -> &'static [String] {
    static KEEP: OnceLock<Vec<String>> = OnceLock::new();
    KEEP.get_or_init(|| {
        std::env::var("TIDEWALK_SHADER_STUB_KEEP")
            .map(|v| v.split(',').map(str::trim).filter(|t| !t.is_empty()).map(String::from).collect())
            .unwrap_or_default()
    })
}

/// What the switch does with a program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Not a program the modes on touch.
    Real,
    Stubbed,
    /// A pixel program that writes depth, coverage or stencil.
    KeptOutputs,
    /// A pixel program that stores to memory.
    KeptStores,
    /// A compute program the keep list names.
    KeptNamed,
}

/// Pure, for testing.
fn decide(modes: u8, stage: HwStage, special_outputs: bool, stores: bool, named: bool) -> Verdict {
    match stage {
        HwStage::Ps if modes & PIXEL != 0 => {
            if special_outputs {
                Verdict::KeptOutputs
            } else if stores {
                Verdict::KeptStores
            } else {
                Verdict::Stubbed
            }
        }
        HwStage::Cs if modes & COMPUTE != 0 => {
            if named { Verdict::KeptNamed } else { Verdict::Stubbed }
        }
        _ => Verdict::Real,
    }
}

/// What the switch does with `native`, the program of `container` (parsed: `c`).
pub(crate) fn verdict(container: &[u8], c: &Container, native: &NativeProgram) -> Verdict {
    let modes = modes();
    if modes == 0 {
        return Verdict::Real;
    }
    let pixel = native.stage == HwStage::Ps;
    // (SV_Coverage, SV_Depth, SV_DepthLessEqual, SV_DepthGreaterEqual, SV_StencilRef)
    let special = pixel
        && c.part(FourCC::OSG1)
            .and_then(|p| signature(p.data).ok())
            .is_some_and(|o| o.iter().any(|e| matches!(e.kind, 14 | 17..=20)));
    let stores = pixel
        && crate::gfx10::decode(&native.code).is_ok_and(|code| {
            code.iter().any(|i| {
                !matches!(i.encoding, Encoding::Ds | Encoding::Scratch)
                    && i.name().is_some_and(|n| crate::fold::writes_memory(i, n))
            })
        });
    let named = native.stage == HwStage::Cs && {
        let list = keep();
        let parts: Vec<&[u8]> = c.parts.iter().map(|p| p.data).collect();
        !list.is_empty() && (holds_any(list, &parts) || {
            let hash = blake3::hash(container).to_hex();
            list.iter().any(|t| *t == hash[..16])
        })
    };
    decide(modes, native.stage, special, stores, named)
}

/// Stubbed pixel, stubbed compute, kept pixel (depth, coverage or stencil), kept pixel
/// (stores), kept compute (named): distinct containers [`note`] saw.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Counts the program of `container` once ([`counts`]); the shader cache calls it for every
/// program it serves, translated or from the cache.
pub fn note(container: &[u8]) {
    if modes() == 0 {
        return;
    }
    static SEEN: Mutex<Option<std::collections::HashSet<[u8; 32]>>> = Mutex::new(None);
    if !SEEN.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(*blake3::hash(container).as_bytes()) {
        return;
    }
    let Ok(c) = Container::parse(container) else { return };
    let Ok(native) = super::program(&c) else { return };
    let n = match verdict(container, &c, &native) {
        Verdict::Real => return,
        Verdict::Stubbed if native.stage == HwStage::Ps => 0,
        Verdict::Stubbed => 1,
        Verdict::KeptOutputs => 2,
        Verdict::KeptStores => 3,
        Verdict::KeptNamed => 4,
    };
    COUNTS[n].fetch_add(1, Relaxed);
}

/// [`COUNTS`] so far.
pub fn counts() -> [u64; 5] {
    COUNTS.each_ref().map(|n| n.load(Relaxed))
}

/// `real` with an empty body: a pixel program writes 0.5 (floats) or 0 (integers) to each
/// output, a compute program returns.
pub(crate) fn stubbed(real: HostShader) -> Result<HostShader, ShaderError> {
    let c = Container::parse(&real.dxil)?;
    let psv = c.part(FourCC::PSV0).ok_or(ShaderError::Malformed("no PSV0 part"))?.data;
    // (PSVRuntimeInfo after its size)
    let info = |at: usize| crate::dxbc::u32_at(psv, 4 + at);
    let pixel = real.stage == HwStage::Ps;
    let mut s = Shader::new(pixel);
    let b = s.entry;
    if pixel {
        let sig = |fourcc| c.part(fourcc).map_or(Ok(Vec::new()), |p| signature(p.data));
        let mut inputs = sig(FourCC::ISG1)?;
        for e in &mut inputs {
            e.interp = default_interp(e.kind, e.comp);
        }
        signature_interpolation(psv, &mut inputs, true)?;
        // (declared, as DXC declares it, by an SV_Barycentrics in the signature)
        if inputs.iter().any(|e| e.kind == 28) {
            s.flags |= super::shader::flags::BARYCENTRICS;
        }
        let mut outputs = sig(FourCC::OSG1)?;
        for (id, e) in outputs.iter_mut().enumerate() {
            for col in 0..e.cols {
                let (suffix, value) = if e.comp == 9 { (".f32", s.m.f32(0.5f32.to_bits())) } else { (".i32", s.m.i32(0)) };
                let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), value];
                s.op(b, &format!("storeOutput{suffix}"), Attr::NoUnwind, s.t.void, 5, &args);
            }
            e.usage = (1 << e.cols) - 1;
        }
        s.inputs = inputs;
        s.outputs = outputs;
    } else {
        s.threads = Some([info(36)?, info(40)?, info(44)?]);
        let (min, max) = (info(16)?, info(20)?);
        s.wave_size = (min == max && min != 0).then_some(min);
    }
    s.m.terminate(b, Term::Ret);
    Ok(HostShader { dxil: s.finish(), ..real })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_are_read_from_a_comma_list() {
        assert_eq!(parse_modes(None), 0);
        assert_eq!(parse_modes(Some("")), 0);
        assert_eq!(parse_modes(Some("pixel")), PIXEL);
        assert_eq!(parse_modes(Some("compute")), COMPUTE);
        assert_eq!(parse_modes(Some(" pixel , compute ")), PIXEL | COMPUTE);
        assert_eq!(parse_modes(Some("vertex,1")), 0);
    }

    #[test]
    fn stubs_only_plain_pixel_and_unnamed_compute_programs() {
        use Verdict::*;
        let both = PIXEL | COMPUTE;
        // (modes, stage, depth/coverage/stencil output, stores, named) -> verdict
        let cases = [
            (both, HwStage::Ps, false, false, false, Stubbed),
            (both, HwStage::Ps, true, false, false, KeptOutputs),
            (both, HwStage::Ps, true, true, false, KeptOutputs),
            (both, HwStage::Ps, false, true, false, KeptStores),
            // (the keep list names compute programs only)
            (both, HwStage::Ps, false, false, true, Stubbed),
            (both, HwStage::Cs, false, false, false, Stubbed),
            (both, HwStage::Cs, false, true, false, Stubbed),
            (both, HwStage::Cs, false, false, true, KeptNamed),
            (both, HwStage::Vs, false, false, false, Real),
            (both, HwStage::Ms, false, false, false, Real),
            (both, HwStage::Gs, false, false, false, Real),
            (both, HwStage::Hs, false, false, false, Real),
            (PIXEL, HwStage::Cs, false, false, false, Real),
            (COMPUTE, HwStage::Ps, false, false, false, Real),
            (0, HwStage::Ps, false, false, false, Real),
            (0, HwStage::Cs, false, false, false, Real),
        ];
        for (modes, stage, special, stores, named, want) in cases {
            assert_eq!(decide(modes, stage, special, stores, named), want, "{modes} {stage:?} {special} {stores} {named}");
        }
    }
}
