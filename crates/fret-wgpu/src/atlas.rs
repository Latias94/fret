//! Glyph rasterization and storage for monochrome masks, vector icons, and color glyphs.

mod icon;
mod page;

use std::{
    fmt,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use etagere::{Allocation, Size, size2};
pub(crate) use fret_render::raster::GlyphRaster;
use fret_render::{
    FontScope, FontSource, IconId, PositionedGlyph, Rect,
    glyph::{GlyphMaskKind, GlyphMaskMeta},
    raster::{
        GlyphPlacement, GlyphRasterizer, GlyphVariant, IconRasterizer, MAX_MASK_EXTENT, fit_image,
        premultiply_color_image,
    },
};
use rustc_hash::{FxHashMap, FxHashSet};
use swash::scale::image::{Content, Image};

use crate::renderer::RenderError;
use page::{Page, bytes_per_texel};

const PAGE_SIZE: u32 = MAX_MASK_EXTENT + 2 * PADDING;
const PADDING: u32 = 1;
const MAX_EMPTY_GLYPHS: usize = 256;

/// Limits on resident glyph atlas textures, including pages leased by recorded passes.
/// Reducing the budget preserves leased pages until their passes release them.
/// The default allows 64 pages and 64 MiB of texels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphAtlasBudget {
    /// Maximum number of resident texture pages.
    pub max_pages: usize,
    /// One byte per mask texel and four bytes per color texel.
    pub max_bytes: u64,
}

