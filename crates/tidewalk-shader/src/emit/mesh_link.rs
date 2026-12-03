//! Link oversized mesh output signatures against the paired pixel program.
//! Do this after translating the original exports. Their half packing and all
//! root bindings are then identical for every use of the same title shader.
use super::{
    HostShader,
    container::{self, SigElement},
    shader::Shader,
};
use crate::dxbc::u32_at;
use crate::{Container, FourCC, ShaderError};

/// Enable linking for oversized mesh shaders (`TIDEWALK_MESH_LINK=1`), or for
/// every mesh shader (`all`, [`mesh_link_all`]).
pub fn mesh_link_enabled() -> bool {
    std::env::var_os("TIDEWALK_MESH_LINK").is_some_and(|v| v == "1" || v == "all")
}

/// `TIDEWALK_MESH_LINK=all` (off by default; keyed in the shader cache by value):
/// link every mesh shader to the pixel shader of its pipeline, not only the
/// oversized ones. Its generic outputs the pixel shader does not read (all of
/// them for a depth-only draw) are dropped, and the code that computes only
/// them goes with them. Exact: nothing reads what is dropped. Offline, the
/// heavy walk's 1,651 mesh pipelines (2026-12-01): mesh instructions -2.8%
/// (depth-only -4.1%), output bytes per group -12% (depth-only -28%; over
/// 16 KiB: 778 pipelines before, 586 after). A pipeline's first making
/// translates its linked pair (cached after that; `warm` makes the book's).
pub fn mesh_link_all() -> bool {
    std::env::var_os("TIDEWALK_MESH_LINK").is_some_and(|v| v == "all")
}

/// Whether a translated mesh template needs its pixel signature before PSO creation.
pub fn mesh_requires_link(dxil: &[u8]) -> Result<bool, ShaderError> {
    Ok(mesh_output_bytes(dxil)? > container::MESH_OUTPUT_LIMIT)
}

/// The bytes of a translated mesh shader's vertex and primitive outputs, as the validator
/// counts them against its 32 KiB limit.
pub fn mesh_output_bytes(dxil: &[u8]) -> Result<u64, ShaderError> {
    let c = Container::parse(dxil)?;
    let p = c
        .part(FourCC::PSV0)
        .ok_or(ShaderError::Malformed("missing mesh PSV"))?
        .data;
    let limits = u32_at(p, 16)?;
    let bytes = |tag, limit: u32| -> Result<u64, ShaderError> {
        let Some(part) = c.part(tag) else {
            return Ok(0);
        };
        let data = part.data;
        let count = u32_at(data, 0)? as usize;
        let start = u32_at(data, 4)? as usize;
        let rows = data
            .get(start..)
            .and_then(|s| s.get(..count.checked_mul(32)?))
            .ok_or(ShaderError::Malformed("truncated mesh signature"))?;
        let scalars: u64 = rows
            .chunks_exact(32)
            .map(|r| u64::from(r[24].count_ones()))
            .sum();
        Ok(4 * scalars * u64::from(limit).next_multiple_of(32))
    };
    Ok(bytes(FourCC::OSG1, limits & 0xffff)? + bytes(FourCC::PSG1, limits >> 16)?)
}

/// Materialize the mesh variant for a specific translated pixel shader, or a depth-only draw.
pub fn link_mesh(source: &[u8], pixel: Option<&[u8]>) -> Result<HostShader, ShaderError> {
    let mut inputs = Vec::new();
    if let Some(pixel) = pixel {
        let c = Container::parse(pixel)?;
        if let Some(part) = c.part(FourCC::ISG1) {
            inputs = super::signature(part.data)?;
            let base = u32_at(part.data, 4)? as usize;
            for (i, input) in inputs.iter_mut().enumerate() {
                input.usage = part.data[base + i * 32 + 25] >> input.col;
            }
        }
    }
    let linked = scoped_translate(source, inputs)?;
    if mesh_requires_link(&linked.dxil)? {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "live mesh outputs exceed the 32 KiB limit",
        });
    }
    Ok(linked)
}

// Lowering may retry with a different control-flow form. Keep the requested
// linkage across those attempts, restoring the caller's context on unwind.
thread_local! {
    static INPUTS: std::cell::RefCell<Option<Vec<SigElement>>> = const { std::cell::RefCell::new(None) };
}
fn scoped_translate(source: &[u8], inputs: Vec<SigElement>) -> Result<HostShader, ShaderError> {
    struct Restore(Option<Vec<SigElement>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            INPUTS.set(self.0.take());
        }
    }
    let _restore = Restore(INPUTS.replace(Some(inputs)));
    super::translate(source)
}

/// Remove unread generic inputs and narrow the remaining declarations to their
/// live prefix, exactly as on the producing mesh stage.
pub fn link_pixel(source: &[u8]) -> Result<HostShader, ShaderError> {
    scoped_translate(source, Vec::new())
}

pub(super) fn apply(shader: &mut Shader) {
    INPUTS.with_borrow(|scope| {
        let Some(inputs) = scope else { return };
        if shader.pixel {
            let mut map = Vec::with_capacity(shader.inputs.len());
            let mut next = 0;
            shader.inputs.retain_mut(|i| {
                if i.kind == 0 {
                    i.cols = i.cols.min((8 - i.usage.leading_zeros()) as u8);
                }
                let keep = i.cols != 0;
                map.push(keep.then_some((next, i.cols)));
                next += u32::from(keep);
                keep
            });
            shader.m.link_signature_ops(&[], &[], &map);
        } else if shader.mesh.is_some() {
            link_outputs(shader, inputs);
        }
    });
}

fn link_outputs(shader: &mut Shader, inputs: &[SigElement]) {
    let prune = |outputs: &mut Vec<SigElement>| {
        let mut map = Vec::with_capacity(outputs.len());
        let mut next = 0;
        outputs.retain_mut(|o| {
            if o.kind == 0 {
                let used = inputs
                    .iter()
                    .filter(|i| {
                        i.kind == 0 && i.index == o.index && i.name.eq_ignore_ascii_case(&o.name)
                    })
                    .map(|i| i.usage)
                    .fold(0u8, |a, b| a | b);
                o.cols = o.cols.min((8 - used.leading_zeros()) as u8);
                o.usage &= ((1u16 << o.cols) - 1) as u8;
            }
            let keep = o.cols != 0;
            map.push(keep.then_some((next, o.cols)));
            next += u32::from(keep);
            keep
        });
        map
    };
    let vertex = prune(&mut shader.outputs);
    let primitive = prune(&mut shader.prims);
    shader.m.link_signature_ops(&vertex, &primitive, &[]);
}
