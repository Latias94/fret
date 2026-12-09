#ifndef FRET_RENDER_H_INCLUDED
#define FRET_RENDER_H_INCLUDED

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#ifndef FRET_BYTES_DEFINED
#define FRET_BYTES_DEFINED
typedef struct FretBytes {
    const uint8_t *data;
    size_t len;
} FretBytes;
#endif

#ifndef FRET_STATUS_DEFINED
#define FRET_STATUS_DEFINED
typedef uint32_t FretStatus;
#endif

enum {
    FRET_PASS_GRAPHICS = 1,
    FRET_PASS_COPY_RECT = 2,
    FRET_LOAD = 0,
    FRET_CLEAR_TRANSPARENT = 1,

    FRET_RESOURCE_NONE = 0,
    FRET_RESOURCE_TARGET = 1,
    FRET_RESOURCE_TRANSIENT = 2,
    FRET_RESOURCE_ATLAS = 3,
    FRET_RESOURCE_EXTERNAL_TEXTURE = 4,

    FRET_FORMAT_TARGET = 0,
    FRET_FORMAT_R8_UNORM = 1,
    FRET_FORMAT_RGBA8_UNORM_SRGB = 2,
    FRET_FORMAT_RGBA16_FLOAT = 3,

    FRET_USAGE_ATTACHMENT = 1u << 0,
    FRET_USAGE_SAMPLED = 1u << 1,
    FRET_USAGE_COPY_SRC = 1u << 2,
    FRET_USAGE_COPY_DST = 1u << 3,

    FRET_ATLAS_PRIVATE = 1u << 0,

    FRET_CMD_DRAW = 1,
    FRET_CMD_DRAW_REPLACE = 2,
    FRET_CMD_HOST_RENDER_SLOT = 3,
    FRET_CMD_CUSTOM_MATERIAL = 4,

    FRET_INSTANCE_QUAD = 1,
    FRET_INSTANCE_SPRITE = 2,
    FRET_INSTANCE_EXTERNAL_TEXTURE = 3,
    FRET_INSTANCE_MASK = 4,
    FRET_INSTANCE_COLOR_GLYPH = 5,
    FRET_INSTANCE_COLOR_GLYPH_TINT = 6,
    FRET_INSTANCE_LAYER = 7,
    FRET_INSTANCE_BLUR = 8,
    FRET_INSTANCE_BACKDROP = 9,
    FRET_INSTANCE_HOST_RENDER_SLOT = 10,
    FRET_INSTANCE_CUSTOM_MATERIAL = 11,

    FRET_TEXTURE_ALPHA_PREMULTIPLIED = 0,
    FRET_TEXTURE_ALPHA_STRAIGHT = 1,
    FRET_TEXTURE_ALPHA_OPAQUE = 2,

    FRET_SHADER_HLSL = 1,
    FRET_SHADER_SPIRV = 2,
    FRET_SHADER_MSL = 3,

    FRET_INSTANCE_WORDS = 8,
    FRET_INSTANCE_STRIDE = 16 * FRET_INSTANCE_WORDS
};

#define FRET_NO_AUX UINT32_MAX

typedef struct FretRange32 {
    uint32_t start;
    uint32_t count;
} FretRange32;

typedef struct FretResourceRef {
    uint32_t kind;
    uint32_t id;
} FretResourceRef;

/* Upload one complete shelf before pass zero. Coordinates and extents are texels.
 * Staging offsets are 512-byte aligned and row pitches are 256-byte aligned.
 * Allocate one single-mip texture per page ID using page_extent and format. */
typedef struct FretAtlasOp {
    uint32_t page;
    uint32_t format;
    uint32_t flags;
    uint32_t row_pitch;
    uint32_t page_extent[2];
    uint32_t origin[2];
    uint32_t extent[2];
    FretRange32 staging;
} FretAtlasOp;

/* IDs are zero-based indices in transients. Lifetimes are inclusive and cover
 * attachments, copies, and samples. origin maps into full-target pixels. */
typedef struct FretTransientDesc {
    uint32_t format;
    uint32_t usage;
    uint32_t origin[2];
    uint32_t extent[2];
    uint32_t first_pass_idx;
    uint32_t last_pass_idx;
} FretTransientDesc;

/* Graphics targets are stored on pass end. COPY_RECT runs outside graphics.
 * COPY_RECT origins are relative to their respective textures. FRET_FORMAT_TARGET
 * uses the caller color format. Root capture requires a copyable 1x attachment. */
typedef struct FretPassDesc {
    uint32_t kind;
    uint32_t load;
    FretResourceRef target;
    FretRange32 commands;
    FretResourceRef copy_source;
    uint32_t copy_source_origin[2];
    uint32_t copy_target_origin[2];
    uint32_t copy_extent[2];
} FretPassDesc;

/* Instances are element ranges. payload addresses bytes in material_payloads.
 * scissor is [x,y,width,height] in full-target pixels, intersected and rebased
 * for the current attachment. id is a host slot or custom material identifier. */
typedef struct FretRenderCmd {
    uint32_t kind;
    uint32_t vertex_count;
    uint32_t id;
    uint32_t reserved;
    FretResourceRef source;
    FretResourceRef secondary_source;
    FretRange32 instances;
    FretRange32 payload;
    uint32_t scissor[4];
} FretRenderCmd;

/* Native-endian GPU data in 16-byte words. bounds and affine rows are local
 * logical pixels. transform_x/y.w hold vertex padding. color is straight linear
 * RGBA. refs holds [instance_kind, clip_word, paint_word, flags]. Word references
 * are relative to auxiliary.start / 16, with FRET_NO_AUX as the sentinel. */
typedef struct FretGpuInstance {
    float bounds[4];
    float color[4];
    float uv[4];
    float radii[4];
    float transform_x[4];
    float transform_y[4];
    float params[4];
    uint32_t refs[4];
} FretGpuInstance;

/* Bind per draw. The native first vertex and first instance are both zero.
 * target_origin and inv_target_extent are physical pixels and reciprocal extent. */
typedef struct FretShaderGlobals {
    float target_origin[2];
    float inv_target_extent[2];
    float scale;
    uint32_t first_instance;
    uint32_t auxiliary_base_word;
    uint32_t texture_alpha_mode;
} FretShaderGlobals;

/* Successful fret_session_frame output. All ranges belong to one frame.
 * Borrowed memory expires on the session's next mutation or destruction.
 * Copy the CPU data needed by deferred recording before it expires, and keep
 * GPU resources alive through submission completion. An empty slice may be null.
 * The instance SSBO contains fixed records followed by the auxiliary byte range. */
typedef struct FretRenderPacket {
    const FretAtlasOp *atlas_ops;
    size_t atlas_op_count;
    const FretTransientDesc *transients;
    size_t transient_count;
    const FretPassDesc *passes;
    size_t pass_count;
    FretBytes instance_ssbo;
    const FretRenderCmd *commands;
    size_t command_count;
    FretBytes atlas_staging;
    FretBytes material_payloads;
    FretRange32 auxiliary;
    uint32_t target_extent[2];
    float scale;
    uint32_t reserved;
} FretRenderPacket;

/* Process-lifetime contents. Text code is length-delimited. Entry point names
 * have a trailing null excluded from len. SPIR-V is 4-byte aligned and little-endian.
 * Unsupported format IDs return an empty module. */
typedef struct FretShaderModule {
    FretBytes code;
    FretBytes vertex_entry;
    FretBytes fragment_entry;
} FretShaderModule;

FretShaderModule fret_render_shader_module(uint32_t format);

#ifdef __cplusplus
}
#endif

#endif
