//! Glyph rasterization and storage for monochrome masks, vector icons, and color glyphs.

mod edt;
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
    DrawListCacheKey, FontScope, FontSource, IconId, PositionedGlyph, Rect,
    glyph::{GlyphMaskKind, GlyphMaskMeta},
    raster::{
        GlyphPlacement, GlyphRasterizer, GlyphVariant, IconRasterizer, MAX_MASK_EXTENT,
        RasterContent, RasterImage, fit_image,
    },
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::renderer::RenderError;
use page::{Page, PageKind};

const PAGE_SIZE: u32 = MAX_MASK_EXTENT + 2 * PADDING;
const PADDING: u32 = 1;
const MAX_EMPTY_GLYPHS: usize = 256;
const RETAINED_CLIPPED_INK: usize = 4096;
const DEFAULT_NEW_GLYPHS: u32 = 384;
pub(crate) const DEFAULT_MAX_EVICTIONS: u32 = 4;
const SDF_PPEM: f32 = 48.0;

#[derive(Clone, Copy)]
pub(crate) enum GlyphDistance {
    Upright,
    Transformed,
    World,
}

impl GlyphDistance {
    fn nominal_ppem(self, raster: GlyphRaster, size_px_q4: u16) -> Option<f32> {
        match self {
            Self::World => Some(SDF_PPEM * raster.scale.clamp(1.0, 4.0)),
            Self::Transformed => Some(SDF_PPEM),
            Self::Upright if size_px_q4 > (MAX_MASK_EXTENT as u16) * 16 => Some(SDF_PPEM),
            Self::Upright
                if (!raster.snap || raster.zoom != 1.0)
                    && f32::from(size_px_q4) * raster.zoom > SDF_PPEM * 16.0 =>
            {
                Some(SDF_PPEM)
            }
            Self::Upright => None,
        }
    }
}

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
    distance: bool,
}

type IconVariant = (IconId, u32);

#[derive(Debug, Default)]
pub(crate) struct ClippedInk {
    bounds: FxHashMap<Variant, Rect>,
    glyphs_in_draw: usize,
}

impl ClippedInk {
    pub(crate) fn note_run(&mut self, glyph_count: usize) {
        self.glyphs_in_draw = self.glyphs_in_draw.saturating_add(glyph_count);
    }
}

#[derive(Debug, Default)]
pub(crate) struct GlyphInkCache {
    source: Option<(u64, FontScope, u64)>,
    pub(crate) public: ClippedInk,
    pub(crate) private: ClippedInk,
}

impl GlyphInkCache {
    pub(crate) fn begin_frame(&mut self, draw: DrawListCacheKey, atlas_revision: u64) {
        let source = (draw.id, draw.font_scope, atlas_revision);
        let same_source = self.source.replace(source) == Some(source);
        // Re-extraction can change the revision on every retry. Keep room for one
        // measurement per glyph in each atlas, including on a large static draw.
        for ink in [&mut self.public, &mut self.private] {
            let limit = std::mem::take(&mut ink.glyphs_in_draw).max(RETAINED_CLIPPED_INK);
            if !same_source || ink.bounds.len() > limit {
                ink.bounds.clear();
                ink.bounds.shrink_to(RETAINED_CLIPPED_INK);
            }
        }
    }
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
    pub array_layer: u32,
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
    index: usize,
    page: Arc<page::PageLease>,
    retire_pages: Arc<AtomicBool>,
}

impl GlyphPins {
    pub fn retire(&self) {
        for pin in &self.pages {
            pin.page.retire();
        }
        self.retired.store(true, Ordering::Relaxed);
    }
}

impl Drop for GlyphPins {
    fn drop(&mut self) {
        if self.retired.load(Ordering::Relaxed) {
            for GlyphPagePin {
                page, retire_pages, ..
            } in self.pages.drain(..)
            {
                drop(page);
                retire_pages.store(true, Ordering::Release);
            }
        }
    }
}

