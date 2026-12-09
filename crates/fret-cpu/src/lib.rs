//! A hostless software rasterizer for [`fret_render::DrawList`].
//!
//! Repaint logical damage into caller-owned straight-alpha sRGB pixels. The
//! renderer replays each damaged area from its clear color in linear light.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod blur;
mod geometry;
mod glyph;
mod pixel;
mod quad;
mod raster;
mod scene;
mod texture;

use std::fmt;

use fret_render::{
    Color, ColorTransfer, DamageRegion, DrawList, FontResolver, MaterialId, Rect, TextureId,
    glyph::{DEFAULT_GLYPH_DISPLAY_TRANSFER, GammaParams},
};
use rustc_hash::FxHashMap;

pub use glyph::CpuGlyphCache;
pub use texture::{CpuSampler, CpuTexture, CpuTextureAddress, CpuTextureFilter};

use geometry::PixelRect;
use raster::{Band, Frame, Scratch};
use scene::{Scene, Setup, backdrop_halo};

/// Channel order of a straight-alpha, sRGB software target.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CpuPixelFormat {
    /// Red, green, blue, and alpha bytes in that order.
    #[default]
    Rgba8Srgb,
    /// Blue, green, red, and alpha bytes in that order.
    Bgra8Srgb,
}

/// The writable image, with straight alpha and any row padding owned by the caller.
#[derive(Debug)]
pub struct CpuTarget<'a> {
    /// Writable pixel bytes in top-to-bottom row order.
    pub pixels: &'a mut [u8],
    /// Width in physical pixels.
    pub width: u32,
    /// Height in physical pixels.
    pub height: u32,
    /// Distance in bytes between the starts of consecutive rows.
    pub stride: usize,
    /// Channel order of each four-byte pixel.
    pub format: CpuPixelFormat,
    /// Physical pixels per draw-list coordinate unit. Must be finite and positive.
    pub scale_factor: f32,
}

/// How the software renderer handles backdrop blur commands.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[non_exhaustive]
pub enum BackdropPolicy {
    /// Filters earlier draws in paint order with a separable box kernel in linear light.
    #[default]
    Blur,
    /// Composites a tint over the blur's clipped footprint and honors its opacity.
    TintedFallback {
        /// Straight linear tint color.
        tint: Color,
    },
}

/// CPU implementation of a material's per-pixel color. Samples may run on native worker
/// threads and can be repeated for the same pixel when reconstructing a backdrop.
pub trait CpuMaterialHook: Send + Sync {
    /// Reports whether the hook can shade draws for this material ID.
    fn supports(&self, material: MaterialId) -> bool;

    /// Returns a straight linear RGBA color for a covered pixel.
    fn sample(&self, sample: CpuMaterialSample<'_>) -> Color;
}

/// Per-pixel context passed to [`CpuMaterialHook::sample`].
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct CpuMaterialSample<'a> {
    /// Material selected by the draw command.
    pub material: MaterialId,
    /// Draw bounds in the command's local logical coordinate space.
    pub bounds: Rect,
    /// Sample center in the command's local logical coordinate space.
    pub point: [f32; 2],
    /// Material bytes borrowed from the draw list.
    pub payload: &'a [u8],
    /// Vertex count carried by the original draw command.
    pub vertex_count: u32,
}

/// Counts for one render call. An empty region produces zero counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CpuFrameStats {
    /// Unique destination pixels written. Backdrop reads and scratch writes are excluded.
    pub pixels_touched: usize,
    /// Draws intersecting the replay region, counted once even with multiple damage tiles.
    pub commands_drawn: usize,
    /// Render slots skipped during software replay.
    pub unsupported_slots: usize,
    /// Material draws skipped because the software backend could not shade them.
    pub unsupported_materials: usize,
    /// Transform scopes skipped because they could not be replayed as 2D affine transforms.
    pub unsupported_transforms: usize,
    /// Commands skipped because the software backend could not replay them.
    pub unsupported_commands: usize,
    /// Texture draws skipped because their IDs had no registered pixels.
    pub missing_textures: usize,
    /// Glyphs skipped because their masks could not be resolved.
    pub missing_glyphs: usize,
}

/// Failures validating a software target, texture, or draw list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CpuRenderError {
    /// The target dimensions, scale, stride, or pixel buffer are invalid.
    InvalidTarget,
    /// The texture dimensions or byte length are invalid.
    InvalidTexture,
    /// Draw scopes are unbalanced or frame-local references are invalid.
    InvalidDrawList,
}

