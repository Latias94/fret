//! Backend-neutral rendering contracts for Fret.
//!
//! `fret-render` carries zero `wgpu`, `winit`, or OS dependencies.
//! All commands use surface-local logical coordinates (`+x` right, `+y` down).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod batching;
#[doc(hidden)]
pub mod capacity;
mod clip;
mod color_matrix;
pub mod damage;
pub mod draw_list;
mod font;
pub mod glyph;
mod homography;
mod icon;
mod oklab;
mod paint_payload;
mod quad_shader;
#[cfg(feature = "raster")]
pub mod raster;
mod sprite;
pub mod surface;
pub mod types;
mod visual;

pub use batching::{BatchBreakCounts, BatchBreakReason};
pub use clip::{
    ClipBox, ClipContour, ClipPolygon, ClipShape, MAX_CLIP_POLYGON_VERTICES, PixelSnap,
};
pub use color_matrix::ColorMatrix;
pub use damage::{DamageHistory, DamageRegion};
pub use draw_list::{
    BgImagePaint, ClipPolygonId, ColorMatrixId, DrawCmd, DrawList, DrawListCacheKey, FontScope,
    GlyphModulation, GlyphRunSource, MaterialPayload, QuadDecorationId, QuadPaint, QuadPaintId,
    SnapMode, TexturePaint, TexturePaintId, TransformId, next_font_namespace,
};
pub use font::{FontResolver, FontSource, font_resolver};
pub use homography::Homography2d;
pub use icon::{Icon, IconId, IconPath, IconStyle, StrokeLineCap, StrokeLineJoin};
pub use oklab::{linear_srgb_to_oklab, oklab_to_linear_srgb};
pub use paint_payload::{
    BgImagePayloadIndex, BgImageRomTemplate, GpuBgImagePayload, GpuGradientPayload,
    GradientPayloadIndex, GradientRomTemplate, PaintInkRef, PaintPayloadBuffer,
    PaintPayloadCacheKey, PaintTemplateId, PaintThemeContextId, clamp_nine_slice_insets,
    premultiply_linear_rgba,
};
pub use quad_shader::{
    FRAME_SHADER_PRELUDE, QUAD_SHADER_PRELUDE, ShaderComposeError, ShaderComposer,
    ShaderFeatureFlags, ShaderModuleSource,
};
pub use sprite::{
    AlphaHitMask, AxisStretchMode, NineSliceStyle, SpriteRadialFill, map_bg_image_local_to_uv,
    map_sprite_local_to_uv,
};
pub use surface::{SurfaceMapping, UiSurface};
pub use types::{
    Affine2d, AlphaMode, BorderColors, BorderWidths, Color, ColorTransfer, Corners, GlyphKey,
    MaterialId, NineSliceInsets, PositionedGlyph, Rect, TextureFit, TextureId, TextureSampling,
    UvRect,
};

pub use visual::{
    BackgroundClip, BlendMode, BorderStyle, BoxShadow, Gradient, GradientColorSpace, GradientStop,
    GradientView, Isolation, MAX_BOX_SHADOWS, MAX_GRADIENT_STOPS, QuadDecoration,
    QuadDecorationView, ResolvedShadow,
};