pub(crate) struct GlyphAtlas {
    entries: FxHashMap<Variant, Tile>,
    icons: FxHashMap<IconVariant, Tile>,
    icon_rasterizer: IconRasterizer,
    empty: FxHashSet<Variant>,
    pages: Vec<Option<Page>>,
    retired_pages: Vec<(Weak<page::PageLease>, u64)>,
    budget: GlyphAtlasBudget,
    retire_pages: Arc<AtomicBool>,
    budget_pending: bool,
    serial: u64,
    revision: u64,
    pub(crate) rasterizations: u32,
    pub(crate) deferred: u32,
    pub(crate) evictions: u32,
    pub(crate) max_new_glyphs: u32,
    pub(crate) max_evictions: u32,
    pub(crate) max_page_extent: u32,
    pub(crate) append_pages: Option<[Option<usize>; 3]>,
    rasterizer: GlyphRasterizer,
    distance_field: edt::DistanceField,
    scratch: RasterImage,
    layout: wgpu::BindGroupLayout,
    sdf_layout: wgpu::BindGroupLayout,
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
    pub fn new(
        layout: &wgpu::BindGroupLayout,
        sdf_layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
    ) -> Self {
        Self {
            entries: FxHashMap::default(),
            icons: FxHashMap::default(),
            icon_rasterizer: IconRasterizer::default(),
            empty: FxHashSet::default(),
            pages: Vec::new(),
            retired_pages: Vec::new(),
            budget: GlyphAtlasBudget::default(),
            retire_pages: Arc::default(),
            budget_pending: false,
            serial: 0,
            revision: 0,
            rasterizations: 0,
            deferred: 0,
            evictions: 0,
            max_new_glyphs: DEFAULT_NEW_GLYPHS,
            max_evictions: DEFAULT_MAX_EVICTIONS,
            max_page_extent: PAGE_SIZE,
            append_pages: None,
            rasterizer: GlyphRasterizer::default(),
            distance_field: edt::DistanceField::default(),
            scratch: RasterImage::new(),
            layout: layout.clone(),
            sdf_layout: sdf_layout.clone(),
            sampler: sampler.clone(),
        }
    }

    pub fn begin_frame(&mut self) {
        self.serial += 1;
        self.rasterizations = 0;
        self.deferred = 0;
        self.evictions = 0;
    }

    pub fn touch_pinned_pages(&mut self, pins: &[GlyphPagePin]) {
        for pin in pins {
            if Arc::ptr_eq(&self.retire_pages, &pin.retire_pages)
                && let Some(Some(page)) = self.pages.get_mut(pin.index)
                && Arc::ptr_eq(&page.pin, &pin.page)
            {
                page.used = self.serial;
                page.pin.reuse();
            }
        }
    }

    pub(super) fn request_raster(&mut self) -> bool {
        if self.rasterizations >= self.max_new_glyphs {
            self.deferred = self.deferred.saturating_add(1);
            return false;
        }
        self.rasterizations += 1;
        true
    }

    pub fn clear(&mut self) {
        self.revision += 1;
        self.entries.clear();
        self.icons.clear();
        self.empty.clear();
        if let Some(pages) = &mut self.append_pages {
            pages.fill(None);
        }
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
        self.release_retired_pages();
    }

    pub fn needs_trim(&self) -> bool {
        self.budget_pending || self.retire_pages.load(Ordering::Acquire)
    }