impl fmt::Display for CpuRenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidTarget => "invalid CPU target dimensions, scale, stride, or buffer length",
            Self::InvalidTexture => "invalid CPU texture dimensions or byte length",
            Self::InvalidDrawList => "unbalanced draw scopes or invalid draw-list references",
        })
    }
}

impl std::error::Error for CpuRenderError {}

/// CPU textures and glyphs can be shared across targets by reusing one renderer.
/// Scratch capacity grows on demand and is reused on subsequent frames.
pub struct CpuUiRenderer {
    glyphs: CpuGlyphCache,
    private_glyphs: Option<Box<CpuGlyphCache>>,
    textures: FxHashMap<TextureId, CpuTexture>,
    scene: Scene,
    scratch: Scratch,
    #[cfg(not(target_arch = "wasm32"))]
    band_scratch: Vec<Scratch>,
    threads: usize,
    backdrop: BackdropPolicy,
    clear: Color,
    glyph_presentation: (GammaParams, ColorTransfer),
    material: Option<Box<dyn CpuMaterialHook>>,
}

impl fmt::Debug for CpuUiRenderer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CpuUiRenderer")
            .field("textures", &self.textures.len())
            .field("glyph_bytes", &self.glyphs.resident_bytes())
            .field("threads", &self.threads)
            .field("backdrop", &self.backdrop)
            .field("clear", &self.clear)
            .finish_non_exhaustive()
    }
}

impl Default for CpuUiRenderer {
    fn default() -> Self {
        Self {
            glyphs: CpuGlyphCache::default(),
            private_glyphs: None,
            textures: FxHashMap::default(),
            scene: Scene::default(),
            scratch: Scratch::default(),
            #[cfg(not(target_arch = "wasm32"))]
            band_scratch: Vec::new(),
            threads: 1,
            backdrop: BackdropPolicy::Blur,
            clear: Color::TRANSPARENT,
            glyph_presentation: (
                GammaParams::platform_default(),
                DEFAULT_GLYPH_DISPLAY_TRANSFER,
            ),
            material: None,
        }
    }
}

impl CpuUiRenderer {
    /// Creates a renderer with a transparent clear color and the default glyph cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Caps native worker threads for large redraws. Small redraws, and all WebAssembly
    /// redraws, use the calling thread. The default is one thread.
    pub fn set_threads(&mut self, threads: usize) {
        self.threads = threads.max(1);
    }

    /// Selects a backdrop policy for future renders. Invalidate affected buffers after a change.
    pub fn set_backdrop_policy(&mut self, policy: BackdropPolicy) {
        self.backdrop = policy;
    }

    /// Changes the starting color for damaged pixels. Invalidate buffers after a change.
    pub fn set_clear_color(&mut self, color: Color) {
        self.clear = color;
    }

    /// Tunes grayscale text presentation. Invalidate affected buffers after a change.
    pub fn set_glyph_presentation(&mut self, gamma: GammaParams, transfer: ColorTransfer) {
        if gamma.is_valid() {
            self.glyph_presentation = (gamma, transfer);
        }
    }

    /// Installs a software material hook, or clears it with `None`.
    pub fn set_material_hook(&mut self, hook: Option<Box<dyn CpuMaterialHook>>) {
        self.material = hook;
    }

    /// Configures the shared public cache. Secret text uses a separate 256 KiB cache.
    pub fn glyph_cache_mut(&mut self) -> &mut CpuGlyphCache {
        &mut self.glyphs
    }

    /// Registers pixels for an ID and returns the previous texture, if any.
    pub fn register_texture(&mut self, id: TextureId, texture: CpuTexture) -> Option<CpuTexture> {
        self.textures.insert(id, texture)
    }

    /// Removes and returns the texture registered for an ID, if present.
    pub fn unregister_texture(&mut self, id: TextureId) -> Option<CpuTexture> {
        self.textures.remove(&id)
    }