impl Default for GlyphAtlasBudget {
    fn default() -> Self {
        Self {
            max_pages: 64,
            max_bytes: 64 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Variant {
    font_scope: FontScope,
    raster: GlyphVariant,
}

impl Variant {
    fn unhinted(self) -> Self {
        Self {
            raster: self.raster.unhinted(),
            ..self
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Tile {
    pub page: u32,
    pub mask: GlyphMaskMeta,
    pub texels: [u32; 2],
    pub bounds: Rect,
    hint_independent: bool,
}

impl Tile {
    fn placed(self, placement: GlyphPlacement) -> Self {
        let [min, max] = self.texels.map(|word| [word & 0xffff, word >> 16]);
        let extent = [max[0] - min[0], max[1] - min[1]];
        Self {
            mask: placement.mask_meta(self.mask.kind(), self.bounds, extent),
            bounds: placement.bounds(self.bounds),
            ..self
        }
    }
}

/// Prepared states and recorded passes independently retain their tiles.
#[derive(Debug, Default)]
pub(crate) struct GlyphPins {
    pub pages: Vec<GlyphPagePin>,
    retired: AtomicBool,
}

#[derive(Debug)]
pub(crate) struct GlyphPagePin {
    page: Arc<()>,
    collect_pages: Arc<AtomicBool>,
}

impl GlyphPins {
    pub fn retire(&self) {
        self.retired.store(true, Ordering::Relaxed);
    }
}

impl Drop for GlyphPins {
    fn drop(&mut self) {
        if self.retired.load(Ordering::Relaxed) {
            for GlyphPagePin {
                page,
                collect_pages,
            } in self.pages.drain(..)
            {
                drop(page);
                collect_pages.store(true, Ordering::Release);
            }
        }
    }
}

pub(crate) struct GlyphAtlas {
    entries: FxHashMap<Variant, Tile>,
    icons: FxHashMap<(IconId, u32), Tile>,
    icon_rasterizer: IconRasterizer,
    empty: FxHashSet<Variant>,
    pages: Vec<Option<Page>>,
    retired_pages: Vec<(Weak<()>, u64)>,
    budget: GlyphAtlasBudget,
    collect_pages: Arc<AtomicBool>,
    serial: u64,
    revision: u64,
    pub(crate) rasterizations: u32,
    rasterizer: GlyphRasterizer,
    scratch: Image,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

impl fmt::Debug for GlyphAtlas {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GlyphAtlas")
            .field("entries", &self.entries.len())
            .field("pages", &self.page_count())
            .field("budget", &self.budget)
            .field("serial", &self.serial)
            .finish_non_exhaustive()
    }
}

impl GlyphAtlas {
    pub fn new(layout: &wgpu::BindGroupLayout, sampler: &wgpu::Sampler) -> Self {
        Self {
            entries: FxHashMap::default(),
            icons: FxHashMap::default(),
            icon_rasterizer: IconRasterizer::default(),
            empty: FxHashSet::default(),
            pages: Vec::new(),
            retired_pages: Vec::new(),
            budget: GlyphAtlasBudget::default(),
            collect_pages: Arc::default(),
            serial: 0,
            revision: 0,
            rasterizations: 0,
            rasterizer: GlyphRasterizer::default(),
            scratch: Image::new(),
            layout: layout.clone(),
            sampler: sampler.clone(),
        }
    }

    pub fn begin_frame(&mut self) {
        self.serial += 1;
        self.rasterizations = 0;
    }

    pub fn clear(&mut self) {
        self.revision += 1;
        self.entries.clear();
        self.icons.clear();
        self.empty.clear();
        self.rasterizer = GlyphRasterizer::default();
        self.release_retired_pages();
        // Prepared bindings own the textures. Keep charging their leases after cache invalidation.
        self.retired_pages
            .extend(self.pages.drain(..).flatten().filter_map(|page| {
                page.is_pinned()
                    .then(|| (Arc::downgrade(&page.pin), page.byte_len()))
            }));
    }

    pub fn set_budget(&mut self, budget: GlyphAtlasBudget) {
        self.budget = budget;
        self.trim_to_budget();
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn page_count(&self) -> usize {
        self.pages.iter().flatten().count()
    }

    pub fn collect_retired_pages(&mut self) {
        if self.collect_pages.swap(false, Ordering::Acquire) {
            self.reclaim_unused_pages();
        }
    }

    pub fn reclaim_unused_pages(&mut self) -> usize {
        self.release_retired_pages();
        let mut reclaimed = 0;
        for slot in &mut self.pages {
            if slot.as_ref().is_some_and(|page| !page.is_pinned()) {
                *slot = None;
                reclaimed += 1;
            }
        }
        if reclaimed > 0 {
            self.forget_vacant_tiles();
        }
        reclaimed
    }

    fn release_retired_pages(&mut self) {
        self.retired_pages
            .retain(|(pin, _)| pin.strong_count() != 0);
    }

    fn usage(&self) -> (usize, u64) {
        let retired_bytes = self.retired_pages.iter().map(|(_, bytes)| *bytes).sum();
        self.pages.iter().flatten().fold(
            (self.retired_pages.len(), retired_bytes),
            |(pages, bytes), page| (pages + 1, bytes + page.byte_len()),
        )
    }

    fn trim_to_budget(&mut self) {
        self.release_retired_pages();
        let (mut pages, mut bytes) = self.usage();
        let mut evicted = false;
        while pages > self.budget.max_pages || bytes > self.budget.max_bytes {
            let Some((index, page)) = self.oldest_unpinned_page() else {
                break;
            };
            bytes -= page.byte_len();
            pages -= 1;
            self.pages[index] = None;
            evicted = true;
        }
        if evicted {
            self.forget_vacant_tiles();
        }
    }

    fn oldest_unpinned_page(&self) -> Option<(usize, &Page)> {
        self.pages
            .iter()
            .enumerate()
            .filter_map(|(index, page)| Some((index, page.as_ref()?)))
            .filter(|(_, page)| !page.is_pinned())
            .min_by_key(|(_, page)| page.used)
    }

    fn forget_vacant_tiles(&mut self) {
        self.entries
            .retain(|_, tile| self.pages[tile.page as usize].is_some());
        self.icons
            .retain(|_, tile| self.pages[tile.page as usize].is_some());
        while self.pages.last().is_some_and(Option::is_none) {
            self.pages.pop();
        }
    }

    pub fn binding(&self, page: u32) -> &wgpu::BindGroup {
        &self.pages[page as usize]
            .as_ref()
            .expect("resident glyph page")
            .binding
    }

    pub fn tile<'a>(
        &mut self,
        device: &wgpu::Device,
        (font_scope, glyph, stroke_width): (FontScope, PositionedGlyph, f32),
        raster: GlyphRaster,
        fonts: &impl Fn(u32) -> Option<FontSource<'a>>,
        pins: &mut Vec<GlyphPagePin>,
        mut visible: impl FnMut(Rect) -> bool,
    ) -> Result<Option<Tile>, RenderError> {
        let Some(placement) = raster.placement(glyph, stroke_width) else {
            return Ok(None);
        };
        let variant = Variant {
            font_scope,
            raster: placement.variant,
        };
        let unhinted = variant.unhinted();
        let cached = self.entries.get(&variant).or_else(|| {
            self.entries
                .get(&unhinted)
                .filter(|tile| tile.hint_independent)
        });
        if let Some(tile) = cached.copied() {
            let tile = tile.placed(placement);
            return Ok(visible(tile.bounds).then(|| {
                self.pin(tile, pins);
                tile
            }));
        }
        if self.empty.contains(&variant) {
            return Ok(None);
        }
        let mut visible = |bounds| visible(placement.bounds(bounds));
        let key = variant.raster.glyph;
        let Some(source) = fonts(key.font_id) else {
            // With no face to query, keep a generous margin around a potentially visible pen.
            let margin =
                f32::from(key.size_px_q4) / 4.0 + f32::from(variant.raster.stroke_q4) / 32.0 + 2.0;
            return if visible(Rect::new(-margin, -margin, 2.0 * margin, 2.0 * margin)) {
                Err(RenderError::MissingFont(key.font_id))
            } else {
                Ok(None)
            };
        };
        let pen_clipped = !visible(Rect::new(0.0, 0.0, 1.0, 1.0));
        let Some(tile) = self.rasterize(device, variant, source, pen_clipped, visible)? else {
            return Ok(None);
        };
        self.pin(tile, pins);
        let key = if tile.hint_independent {
            unhinted
        } else {
            variant
        };
        self.entries.insert(key, tile);
        Ok(Some(tile.placed(placement)))
    }

    fn pin(&mut self, tile: Tile, pins: &mut Vec<GlyphPagePin>) {
        if let Some(page) = self.pages[tile.page as usize]
            .as_mut()
            .expect("resident glyph page")
            .touch(self.serial)
        {
            pins.push(GlyphPagePin {
                page,
                collect_pages: Arc::clone(&self.collect_pages),
            });
        }
    }

    fn rasterize(
        &mut self,
        device: &wgpu::Device,
        variant: Variant,
        source: FontSource<'_>,
        pen_clipped: bool,
        mut visible: impl FnMut(Rect) -> bool,
    ) -> Result<Option<Tile>, RenderError> {
        let extent = PAGE_SIZE.min(device.limits().max_texture_dimension_2d);
        if extent <= 2 * PADDING {
            return Ok(None);
        }
        let usable = extent - 2 * PADDING;
        let mut scaler = self
            .rasterizer
            .scale(variant.font_scope, source, variant.raster, usable)
            .ok_or(RenderError::InvalidFont(variant.raster.glyph.font_id))?;
        if pen_clipped && !scaler.ink_may_reach_clip(&mut visible) {
            return Ok(None);
        }
        self.rasterizations += 1;
        let Some(bitmap) = scaler.render_into(&mut self.scratch) else {
            // A clipped pen can reach rasterization to check for ink overhang.
            // Admit an empty cache entry only when the pen itself reaches the clip.
            if !pen_clipped {
                if self.empty.len() >= MAX_EMPTY_GLYPHS {
                    self.empty.clear();
                }
                self.empty.insert(variant);
            }
            return Ok(None);
        };
        let bounds = bitmap.bounds;
        if !visible(bounds) {
            return Ok(None);
        }
        if bitmap.hint_independent
            && let Some(tile) = self.entries.get_mut(&variant.unhinted())
        {
            tile.hint_independent = true;
            return Ok(Some(*tile));
        }
        let mask_kind = if self.scratch.content == Content::Color {
            GlyphMaskKind::ColorBitmap
        } else {
            GlyphMaskKind::MonochromeText
        };
        let extent = self.page_extent(device, mask_kind);
        let usable = if extent > 2 * PADDING {
            extent - 2 * PADDING
        } else {
            return Err(RenderError::GlyphAtlasFull);
        };
        fit_image(&mut self.scratch, usable);
        if mask_kind == GlyphMaskKind::ColorBitmap {
            premultiply_color_image(&mut self.scratch);
        }
        self.store_image(device, extent, mask_kind, bounds)
            .map(|tile| {
                Some(Tile {
                    hint_independent: bitmap.hint_independent,
                    ..tile
                })
            })
    }

    fn store_image(
        &mut self,
        device: &wgpu::Device,
        extent: u32,
        mask_kind: GlyphMaskKind,
        bounds: Rect,
    ) -> Result<Tile, RenderError> {
        let placement = self.scratch.placement;
        let size = size2(
            (placement.width + 2 * PADDING) as i32,
            (placement.height + 2 * PADDING) as i32,
        );
        let (page, allocation) = self
            .allocate(
                device,
                extent,
                size,
                mask_kind == GlyphMaskKind::ColorBitmap,
            )
            .ok_or(RenderError::GlyphAtlasFull)?;
        let min = allocation.rectangle.min;
        let texels = self.pages[page]
            .as_mut()
            .expect("allocated glyph page")
            .write((min.x as u32, min.y as u32), &self.scratch);
        Ok(Tile {
            page: page as u32,
            mask: GlyphMaskMeta::new(mask_kind, u16::MAX, false),
            texels,
            bounds,
            hint_independent: true,
        })
    }

    fn page_extent(&self, device: &wgpu::Device, mask_kind: GlyphMaskKind) -> u32 {
        device
            .limits()
            .max_texture_dimension_2d
            .min(extent_for_bytes(
                self.budget.max_bytes,
                mask_kind == GlyphMaskKind::ColorBitmap,
            ))
    }

    fn allocate(
        &mut self,
        device: &wgpu::Device,
        extent: u32,
        size: Size,
        color: bool,
    ) -> Option<(usize, Allocation)> {
        for (index, page) in self
            .pages
            .iter_mut()
            .enumerate()
            .filter_map(|(i, slot)| Some((i, slot.as_mut()?)))
        {
            if page.color == color
                && let Some(allocation) = page.allocator.allocate(size)
            {
                return Some((index, allocation));
            }
        }
        self.release_retired_pages();
        let (mut pages, mut bytes) = self.usage();
        let min_extent = size.width.max(size.height) as u32;
        let mut evicted = false;
        let extent = loop {
            let remaining = self.budget.max_bytes.saturating_sub(bytes);
            let extent = extent.min(extent_for_bytes(remaining, color));
            if pages < self.budget.max_pages && extent >= min_extent {
                break Some(extent);
            }
            let Some((index, page)) = self.oldest_unpinned_page() else {
                break None;
            };
            if pages <= self.budget.max_pages
                && bytes <= self.budget.max_bytes
                && page.color == color
                && page.extent >= min_extent
            {
                // Repack the cold page in place. No prepared or recorded draw can sample it.
                if evicted {
                    self.forget_vacant_tiles();
                }
                self.entries.retain(|_, tile| tile.page as usize != index);
                self.icons.retain(|_, tile| tile.page as usize != index);
                let page = self.pages[index].as_mut().expect("recyclable glyph page");
                page.reset();
                return page
                    .allocator
                    .allocate(size)
                    .map(|allocation| (index, allocation));
            }
            bytes -= page.byte_len();
            pages -= 1;
            self.pages[index] = None;
            evicted = true;
        };
        if evicted {
            self.forget_vacant_tiles();
        }
        let extent = extent?;
        let mut page = Page::new(device, &self.layout, &self.sampler, extent, color);
        let allocation = page.allocator.allocate(size)?;
        let index = self
            .pages
            .iter()
            .position(Option::is_none)
            .unwrap_or(self.pages.len());
        if index == self.pages.len() {
            self.pages.push(Some(page));
        } else {
            self.pages[index] = Some(page);
        }
        Some((index, allocation))
    }

    pub fn flush(&mut self, queue: &wgpu::Queue) -> u64 {
        self.trim_to_budget();
        self.pages
            .iter_mut()
            .flatten()
            .map(|page| page.flush(queue))
            .sum()
    }
}

fn extent_for_bytes(bytes: u64, color: bool) -> u32 {
    (bytes / u64::from(bytes_per_texel(color)))
        .isqrt()
        .min(u64::from(PAGE_SIZE)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_render::GlyphKey;
    use swash::{FontRef, scale::Source};

    #[test]
    fn stroked_glyph_uses_a_wider_monochrome_mask_with_a_hollow_center() {
        let font = FontRef::from_index(font_test_data::AHEM, 0).unwrap();
        let glyph = font.charmap().map('A');
        let mut context = GlyphRasterizer::default();
        let mut render = |stroke_q4| {
            let mut image = Image::new();
            let source = FontSource {
                data: font.data,
                index: 0,
                normalized_coords: &[],
                embolden: false,
                skew_degrees: None,
            };
            let variant = GlyphVariant {
                glyph: GlyphKey {
                    font_id: 0,
                    glyph_id: glyph,
                    size_px_q4: 28 * 16,
                },
                stroke_q4,
                subpixel_x: 0,
                hint_mode: false,
            };
            let mut scaler = context
                .scale(FontScope::new(0, 0), source, variant, MAX_MASK_EXTENT)
                .unwrap();
            scaler.render_into(&mut image).unwrap();
            image
        };
        let fill = render(0);
        let stroke = render(6 * 16);
        let center = |image: &Image| {
            let width = image.placement.width as usize;
            image.data[image.placement.height as usize / 2 * width + width / 2]
        };
        assert!(matches!(stroke.content, Content::Mask));
        assert!(matches!(stroke.source, Source::Outline));
        assert!((6..=7).contains(&(stroke.placement.width - fill.placement.width)));
        assert!((3..=4).contains(&(fill.placement.left - stroke.placement.left)));
        assert_eq!(center(&fill), 255);
        assert_eq!(center(&stroke), 0);
        assert!(stroke.data.contains(&255));
    }
}