    pub fn reclaim_unused_pages(&mut self) -> usize {
        self.release_retired_pages();
        let mut reclaimed = 0;
        for index in 0..self.pages.len() {
            if self.pages[index]
                .as_ref()
                .is_some_and(|page| !page.is_pinned())
            {
                self.remove_page(index);
                reclaimed += 1;
            }
        }
        self.trim_page_slots();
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

    fn exceeds_budget(&self, pages: usize, bytes: u64) -> bool {
        pages > self.budget.max_pages || bytes > self.budget.max_bytes
    }

    fn trim_to_budget(&mut self) {
        self.release_retired_pages();
        let (mut pages, mut bytes) = self.usage();
        while self.exceeds_budget(pages, bytes) {
            let Some((index, page)) = self.oldest_page(|page| !page.is_pinned()) else {
                break;
            };
            bytes -= page.byte_len();
            pages -= 1;
            self.remove_page(index);
        }
        self.budget_pending = self.exceeds_budget(pages, bytes);
        self.trim_page_slots();
    }

    pub fn trim_after_prepare(&mut self) {
        self.release_retired_pages();
        let (mut pages, mut bytes) = self.usage();
        let retire = self.retire_pages.swap(false, Ordering::AcqRel);
        while self.evictions < self.max_evictions {
            let over_budget = self.exceeds_budget(pages, bytes);
            let Some((index, page)) = self.oldest_page(|page| {
                page.is_cold(self.serial) && (over_budget || (retire && page.pin.is_retired()))
            }) else {
                break;
            };
            pages -= 1;
            bytes -= page.byte_len();
            self.remove_page(index);
            self.evictions += 1;
        }
        self.budget_pending = self.exceeds_budget(pages, bytes);
        if retire
            && self
                .pages
                .iter()
                .flatten()
                .any(|page| page.pin.is_retired())
        {
            self.retire_pages.store(true, Ordering::Release);
        }
        self.trim_page_slots();
    }

    fn oldest_page(&self, eligible: impl Fn(&Page) -> bool) -> Option<(usize, &Page)> {
        self.pages
            .iter()
            .enumerate()
            .filter_map(|(index, page)| Some((index, page.as_ref()?)))
            .filter(|(_, page)| eligible(page))
            .min_by_key(|(_, page)| page.used)
    }

    fn remove_page(&mut self, index: usize) {
        let kind = self.forget_page_tiles(index).kind as usize;
        if let Some(active) = &mut self.append_pages
            && active[kind] == Some(index)
        {
            active[kind] = None;
        }
        self.pages[index] = None;
    }

    fn forget_page_tiles(&mut self, index: usize) -> &mut Page {
        let page = self.pages[index].as_mut().expect("resident glyph page");
        for key in page.glyphs.drain(..) {
            self.entries.remove(&key);
        }
        for key in page.icons.drain(..) {
            self.icons.remove(&key);
        }
        page
    }

    fn trim_page_slots(&mut self) {
        while self.pages.last().is_some_and(Option::is_none) {
            self.pages.pop();
        }
    }

    pub fn binding(&self, page: u32) -> (&wgpu::BindGroup, bool) {
        let page = self.pages[page as usize]
            .as_ref()
            .expect("resident glyph page");
        (&page.binding, page.kind == PageKind::Distance)
    }

    pub fn tile<'a>(
        &mut self,
        device: &wgpu::Device,
        (font_scope, glyph, stroke_width): (FontScope, PositionedGlyph, f32),
        (raster, distance, snap): (GlyphRaster, GlyphDistance, fret_render::SnapMode),
        fonts: &impl Fn(u32) -> Option<FontSource<'a>>,
        (pins, ink): (&mut Vec<GlyphPagePin>, &mut ClippedInk),
        mut visible: impl FnMut(Rect) -> bool,
    ) -> Result<Option<Tile>, RenderError> {
        let size_px_q4 = glyph.key.size_px_q4;
        if size_px_q4 == 0 {
            return Ok(None);
        }
        let ppem = distance.nominal_ppem(raster, size_px_q4);
        let nominal = ppem.map_or(raster, |ppem| GlyphRaster {
            zoom: ppem * 16.0 / f32::from(size_px_q4),
            snap: false,
            ..raster
        });
        let Some(mut placement) = nominal.placement_with_snap(glyph, stroke_width, snap) else {
            return Ok(None);
        };
        let mut variant = Variant {
            font_scope,
            raster: placement.variant,
            distance: ppem.is_some(),
        };
        if let Some(tile) = self.cached_tile(variant) {
            return Ok(self.visible_tile(tile, placement, pins, visible));
        }
        let projected = ppem
            .and_then(|_| raster.placement_with_snap(glyph, stroke_width, snap))
            .map(|projected| {
                (
                    projected,
                    Variant {
                        raster: projected.variant,
                        distance: false,
                        ..variant
                    },
                )
            });
        if let Some((projected, projected_variant)) = projected
            && let Some(tile) = self.cached_tile(projected_variant)
            && tile.mask.kind() == GlyphMaskKind::ColorBitmap
        {
            return Ok(self.visible_tile(tile, projected, pins, visible));
        }
        if self.skip_raster(variant, placement, ink, &mut visible) {
            return Ok(None);
        }
        let key = variant.raster.glyph;
        let Some(source) = fonts(key.font_id) else {
            // With no face to query, keep a generous margin around a potentially visible pen.
            let margin =
                f32::from(key.size_px_q4) / 4.0 + f32::from(variant.raster.stroke_q4) / 32.0 + 2.0;
            return if visible(placement.bounds(Rect::new(
                -margin,
                -margin,
                2.0 * margin,
                2.0 * margin,
            ))) {
                Err(RenderError::MissingFont(key.font_id))
            } else {
                Ok(None)
            };
        };
        if let Some((projected, projected_variant)) = projected
            && projected.variant.stroke_q4 == 0
            && GlyphRasterizer::has_color_source(source, projected.variant.glyph)
        {
            variant = projected_variant;
            placement = projected;
            if self.skip_raster(variant, placement, ink, &mut visible) {
                return Ok(None);
            }
        }
        let mut visible = |bounds| visible(placement.bounds(bounds));
        let pen_clipped = !visible(Rect::new(0.0, 0.0, 1.0, 1.0));
        let Some(tile) = self.rasterize(device, variant, source, pen_clipped, ink, visible)? else {
            return Ok(None);
        };
        self.pin(tile, pins);
        let key = if tile.hint_independent {
            variant.unhinted()
        } else {
            variant
        };
        if self.entries.insert(key, tile).is_none() {
            self.pages[tile.page as usize]
                .as_mut()
                .expect("resident glyph page")
                .glyphs
                .push(key);
        }
        Ok(Some(tile.placed(placement)))
    }

