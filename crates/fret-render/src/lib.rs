//! Backend-neutral rendering contracts for Fret.
//!
//! `fret-render` carries zero `wgpu`, `winit`, or OS dependencies.
//! All commands use surface-local logical coordinates (`+x` right, `+y` down).

mod batching;
pub mod draw_list;
mod font;
mod icon;
mod quad_shader;
pub mod surface;
pub mod types;
mod visual;

pub use batching::{BatchBreakCounts, BatchBreakReason};
pub use draw_list::{
    ClipShape, DrawCmd, DrawList, DrawListCacheKey, FontScope, GlyphRunSource, MaterialPayload,
    QuadDecorationId, QuadPaint, QuadPaintId, TexturePaint, TexturePaintId, TransformId,
    next_font_namespace,
};
pub use font::{FontResolver, FontSource, font_resolver};
pub use icon::{Icon, IconId, IconPath, IconStyle};
pub use quad_shader::{FRAME_SHADER_PRELUDE, QUAD_SHADER_PRELUDE};
pub use surface::UiSurface;
pub use types::{
    Affine2d, AlphaMode, BorderWidths, Color, ColorTransfer, Corners, GlyphKey, MaterialId,
    NineSliceInsets, PositionedGlyph, Rect, TextureId, UvRect,
};

pub use visual::{BlendMode, BorderStyle, Isolation, LinearGradient, QuadDecoration};
