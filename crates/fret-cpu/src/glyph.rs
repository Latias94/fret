//! Bounded CPU raster cache for text and vector icons.

mod mask;

use std::fmt;

use fret_render::{
    Affine2d, FontResolver, FontScope, FontSource, GlyphKey, Icon, IconId, PixelSnap,
    PositionedGlyph, Rect,
    raster::{
        GlyphRaster, GlyphVariant, IconRasterSize, IconRasterizer, MAX_MASK_EXTENT, fit_image,
        glyph_image_bounds, glyph_render, premultiply_color_image,
    },
};
use rustc_hash::FxHashMap;
use swash::{
    FontRef,
    scale::{
        ScaleContext,
        image::{Content, Image},
    },
    zeno::{Angle, Transform, Vector},
};

pub(crate) use mask::PlacedMask;

const DEFAULT_MAX_BYTES: usize = 8 * 1024 * 1024;
const ENTRY_OVERHEAD: usize = size_of::<(MaskKey, Entry)>() + 2 * size_of::<usize>();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GlyphError {
    MissingFont(u32),
    InvalidFont(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum MaskKey {
    Text(FontScope, GlyphVariant),
    Icon(IconId, [u32; 2]),
}

struct Entry {
    mask: Option<PlacedMask>,
    older: Option<MaskKey>,
    newer: Option<MaskKey>,
}

impl Entry {
    fn bytes(mask: Option<&PlacedMask>) -> usize {
        ENTRY_OVERHEAD + mask.map_or(0, PlacedMask::sample_bytes)
    }
}

/// Byte-budgeted LRU cache of immutable glyph and icon raster masks.
///
/// The default budget is 8 MiB. A frame can retain a shared reference to a mask
/// after eviction, so prepared draws remain valid even with a very small budget.
pub struct CpuGlyphCache {
    entries: FxHashMap<MaskKey, Entry>,
    oldest: Option<MaskKey>,
    newest: Option<MaskKey>,
    max_bytes: usize,
    resident_bytes: usize,
    scaler: ScaleContext,
    scaler_scope: Option<FontScope>,
    scaler_epoch: u64,
    icon_rasterizer: IconRasterizer,
    scratch: Image,
}

impl fmt::Debug for CpuGlyphCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CpuGlyphCache")
            .field("entries", &self.entries.len())
            .field("max_bytes", &self.max_bytes)
            .field("resident_bytes", &self.resident_bytes)
            .finish_non_exhaustive()
    }
}

impl Default for CpuGlyphCache {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_BYTES)
    }
}

impl CpuGlyphCache {
    /// Creates a cache with a resident byte budget. A zero budget disables caching.
    pub fn new(max_bytes: usize) -> Self {
        Self {
            entries: FxHashMap::default(),
            oldest: None,
            newest: None,
            max_bytes,
            resident_bytes: 0,
            scaler: ScaleContext::new(),
            scaler_scope: None,
            scaler_epoch: 0,
            icon_rasterizer: IconRasterizer::default(),
            scratch: Image::new(),
        }
    }

    /// Changes the budget and immediately evicts the least recently used entries as needed.
    pub fn set_max_bytes(&mut self, max_bytes: usize) {
        if max_bytes < self.max_bytes {
            self.trim_to(max_bytes);
            self.entries.shrink_to_fit();
        }
        self.max_bytes = max_bytes;
    }

    /// Sample bytes plus a fixed per-entry charge, including entries for empty masks.
    /// Reusable raster scratch and masks held only by prepared frames are outside this budget.
    pub fn resident_bytes(&self) -> usize {
        self.resident_bytes
    }

