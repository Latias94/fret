use crate::abi::FretBytes;

use super::types::*;

include!(concat!(env!("OUT_DIR"), "/packet_entries.rs"));

const SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/packet.spv"));

#[repr(align(4))]
struct AlignedSpirv([u8; SPIRV.len()]);

static ALIGNED_SPIRV: AlignedSpirv =
    AlignedSpirv(*include_bytes!(concat!(env!("OUT_DIR"), "/packet.spv")));

/// Returns a process-lifetime shader module, or an empty module for an unknown format.
#[unsafe(no_mangle)]
pub extern "C" fn fret_render_shader_module(format: u32) -> FretShaderModule {
    let (code, vertex, fragment) = match format {
        FRET_SHADER_HLSL => (
            include_bytes!(concat!(env!("OUT_DIR"), "/packet.hlsl")).as_slice(),
            HLSL_VERTEX,
            HLSL_FRAGMENT,
        ),
        FRET_SHADER_SPIRV => (ALIGNED_SPIRV.0.as_slice(), SPIRV_VERTEX, SPIRV_FRAGMENT),
        FRET_SHADER_MSL => (
            include_bytes!(concat!(env!("OUT_DIR"), "/packet.metal")).as_slice(),
            MSL_VERTEX,
            MSL_FRAGMENT,
        ),
        _ => return FretShaderModule::default(),
    };
    FretShaderModule {
        code: FretBytes::of(code),
        vertex_entry: FretBytes::of(&vertex[..vertex.len() - 1]),
        fragment_entry: FretBytes::of(&fragment[..fragment.len() - 1]),
    }
}
