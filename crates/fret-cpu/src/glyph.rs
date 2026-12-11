//! Bounded CPU raster cache for text and vector icons.

mod mask;

use std::fmt;

use fret_render::{
    Affine2d, FontResolver, FontScope, FontSource, Icon, IconId, PixelSnap, PositionedGlyph, Rect,
    SnapMode,
    raster::{
        GlyphRaster, GlyphRasterizer, GlyphVariant, IconRasterSize, IconRasterizer,
        MAX_MASK_EXTENT, RasterImage, fit_image,
    },
};
use rustc_hash::FxHashMap;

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
    rasterizer: GlyphRasterizer,
    icon_rasterizer: IconRasterizer,
    scratch: RasterImage,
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
            rasterizer: GlyphRasterizer::default(),
            icon_rasterizer: IconRasterizer::default(),
            scratch: RasterImage::new(),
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
        self.rasterizer = GlyphRasterizer::default();
    }

    pub(crate) fn glyph(
        &mut self,
        scope: FontScope,
        glyph: PositionedGlyph,
        (offset, stroke_width): ([f32; 2], f32),
        (transform, scale, snap, origin): (Affine2d, f32, SnapMode, [f32; 2]),
        fonts: &dyn FontResolver,
    ) -> Result<Option<PlacedMask>, GlyphError> {
        let glyph = PositionedGlyph {
            x: glyph.x + offset[0],
            y: glyph.y + offset[1],
            ..glyph
        };
        let Some(placement) = GlyphRaster::screen(scale, transform).and_then(|mut raster| {
            raster.offset = std::array::from_fn(|axis| raster.offset[axis] + origin[axis]);
            raster.placement_with_snap(glyph, stroke_width, snap)
        }) else {
            return Ok(None);
        };
        let key = MaskKey::Text(scope, placement.variant);
        let unhinted = MaskKey::Text(scope, placement.variant.unhinted());
        let mask = if let Some(mask) = self.cached(key) {
            mask
        } else if self.entries.get(&unhinted).is_some_and(|entry| {
            entry
                .mask
                .as_ref()
                .is_some_and(|mask| mask.hint_independent)
        }) {
            self.cached(unhinted).flatten()
        } else {
            let font_id = placement.variant.glyph.font_id;
            let source = fonts
                .resolve_font(font_id)
                .ok_or(GlyphError::MissingFont(font_id))?;
            let mask = self.rasterize_glyph(scope, placement.variant, source)?;
            if mask.as_ref().is_some_and(|mask| mask.hint_independent) {
                if let Some(resident) = self
                    .entries
                    .get_mut(&unhinted)
                    .and_then(|entry| entry.mask.as_mut())
                {
                    resident.hint_independent = true;
                    return Ok(self
                        .cached(unhinted)
                        .flatten()
                        .and_then(|mask| mask.place_glyph(placement)));
                }
                self.store(unhinted, mask.clone());
            } else {
                self.store(key, mask.clone());
            }
            mask
        };
        Ok(mask.and_then(|mask| mask.place_glyph(placement)))
    }

    pub(crate) fn icon(
        &mut self,
        icon: &Icon,
        bounds: Rect,
        transform: Affine2d,
        scale: f32,
        mode: SnapMode,
        origin: [f32; 2],
    ) -> Option<PlacedMask> {
        let bounds = icon.fit_rect(bounds);
        let (bounds, density) = if let Some(snap) = PixelSnap::with_origin(scale, transform, origin)
        {
            let bounds = if mode == SnapMode::Pixel {
                snap.rect(bounds)
            } else {
                bounds
            };
            (bounds, snap.density())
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
        let mut scaler = self
            .rasterizer
            .scale(scope, source, variant, MAX_MASK_EXTENT)
            .ok_or(GlyphError::InvalidFont(variant.glyph.font_id))?;
        let Some(bitmap) = scaler.render_into(&mut self.scratch) else {
            return Ok(None);
        };
        fit_image(&mut self.scratch, MAX_MASK_EXTENT);
        let mut mask = PlacedMask::from_image(&self.scratch, bitmap.bounds);
        mask.hint_independent = bitmap.hint_independent;
        Ok(Some(mask))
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