    /// Drops cached masks and forgets cached font identities.
    pub fn clear(&mut self) {
        self.entries = FxHashMap::default();
        self.oldest = None;
        self.newest = None;
        self.resident_bytes = 0;
        self.scaler = ScaleContext::new();
        self.scaler_scope = None;
        self.scaler_epoch = 0;
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "The renderer supplies one glyph and its draw state"
    )]
    pub(crate) fn glyph(
        &mut self,
        scope: FontScope,
        glyph: PositionedGlyph,
        offset: [f32; 2],
        stroke_width: f32,
        transform: Affine2d,
        scale: f32,
        fonts: &dyn FontResolver,
    ) -> Result<Option<PlacedMask>, GlyphError> {
        let glyph = PositionedGlyph {
            x: glyph.x + offset[0],
            y: glyph.y + offset[1],
            ..glyph
        };
        let Some(placement) = GlyphRaster::screen(scale, transform)
            .and_then(|raster| raster.placement(glyph, stroke_width))
        else {
            return Ok(None);
        };
        let key = MaskKey::Text(scope, placement.variant);
        let mask = if let Some(mask) = self.cached(key) {
            mask
        } else {
            let font_id = placement.variant.glyph.font_id;
            let source = fonts
                .resolve_font(font_id)
                .ok_or(GlyphError::MissingFont(font_id))?;
            let mask = self.rasterize_glyph(scope, placement.variant, source)?;
            self.store(key, mask.clone());
            mask
        };
        Ok(mask.and_then(|mask| {
            let bounds = placement.bounds(mask.bounds);
            mask.placed(bounds)
        }))
    }

    pub(crate) fn icon(
        &mut self,
        icon: &Icon,
        bounds: Rect,
        transform: Affine2d,
        scale: f32,
    ) -> Option<PlacedMask> {
        let bounds = icon.fit_rect(bounds);
        let (bounds, density) = if let Some(snap) = PixelSnap::new(scale, transform) {
            (snap.rect(bounds), snap.density())
        } else {
            let raster = GlyphRaster::screen(scale, transform)?;
            (bounds, [scale * raster.zoom; 2])
        };
        let size = IconRasterSize::new(icon, bounds, density, MAX_MASK_EXTENT)?;
        let key = MaskKey::Icon(icon.id(), size.pixels());
        let mask = if let Some(mask) = self.cached(key) {
            mask
        } else {
            let mask = self
                .icon_rasterizer
                .render(icon, size, &mut self.scratch)
                .then(|| PlacedMask::from_image(&self.scratch, Rect::default()));
            self.store(key, mask.clone());
            mask
        }?;
        mask.placed(size.paint_bounds(bounds))
    }

    fn rasterize_glyph(
        &mut self,
        scope: FontScope,
        variant: GlyphVariant,
        source: FontSource<'_>,
    ) -> Result<Option<PlacedMask>, GlyphError> {
        let GlyphKey {
            font_id,
            glyph_id,
            size_px_q4,
        } = variant.glyph;
        let face = FontRef::from_index(source.data, source.index as usize)
            .ok_or(GlyphError::InvalidFont(font_id))?;
        if self.scaler_scope != Some(scope) {
            self.scaler_scope = Some(scope);
            self.scaler_epoch = self.scaler_epoch.wrapping_add(1);
            if self.scaler_epoch == 0 {
                self.scaler = ScaleContext::new();
            }
        }
        // The font ID also distinguishes variation coordinates and synthetic styles.
        let mut scaler = self
            .scaler
            .builder_with_id(face, [self.scaler_epoch, u64::from(font_id)])
            .size(f32::from(size_px_q4) / 16.0)
            .hint(variant.hint_mode)
            .normalized_coords(source.normalized_coords.iter())
            .build();
        let skew = source
            .skew_degrees
            .map(|skew| Transform::skew(Angle::from_degrees(skew), Angle::ZERO));
        let bold = if source.embolden {
            f32::from(size_px_q4) / 512.0
        } else {
            0.0
        };
        let x = f32::from(variant.subpixel_x) * 0.25;
        self.scratch.clear();
        let rendered = glyph_render(f32::from(variant.stroke_q4) / 16.0)
            .transform(skew)
            .offset(Vector::new(x, 0.0))
            .embolden(bold)
            .render_into(&mut scaler, glyph_id, &mut self.scratch);
        let p = self.scratch.placement;
        if !rendered || p.width == 0 || p.height == 0 {
            return Ok(None);
        }
        let bounds = glyph_image_bounds(&self.scratch, x, 1.0);
        fit_image(&mut self.scratch, MAX_MASK_EXTENT);
        if self.scratch.content == Content::Color {
            premultiply_color_image(&mut self.scratch);
        }
        Ok(Some(PlacedMask::from_image(&self.scratch, bounds)))
    }

    fn cached(&mut self, key: MaskKey) -> Option<Option<PlacedMask>> {
        let entry = self.entries.get(&key)?;
        let mask = entry.mask.clone();
        if entry.newer.is_some() {
            let (older, newer) = (entry.older, entry.newer);
            self.unlink(older, newer);
            let older = self.append_newest(key);
            let entry = self
                .entries
                .get_mut(&key)
                .expect("linked raster cache entry");
            entry.older = older;
            entry.newer = None;
        }
        Some(mask)
    }

    fn store(&mut self, key: MaskKey, mask: Option<PlacedMask>) {
        let bytes = Entry::bytes(mask.as_ref());
        let Some(remaining) = self.max_bytes.checked_sub(bytes) else {
            return;
        };
        self.trim_to(remaining);
        let older = self.append_newest(key);
        self.entries.insert(
            key,
            Entry {
                mask,
                older,
                newer: None,
            },
        );
        self.resident_bytes += bytes;
    }

    fn trim_to(&mut self, bytes: usize) {
        while self.resident_bytes > bytes {
            let key = self.oldest.expect("resident raster cache entry");
            let entry = self
                .entries
                .remove(&key)
                .expect("linked raster cache entry");
            self.unlink(entry.older, entry.newer);
            self.resident_bytes -= Entry::bytes(entry.mask.as_ref());
        }
    }

    fn append_newest(&mut self, key: MaskKey) -> Option<MaskKey> {
        let older = self.newest.replace(key);
        if let Some(older) = older {
            self.entries
                .get_mut(&older)
                .expect("linked raster cache entry")
                .newer = Some(key);
        } else {
            self.oldest = Some(key);
        }
        older
    }

    fn unlink(&mut self, older: Option<MaskKey>, newer: Option<MaskKey>) {
        if let Some(older) = older {
            self.entries
                .get_mut(&older)
                .expect("linked raster cache entry")
                .newer = newer;
        } else {
            self.oldest = newer;
        }
        if let Some(newer) = newer {
            self.entries
                .get_mut(&newer)
                .expect("linked raster cache entry")
                .older = older;
        } else {
            self.newest = older;
        }
    }
}

#[cfg(test)]
mod tests;
