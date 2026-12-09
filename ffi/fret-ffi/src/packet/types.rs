use crate::abi::{FRET_ERR_CAPACITY, FretBytes, FretResult};

pub const FRET_PASS_GRAPHICS: u32 = 1;
pub const FRET_PASS_COPY_RECT: u32 = 2;

pub const FRET_LOAD: u32 = 0;
pub const FRET_CLEAR_TRANSPARENT: u32 = 1;

pub const FRET_RESOURCE_NONE: u32 = 0;
pub const FRET_RESOURCE_TARGET: u32 = 1;
pub const FRET_RESOURCE_TRANSIENT: u32 = 2;
pub const FRET_RESOURCE_ATLAS: u32 = 3;
pub const FRET_RESOURCE_EXTERNAL_TEXTURE: u32 = 4;

pub const FRET_FORMAT_TARGET: u32 = 0;
pub const FRET_FORMAT_R8_UNORM: u32 = 1;
pub const FRET_FORMAT_RGBA8_UNORM_SRGB: u32 = 2;
pub const FRET_FORMAT_RGBA16_FLOAT: u32 = 3;

pub const FRET_USAGE_ATTACHMENT: u32 = 1 << 0;
pub const FRET_USAGE_SAMPLED: u32 = 1 << 1;
pub const FRET_USAGE_COPY_SRC: u32 = 1 << 2;
pub const FRET_USAGE_COPY_DST: u32 = 1 << 3;

pub const FRET_ATLAS_PRIVATE: u32 = 1 << 0;

pub const FRET_CMD_DRAW: u32 = 1;
pub const FRET_CMD_DRAW_REPLACE: u32 = 2;
pub const FRET_CMD_HOST_RENDER_SLOT: u32 = 3;
pub const FRET_CMD_CUSTOM_MATERIAL: u32 = 4;

pub const FRET_INSTANCE_QUAD: u32 = 1;
pub const FRET_INSTANCE_SPRITE: u32 = 2;
pub const FRET_INSTANCE_EXTERNAL_TEXTURE: u32 = 3;
pub const FRET_INSTANCE_MASK: u32 = 4;
pub const FRET_INSTANCE_COLOR_GLYPH: u32 = 5;
pub const FRET_INSTANCE_COLOR_GLYPH_TINT: u32 = 6;
pub const FRET_INSTANCE_LAYER: u32 = 7;
pub const FRET_INSTANCE_BLUR: u32 = 8;
pub const FRET_INSTANCE_BACKDROP: u32 = 9;
pub const FRET_INSTANCE_HOST_RENDER_SLOT: u32 = 10;
pub const FRET_INSTANCE_CUSTOM_MATERIAL: u32 = 11;

pub const FRET_TEXTURE_ALPHA_PREMULTIPLIED: u32 = 0;
pub const FRET_TEXTURE_ALPHA_STRAIGHT: u32 = 1;
pub const FRET_TEXTURE_ALPHA_OPAQUE: u32 = 2;

pub const FRET_SHADER_HLSL: u32 = 1;
pub const FRET_SHADER_SPIRV: u32 = 2;
pub const FRET_SHADER_MSL: u32 = 3;

pub const FRET_INSTANCE_WORDS: u32 = 8;
pub const FRET_INSTANCE_STRIDE: u32 = 16 * FRET_INSTANCE_WORDS;
pub const FRET_NO_AUX: u32 = u32::MAX;

/// Half-open range of array elements or bytes, as specified by the owning field.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FretRange32 {
    pub start: u32,
    pub count: u32,
}

impl FretRange32 {
    pub(super) fn new(start: usize, count: usize) -> FretResult<Self> {
        let start = u32::try_from(start).map_err(|_| FRET_ERR_CAPACITY)?;
        let count = u32::try_from(count).map_err(|_| FRET_ERR_CAPACITY)?;
        start.checked_add(count).ok_or(FRET_ERR_CAPACITY)?;
        Ok(Self { start, count })
    }
}

/// Resource namespaces keep host texture IDs independent of packet-local IDs.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FretResourceRef {
    pub kind: u32,
    pub id: u32,
}