    fn cached_tile(&self, variant: Variant) -> Option<Tile> {
        self.entries
            .get(&variant)
            .or_else(|| {
                self.entries
                    .get(&variant.unhinted())
                    .filter(|tile| tile.hint_independent)
            })
            .copied()
    }

    fn visible_tile(
        &mut self,
        tile: Tile,
        placement: GlyphPlacement,
        pins: &mut Vec<GlyphPagePin>,
        visible: impl FnOnce(Rect) -> bool,
    ) -> Option<Tile> {
        let tile = tile.placed(placement);
        visible(tile.bounds).then(|| {
            self.pin(tile, pins);
            tile
        })
    }

    fn skip_raster(
        &self,
        variant: Variant,
        placement: GlyphPlacement,
        ink: &ClippedInk,
        visible: &mut impl FnMut(Rect) -> bool,
    ) -> bool {
        self.empty.contains(&variant)
            || ink
                .bounds
                .get(&variant)
                .is_some_and(|&ink| !visible(placement.bounds(ink)))
    }

    fn pin(&mut self, tile: Tile, pins: &mut Vec<GlyphPagePin>) {
        let index = tile.page as usize;
        if let Some(page) = self.pages[index]
            .as_mut()
            .expect("resident glyph page")
            .touch(self.serial)
        {
            pins.push(GlyphPagePin {
                index,
                page,
                retire_pages: Arc::clone(&self.retire_pages),
            });
        }
    }