    /// Repaints the supplied logical damage. Use `FULL` on new buffers or after changing
    /// rendering resources and options, or invalidate their affected bounds explicitly.
    ///
    /// Only the outward-rounded union of damage is written. The caller retains the rest
    /// of the image and tracks buffer age when rotating through multiple targets.
    ///
    /// # Errors
    ///
    /// Returns [`CpuRenderError`] if the target or the draw list fails validation.
    pub fn render(
        &mut self,
        list: &DrawList,
        target: CpuTarget<'_>,
        damage: DamageRegion,
        fonts: &dyn FontResolver,
    ) -> Result<CpuFrameStats, CpuRenderError> {
        let extent = validate_target(&target)?;
        let scale = target.scale_factor;
        let mut dirty = [PixelRect::default(); DamageRegion::MAX_RECTS];
        let count = if damage.is_full() {
            dirty[0] = extent;
            usize::from(!extent.is_empty())
        } else {
            let mut count = 0;
            for rect in damage.iter() {
                let pixels = PixelRect::cover(rect, extent, scale, 0.0);
                if !pixels.is_empty() {
                    dirty[count] = pixels;
                    count += 1;
                }
            }
            count
        };
        let dirty = &dirty[..count];
        if dirty.is_empty() {
            return Ok(CpuFrameStats::default());
        }
        let halo = if self.backdrop == BackdropPolicy::Blur {
            backdrop_halo(list, scale, extent)
        } else {
            0
        };
        let material = self.material.as_deref();
        let stats = self.scene.prepare(
            &Setup {
                list,
                fonts,
                textures: &self.textures,
                material,
                dirty,
                halo,
                extent,
                scale,
                backdrop: self.backdrop,
            },
            (&mut self.glyphs, &mut self.private_glyphs),
        );
        let result = stats.map(|mut stats| {
            let frame = Frame {
                list,
                scene: &self.scene,
                textures: &self.textures,
                material,
                backdrop: self.backdrop,
                clear: pixel::premultiply(self.clear),
                glyph_presentation: self.glyph_presentation,
                extent,
                scale,
                halo,
            };
            let band = Band {
                pixels: target.pixels,
                y0: 0,
                y1: extent.y1,
                stride: target.stride,
                format: target.format,
            };
            #[cfg(not(target_arch = "wasm32"))]
            let touched = native_bands(
                &frame,
                &mut self.scratch,
                &mut self.band_scratch,
                band,
                dirty,
                self.threads,
            );
            #[cfg(target_arch = "wasm32")]
            let touched = frame.render_band(&mut self.scratch, band, dirty);
            stats.pixels_touched = touched;
            stats
        });
        // Release frame pins even after a malformed command aborts preparation.
        self.scene.masks.clear();
        result
    }
}

fn validate_target(target: &CpuTarget<'_>) -> Result<PixelRect, CpuRenderError> {
    let [width, height] = [target.width as usize, target.height as usize];
    let row = width.checked_mul(4).ok_or(CpuRenderError::InvalidTarget)?;
    if !target.scale_factor.is_finite() || target.scale_factor <= 0.0 || target.stride < row {
        return Err(CpuRenderError::InvalidTarget);
    }
    if width != 0 && height != 0 {
        let required = (height - 1)
            .checked_mul(target.stride)
            .and_then(|n| n.checked_add(row));
        if required.is_none_or(|n| n > target.pixels.len()) {
            return Err(CpuRenderError::InvalidTarget);
        }
    }
    Ok(PixelRect::new(width, height))
}

#[cfg(not(target_arch = "wasm32"))]
fn native_bands(
    frame: &Frame<'_>,
    scratch: &mut Scratch,
    workers: &mut Vec<Scratch>,
    band: Band<'_>,
    dirty: &[PixelRect],
    requested: usize,
) -> usize {
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PIXELS_PER_BAND: usize = 65_536;
    let count = requested.min(
        dirty
            .iter()
            .map(|r| r.area())
            .fold(0_usize, usize::saturating_add)
            / PIXELS_PER_BAND,
    );
    if count < 2 {
        return frame.render_band(scratch, band, dirty);
    }
    let count = count.min(std::thread::available_parallelism().map_or(1, usize::from));
    let region = dirty
        .iter()
        .copied()
        .fold(PixelRect::default(), PixelRect::union);
    let rows = region.height().div_ceil(count);
    let count = region.height().div_ceil(rows);
    if count < 2 {
        return frame.render_band(scratch, band, dirty);
    }
    if workers.len() < count - 1 {
        workers.resize_with(count - 1, Scratch::default);
    }
    let Band {
        pixels,
        stride,
        format,
        ..
    } = band;
    let mut remaining = &mut pixels[region.y0 * stride..];
    let touched = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let mut y = region.y0;
        for worker in &mut workers[..count - 1] {
            let (pixels, rest) = remaining.split_at_mut(rows * stride);
            remaining = rest;
            let band = Band {
                pixels,
                y0: y,
                y1: y + rows,
                stride,
                format,
            };
            let touched = &touched;
            scope.spawn(move || {
                let count = frame.render_band(worker, band, dirty);
                touched.fetch_add(count, Ordering::Relaxed);
            });
            y += rows;
        }
        let band = Band {
            pixels: remaining,
            y0: y,
            y1: region.y1,
            stride,
            format,
        };
        touched.fetch_add(frame.render_band(scratch, band, dirty), Ordering::Relaxed);
    });
    touched.into_inner()
}