impl FretResourceRef {
    pub(super) const NONE: Self = Self {
        kind: FRET_RESOURCE_NONE,
        id: 0,
    };
    pub(super) const TARGET: Self = Self {
        kind: FRET_RESOURCE_TARGET,
        id: 0,
    };
}

/// Buffer-to-texture upload of a complete shelf. Execute uploads before pass zero.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FretAtlasOp {
    pub page: u32,
    pub format: u32,
    pub flags: u32,
    pub row_pitch: u32,
    pub page_extent: [u32; 2],
    pub origin: [u32; 2],
    pub extent: [u32; 2],
    pub staging: FretRange32,
}

/// Transient texture placement and inclusive first and last use in `passes`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FretTransientDesc {
    pub format: u32,
    pub usage: u32,
    pub origin: [u32; 2],
    pub extent: [u32; 2],
    pub first_pass_idx: u32,
    pub last_pass_idx: u32,
}

/// An ordered graphics pass or an explicit, out-of-pass texture copy.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FretPassDesc {
    pub kind: u32,
    pub load: u32,
    /// Color attachment for graphics or destination for a copy.
    pub target: FretResourceRef,
    pub commands: FretRange32,
    pub copy_source: FretResourceRef,
    pub copy_source_origin: [u32; 2],
    pub copy_target_origin: [u32; 2],
    pub copy_extent: [u32; 2],
}

/// One ordered graphics command. Custom-material payload offsets are CPU byte ranges.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FretRenderCmd {
    pub kind: u32,
    pub vertex_count: u32,
    /// Material or host slot ID, depending on `kind`.
    pub id: u32,
    pub reserved: u32,
    pub source: FretResourceRef,
    pub secondary_source: FretResourceRef,
    pub instances: FretRange32,
    pub payload: FretRange32,
    /// Conservative `[x, y, width, height]` in packet target pixels.
    pub scissor: [u32; 4],
}

/// The fixed portion of the GPU storage buffer, one record per instance.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FretGpuInstance {
    pub bounds: [f32; 4],
    pub color: [f32; 4],
    pub uv: [f32; 4],
    pub radii: [f32; 4],
    pub transform_x: [f32; 4],
    pub transform_y: [f32; 4],
    pub params: [f32; 4],
    /// Instance kind, clip word index, paint word index, and per-kind flags.
    pub refs: [u32; 4],
}

pub(super) type Word = [u32; 4];

impl FretGpuInstance {
    pub(super) fn words(self) -> [Word; FRET_INSTANCE_WORDS as usize] {
        [
            self.bounds.map(f32::to_bits),
            self.color.map(f32::to_bits),
            self.uv.map(f32::to_bits),
            self.radii.map(f32::to_bits),
            self.transform_x.map(f32::to_bits),
            self.transform_y.map(f32::to_bits),
            self.params.map(f32::to_bits),
            self.refs,
        ]
    }
}

/// Per-draw uniform for the bundled shaders. Native draws start at instance zero.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FretShaderGlobals {
    pub target_origin: [f32; 2],
    pub inv_target_extent: [f32; 2],
    pub scale: f32,
    pub first_instance: u32,
    pub auxiliary_base_word: u32,
    pub texture_alpha_mode: u32,
}

/// Frame-local rendering data. All pointers are borrowed until the producer's next mutation.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretRenderPacket {
    pub atlas_ops: *const FretAtlasOp,
    pub atlas_op_count: usize,
    pub transients: *const FretTransientDesc,
    pub transient_count: usize,
    pub passes: *const FretPassDesc,
    pub pass_count: usize,
    pub instance_ssbo: FretBytes,
    pub commands: *const FretRenderCmd,
    pub command_count: usize,
    pub atlas_staging: FretBytes,
    pub material_payloads: FretBytes,
    /// Byte range of GPU paint and clip records within `instance_ssbo`.
    pub auxiliary: FretRange32,
    pub target_extent: [u32; 2],
    pub scale: f32,
    pub reserved: u32,
}

/// Process-lifetime module and nul-terminated entry-point names.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretShaderModule {
    pub code: FretBytes,
    pub vertex_entry: FretBytes,
    pub fragment_entry: FretBytes,
}

const _: () = {
    assert!(size_of::<FretGpuInstance>() == FRET_INSTANCE_STRIDE as usize);
    assert!(size_of::<FretShaderGlobals>() == 32);
};