    fn rasterize(
        &mut self,
        device: &wgpu::Device,
        variant: Variant,
        source: FontSource<'_>,
        pen_clipped: bool,
        ink: &mut ClippedInk,
        mut visible: impl FnMut(Rect) -> bool,
    ) -> Result<Option<Tile>, RenderError> {
        let extent = PAGE_SIZE.min(device.limits().max_texture_dimension_2d);
        if extent <= 2 * PADDING {
            return Ok(None);
        }
        let usable = extent - 2 * PADDING;
        if !self.request_raster() {
            return Ok(None);
        }
        let mut scaler = self
            .rasterizer
            .scale(variant.font_scope, source, variant.raster, usable)
            .ok_or(RenderError::InvalidFont(variant.raster.glyph.font_id))?;
        if pen_clipped && !scaler.ink_may_reach_clip(&mut visible) {
            self.rasterizations -= 1;
            return Ok(None);
        }
        let Some(bitmap) = scaler.render_into(&mut self.scratch) else {
            self.rasterizations -= 1;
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
        let mut bounds = bitmap.bounds;
        if !visible(bounds) {
            // Reuse the measured ink at new pen positions without decoding a clipped bitmap again.
            ink.bounds.insert(variant, bounds);
            return Ok(None);
        }
        if bitmap.hint_independent
            && let Some(tile) = self.entries.get_mut(&variant.unhinted())
        {
            tile.hint_independent = true;
            return Ok(Some(*tile));
        }
        let mask_kind = if self.scratch.content == RasterContent::Color {
            GlyphMaskKind::ColorBitmap
        } else {
            GlyphMaskKind::MonochromeText
        };
        let mut kind = if mask_kind == GlyphMaskKind::ColorBitmap {
            PageKind::Color
        } else if variant.distance && bitmap.outline {
            PageKind::Distance
        } else {
            PageKind::Coverage
        };
        if kind == PageKind::Distance
            && self.page_extent(device, kind) <= 2 * (PADDING + edt::SPREAD)
        {
            kind = PageKind::Coverage;
        }
        let extent = self.page_extent(device, kind);
        let usable = if extent > 2 * PADDING {
            extent - 2 * PADDING
        } else {
            return Err(RenderError::GlyphAtlasFull);
        };
        if kind == PageKind::Distance {
            fit_image(&mut self.scratch, usable - 2 * edt::SPREAD);
            let pad_x = edt::SPREAD as f32 * bounds.width / self.scratch.placement.width as f32;
            let pad_y = edt::SPREAD as f32 * bounds.height / self.scratch.placement.height as f32;
            bounds = Rect::new(
                bounds.x - pad_x,
                bounds.y - pad_y,
                bounds.width + 2.0 * pad_x,
                bounds.height + 2.0 * pad_y,
            );
            self.distance_field.encode(&mut self.scratch);
        } else {
            fit_image(&mut self.scratch, usable);
        }
        self.store_image(device, extent, kind, mask_kind, bounds)
            .map(|tile| {
                tile.map(|tile| Tile {
                    hint_independent: bitmap.hint_independent,
                    ..tile
                })
            })
    }

    fn store_image(
        &mut self,
        device: &wgpu::Device,
        extent: u32,
        kind: PageKind,
        mask_kind: GlyphMaskKind,
        bounds: Rect,
    ) -> Result<Option<Tile>, RenderError> {
        let placement = self.scratch.placement;
        let size = size2(
            (placement.width + 2 * PADDING) as i32,
            (placement.height + 2 * PADDING) as i32,
        );
        let Some((page, array_layer, allocation)) = self.allocate(device, extent, size, kind)?
        else {
            self.deferred = self.deferred.saturating_add(1);
            return Ok(None);
        };
        let min = allocation.rectangle.min;
        let texels = self.pages[page]
            .as_mut()
            .expect("allocated glyph page")
            .write([min.x as u32, min.y as u32, array_layer], &self.scratch);
        Ok(Some(Tile {
            page: page as u32,
            array_layer,
            mask: GlyphMaskMeta::new(mask_kind, u16::MAX, false),
            texels,
            bounds,
            hint_independent: true,
        }))
    }

    fn page_extent(&self, device: &wgpu::Device, kind: PageKind) -> u32 {
        device
            .limits()
            .max_texture_dimension_2d
            .min(self.max_page_extent)
            .min(extent_for_bytes(self.budget.max_bytes, kind, device))
    }

    fn allocate(
        &mut self,
        device: &wgpu::Device,
        extent: u32,
        size: Size,
        kind: PageKind,
    ) -> Result<Option<(usize, u32, Allocation)>, RenderError> {
        let append_page = self.append_pages.map(|pages| pages[kind as usize]);
        for (index, page) in self
            .pages
            .iter_mut()
            .enumerate()
            .filter_map(|(i, slot)| Some((i, slot.as_mut()?)))
        {
            if append_page.is_none_or(|active| active == Some(index))
                && page.kind == kind
                && let Some((layer, allocation)) = page.allocate(size)
            {
                return Ok(Some((index, layer, allocation)));
            }
        }
        self.release_retired_pages();
        let (mut pages, mut bytes) = self.usage();
        let min_extent = size.width.max(size.height) as u32;
        let extent = loop {
            let remaining = self.budget.max_bytes.saturating_sub(bytes);
            let extent = extent.min(extent_for_bytes(remaining, kind, device));
            if pages < self.budget.max_pages && extent >= min_extent {
                break Some(extent);
            }
            if self.evictions >= self.max_evictions {
                break None;
            }
            let Some((index, page)) = self.oldest_page(|page| page.is_cold(self.serial)) else {
                break None;
            };
            if pages <= self.budget.max_pages
                && bytes <= self.budget.max_bytes
                && page.kind == kind
                && page.extent >= min_extent
            {
                // Repack the cold page in place. No prepared or recorded draw can sample it.
                let page = self.forget_page_tiles(index);
                page.reset();
                let allocation = page.allocate(size);
                self.evictions += 1;
                if let Some(pages) = &mut self.append_pages {
                    pages[kind as usize] = Some(index);
                }
                return allocation
                    .map(|(layer, allocation)| Some((index, layer, allocation)))
                    .ok_or(RenderError::GlyphAtlasFull);
            }
            bytes -= page.byte_len();
            pages -= 1;
            self.remove_page(index);
            self.evictions += 1;
        };
        self.trim_page_slots();
        let Some(extent) = extent else {
            let (pages, bytes) = self
                .pages
                .iter()
                .flatten()
                .filter(|page| page.used == self.serial)
                .fold((0, 0_u64), |(pages, bytes), page| {
                    (pages + 1, bytes + page.byte_len())
                });
            let remaining = self.budget.max_bytes.saturating_sub(bytes);
            if pages >= self.budget.max_pages
                || self
                    .page_extent(device, kind)
                    .min(extent_for_bytes(remaining, kind, device))
                    < min_extent
            {
                return Err(RenderError::GlyphAtlasFull);
            }
            return Ok(None);
        };
        let layout = if kind == PageKind::Distance {
            &self.sdf_layout
        } else {
            &self.layout
        };
        let mut page = Page::new(device, layout, &self.sampler, extent, kind);
        let (layer, allocation) = page.allocate(size).ok_or(RenderError::GlyphAtlasFull)?;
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
        if let Some(pages) = &mut self.append_pages {
            pages[kind as usize] = Some(index);
        }
        Ok(Some((index, layer, allocation)))
    }

    pub fn flush(&mut self, queue: &wgpu::Queue) -> Result<u64, RenderError> {
        let bytes = self.stage_uploads(|texture, extent, stride, bytes| {
            queue.write_texture(
                texture,
                bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
                extent,
            );
            Ok(())
        })?;
        self.uploads_submitted();
        Ok(bytes)
    }

    pub fn stage_uploads(
        &mut self,
        mut upload: impl FnMut(
            wgpu::TexelCopyTextureInfo<'_>,
            wgpu::Extent3d,
            u32,
            &[u8],
        ) -> Result<(), RenderError>,
    ) -> Result<u64, RenderError> {
        self.pages
            .iter_mut()
            .flatten()
            .map(|page| page.stage(&mut upload))
            .sum()
    }

    pub fn uploads_submitted(&mut self) {
        for page in self.pages.iter_mut().flatten() {
            page.uploads_submitted();
        }
    }
}

fn extent_for_bytes(bytes: u64, kind: PageKind, device: &wgpu::Device) -> u32 {
    let bound = if kind == PageKind::Distance {
        512
    } else {
        PAGE_SIZE
    };
    (bytes / u64::from(kind.bytes_per_texel() * kind.layers(device)))
        .isqrt()
        .min(u64::from(bound)) as u32
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn eviction_chooses_the_coldest_page_skipping_current_and_pinned_pages() {
    let (adapter, device, _) = crate::renderer::noop_device();
    let renderer = crate::WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut atlas = renderer.empty_glyph_atlas();
    atlas.set_budget(GlyphAtlasBudget {
        max_pages: 4,
        max_bytes: 4 * 32 * 32,
    });
    for serial in [1, 2, 3, 4] {
        atlas.begin_frame();
        let (index, _, _) = atlas
            .allocate(&device, 32, size2(32, 32), PageKind::Coverage)
            .unwrap()
            .unwrap();
        atlas.pages[index].as_mut().unwrap().used = serial;
    }
    let pinned = atlas.pages[0].as_ref().unwrap().pin.clone();
    atlas.pages[1].as_mut().unwrap().used = atlas.serial;
    atlas.max_evictions = 1;
    let (index, _, _) = atlas
        .allocate(&device, 32, size2(32, 32), PageKind::Coverage)
        .unwrap()
        .unwrap();
    assert_eq!(index, 2);
    atlas.pages[index].as_mut().unwrap().used = atlas.serial;
    assert!(
        atlas
            .allocate(&device, 32, size2(32, 32), PageKind::Coverage)
            .unwrap()
            .is_none()
    );
    assert_eq!(atlas.evictions, 1);
    atlas.max_evictions = DEFAULT_MAX_EVICTIONS;
    assert!(
        atlas
            .allocate(&device, 32, size2(32, 32), PageKind::Coverage)
            .unwrap()
            .is_none()
    );
    assert_eq!(atlas.evictions, 1);
    drop(pinned);
    let (index, _, _) = atlas
        .allocate(&device, 32, size2(32, 32), PageKind::Coverage)
        .unwrap()
        .unwrap();
    assert_eq!(index, 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_render::{DrawList, GlyphKey};
    use skrifa::{FontRef, MetadataProvider};

    #[test]
    fn reextracted_draw_retains_ink_within_each_atlas_working_set() {
        let mut list = DrawList::new();
        let key = list.cache_key();
        let mut cache = GlyphInkCache::default();
        cache.begin_frame(key, 0);
        let count = RETAINED_CLIPPED_INK + 1;
        cache.public.note_run(count);
        cache.private.note_run(1);
        for glyph_id in 0..count as u16 {
            let variant = Variant {
                font_scope: key.font_scope,
                raster: GlyphVariant {
                    glyph: GlyphKey {
                        glyph_id,
                        size_px_q4: 48 * 16,
                        ..Default::default()
                    },
                    stroke_q4: 0,
                    subpixel_x: 0,
                    hint_mode: false,
                },
                distance: false,
            };
            let bounds = Rect::new(0.0, 0.0, 9.0, 9.0);
            cache.public.bounds.insert(variant, bounds);
            cache.private.bounds.insert(variant, bounds);
        }

        list.clear();
        assert_ne!(key.revision, list.cache_key().revision);
        cache.begin_frame(list.cache_key(), 0);
        assert_eq!(cache.public.bounds.len(), count);
        assert!(cache.private.bounds.is_empty());
    }

    #[test]
    fn stroked_glyph_uses_a_wider_monochrome_mask_with_a_hollow_center() {
        let font = FontRef::from_index(font_test_data::AHEM, 0).unwrap();
        let glyph = font.charmap().map('A').unwrap().to_u32() as u16;
        let mut context = GlyphRasterizer::default();
        let mut render = |stroke_q4| {
            let mut image = RasterImage::new();
            let source = FontSource {
                data: font_test_data::AHEM,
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
            let bitmap = scaler.render_into(&mut image).unwrap();
            (image, bitmap)
        };
        let (fill, _) = render(0);
        let (stroke, bitmap) = render(6 * 16);
        let center = |image: &RasterImage| {
            let width = image.placement.width as usize;
            image.data[image.placement.height as usize / 2 * width + width / 2]
        };
        assert!(matches!(stroke.content, RasterContent::Mask));
        assert!(bitmap.outline);
        assert!((6..=7).contains(&(stroke.placement.width - fill.placement.width)));
        assert!((3..=4).contains(&(fill.placement.left - stroke.placement.left)));
        assert_eq!(center(&fill), 255);
        assert_eq!(center(&stroke), 0);
        assert!(stroke.data.contains(&255));
    }
}
