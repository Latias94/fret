//! Glyph rasterization and storage for monochrome masks, vector icons, and color glyphs.

mod icon;
mod page;
mod svg;

use std::{
    fmt,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use etagere::{Allocation, Size, size2};
use fret_render::{FontScope, FontSource, GlyphKey, IconId, PositionedGlyph, Rect};
use rustc_hash::{FxHashMap, FxHashSet};
use swash::FontRef;
use swash::scale::{
    Render, ScaleContext, Scaler, Source, StrikeWith,
    image::{Content, Image},
};
use swash::zeno::{Angle, Cap, Join, Stroke, Style, Transform, Vector};

use crate::renderer::RenderError;
use page::{Page, bytes_per_texel};

const PAGE_SIZE: u32 = 1024;
const PADDING: u32 = 1;
pub(crate) const MAX_GLYPH_Q4: u16 = (PAGE_SIZE as u16 / 2 - 2) * 16;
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
    glyph: GlyphKey,
    stroke_q4: u16,
    subpixel_x: u8,
    hint_mode: bool,
}

/// Encoded in the final word of `GlyphInstance`. The values match `glyph.wgsl`.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GlyphMaskKind {
    MonochromeText = 0,
    ColorBitmap = 1,
    LinearIcon = 2,
    ColorTintMask = 3,
}

impl GlyphMaskKind {
    fn is_color(self) -> bool {
        self == Self::ColorBitmap
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Tile {
    pub page: u32,
    pub mask_kind: GlyphMaskKind,
    pub texels: [u32; 2],
    pub bounds: Rect,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct GlyphRaster {
    pub scale: f32,
    pub zoom: f32,
    pub offset: [f32; 2],
    pub snap: bool,
}

/// Prepared states and recorded passes independently retain their tiles.
#[derive(Debug)]
pub(crate) struct GlyphPins {
    pub pages: Vec<Arc<()>>,
    retired: AtomicBool,
    collect_pages: Arc<AtomicBool>,
}

impl GlyphPins {
    pub fn new(collect_pages: &Arc<AtomicBool>) -> Self {
        Self {
            pages: Vec::new(),
            retired: AtomicBool::new(false),
            collect_pages: Arc::clone(collect_pages),
        }
    }

    pub fn retire(&self) {
        self.retired.store(true, Ordering::Relaxed);
    }
}

impl Drop for GlyphPins {
    fn drop(&mut self) {
        if self.retired.load(Ordering::Relaxed) && !self.pages.is_empty() {
            self.pages.clear();
            self.collect_pages.store(true, Ordering::Release);
        }
    }
}

pub(crate) struct GlyphAtlas {
    entries: FxHashMap<Variant, Tile>,
    icons: FxHashMap<(IconId, u32), Tile>,
    icon_rasterizer: icon::IconRasterizer,
    empty: FxHashSet<Variant>,
    pages: Vec<Option<Page>>,
    retired_pages: Vec<(Weak<()>, u64)>,
    budget: GlyphAtlasBudget,
    collect_pages: Arc<AtomicBool>,
    serial: u64,
    revision: u64,
    pub(crate) rasterizations: u32,
    scaler: ScaleContext,
    scaler_scope: FontScope,
    scaler_epoch: u64,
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
            icon_rasterizer: icon::IconRasterizer::default(),
            empty: FxHashSet::default(),
            pages: Vec::new(),
            retired_pages: Vec::new(),
            budget: GlyphAtlasBudget::default(),
            collect_pages: Arc::default(),
            serial: 0,
            revision: 0,
            rasterizations: 0,
            scaler: ScaleContext::new(),
            scaler_scope: FontScope::new(0, 0),
            scaler_epoch: 0,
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
        self.scaler = ScaleContext::new();
        self.scaler_scope = FontScope::new(0, 0);
        self.scaler_epoch = 0;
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

    pub fn empty_pins(&self) -> Arc<GlyphPins> {
        Arc::new(GlyphPins::new(&self.collect_pages))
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
        pins: &mut Vec<Arc<()>>,
        mut visible: impl FnMut(Rect) -> bool,
    ) -> Result<Option<Tile>, RenderError> {
        let mut key = glyph.key;
        if key.size_px_q4 == 0 || !glyph.x.is_finite() || !glyph.y.is_finite() {
            return Ok(None);
        }
        let mut scale = raster.scale;
        let resampled = raster.zoom != 1.0 || key.size_px_q4 > MAX_GLYPH_Q4;
        if resampled {
            let base = f32::from(key.size_px_q4);
            key.size_px_q4 = (base * raster.zoom)
                .round()
                .clamp(1.0, f32::from(MAX_GLYPH_Q4)) as u16;
            scale *= f32::from(key.size_px_q4) / base;
        }
        let snap = raster.snap && !resampled;
        let [dx, dy] = if snap { raster.offset } else { [0.0; 2] };
        let (x, y) = (glyph.x * scale + dx, glyph.y * scale + dy);
        let (x, y, subpixel_x) = if snap {
            let (x, bin) = subpixel(x);
            (x, y.round(), bin)
        } else {
            (x, y, 0)
        };
        let variant = Variant {
            font_scope,
            glyph: key,
            stroke_q4: quantize_stroke(stroke_width, scale),
            subpixel_x,
            // The physical size in `GlyphKey` can be shared across different surface scales.
            hint_mode: raster.scale < 2.0,
        };
        let place = |r: Rect| {
            Rect::new(
                (x + r.x - dx) / scale,
                (y + r.y - dy) / scale,
                r.width / scale,
                r.height / scale,
            )
        };
        if let Some(tile) = self.entries.get(&variant).copied() {
            let bounds = place(tile.bounds);
            return Ok(visible(bounds).then(|| {
                self.pin(tile, pins);
                Tile { bounds, ..tile }
            }));
        }
        if self.empty.contains(&variant) {
            return Ok(None);
        }
        let mut visible = |bounds| visible(place(bounds));
        let Some(source) = fonts(key.font_id) else {
            // With no face to query, keep a generous margin around a potentially visible pen.
            let margin =
                f32::from(key.size_px_q4) / 4.0 + f32::from(variant.stroke_q4) / 32.0 + 2.0;
            return if visible(Rect::new(-margin, -margin, 2.0 * margin, 2.0 * margin)) {
                Err(RenderError::MissingFont(key.font_id))
            } else {
                Ok(None)
            };
        };
        let pen_clipped = !visible(Rect::new(0.0, 0.0, 1.0, 1.0));
        let Some(mut tile) = self.rasterize(device, variant, source, pen_clipped, visible)? else {
            return Ok(None);
        };
        self.pin(tile, pins);
        self.entries.insert(variant, tile);
        tile.bounds = place(tile.bounds);
        Ok(Some(tile))
    }

    fn pin(&mut self, tile: Tile, pins: &mut Vec<Arc<()>>) {
        self.pages[tile.page as usize]
            .as_mut()
            .expect("resident glyph page")
            .touch(self.serial, pins);
    }

    fn rasterize(
        &mut self,
        device: &wgpu::Device,
        variant: Variant,
        source: FontSource<'_>,
        pen_clipped: bool,
        mut visible: impl FnMut(Rect) -> bool,
    ) -> Result<Option<Tile>, RenderError> {
        let GlyphKey {
            font_id,
            glyph_id,
            size_px_q4,
        } = variant.glyph;
        let face = FontRef::from_index(source.data, source.index as usize)
            .ok_or(RenderError::InvalidFont(font_id))?;
        // Each prepare has one font scope. Its serial gives Swash a distinct key on a scope switch.
        if self.scaler_scope != variant.font_scope {
            self.scaler_scope = variant.font_scope;
            self.scaler_epoch = self.serial;
        }
        let scaler_id = [self.scaler_epoch, u64::from(font_id)];
        let skew = source
            .skew_degrees
            .map(|skew| Transform::skew(Angle::from_degrees(skew), Angle::ZERO));
        let extent = PAGE_SIZE.min(device.limits().max_texture_dimension_2d);
        if extent <= 2 * PADDING {
            return Ok(None);
        }
        let usable = extent - 2 * PADDING;
        let requested = f32::from(size_px_q4) / 16.0;
        let size = requested.min(usable as f32);
        let restore_scale = requested / size;
        let stroke = f32::from(variant.stroke_q4) / (16.0 * restore_scale);
        let mut render = glyph_render(stroke);
        render.transform(skew);
        let mut scaler = self
            .scaler
            .builder_with_id(face, scaler_id)
            .size(size)
            .hint(variant.hint_mode)
            .normalized_coords(source.normalized_coords.iter())
            .build();
        let bold = if source.embolden { size / 32.0 } else { 0.0 };
        if pen_clipped
            && size == requested
            && !ink_may_reach_clip(
                &mut scaler,
                face,
                glyph_id,
                size,
                (bold, skew, stroke),
                &mut visible,
            )
        {
            return Ok(None);
        }
        let x = f32::from(variant.subpixel_x) * 0.25 / restore_scale;
        self.scratch.clear();
        self.rasterizations += 1;
        let rendered = render
            .offset(Vector::new(x, 0.0))
            .embolden(bold)
            .render_into(&mut scaler, glyph_id, &mut self.scratch);
        let p = self.scratch.placement;
        if !rendered || p.width == 0 || p.height == 0 {
            if self.empty.len() >= MAX_EMPTY_GLYPHS {
                self.empty.clear();
            }
            self.empty.insert(variant);
            return Ok(None);
        }
        let dx = match self.scratch.source {
            Source::Bitmap(_) | Source::ColorBitmap(_) => x,
            _ => 0.0,
        };
        let bounds = Rect::new(
            (p.left as f32 + dx) * restore_scale,
            -(p.top as f32) * restore_scale,
            p.width as f32 * restore_scale,
            p.height as f32 * restore_scale,
        );
        if !visible(bounds) {
            return Ok(None);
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
        if mask_kind.is_color() {
            // The sRGB view decodes to premultiplied linear color before filtering.
            let premultiplied = matches!(self.scratch.source, Source::ColorOutline(_));
            for rgba in self.scratch.data.as_chunks_mut::<4>().0 {
                let alpha = f32::from(rgba[3]) / 255.0;
                for channel in &mut rgba[..3] {
                    let srgb = f32::from(*channel) / 255.0;
                    let straight = if premultiplied && alpha > 0.0 {
                        srgb / alpha
                    } else {
                        srgb
                    };
                    let linear = fret_render::Color::from_srgb(straight, 0.0, 0.0, 1.0).r;
                    *channel = (255.0 * encode_srgb(alpha * linear.min(1.0))).round() as u8;
                }
            }
        }
        self.store_image(device, extent, mask_kind, bounds)
            .map(Some)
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
            .allocate(device, extent, size, mask_kind.is_color())
            .ok_or(RenderError::GlyphAtlasFull)?;
        let min = allocation.rectangle.min;
        let texels = self.pages[page]
            .as_mut()
            .expect("allocated glyph page")
            .write((min.x as u32, min.y as u32), &self.scratch);
        Ok(Tile {
            page: page as u32,
            mask_kind,
            texels,
            bounds,
        })
    }

    fn page_extent(&self, device: &wgpu::Device, mask_kind: GlyphMaskKind) -> u32 {
        device
            .limits()
            .max_texture_dimension_2d
            .min(extent_for_bytes(
                self.budget.max_bytes,
                mask_kind.is_color(),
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

fn quantize_stroke(width: f32, scale: f32) -> u16 {
    if width.is_finite() && width > 0.0 {
        (width * scale * 16.0)
            .round()
            .clamp(1.0, f32::from(MAX_GLYPH_Q4)) as u16
    } else {
        0
    }
}

fn glyph_render(stroke: f32) -> Render<'static> {
    if stroke > 0.0 {
        let mut render = Render::new(&[Source::Outline]);
        let mut outline = Stroke::new(stroke);
        outline.join(Join::Round).cap(Cap::Round);
        render.style(Style::Stroke(outline));
        render
    } else {
        Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
            Source::Bitmap(StrikeWith::BestFit),
        ])
    }
}

fn extent_for_bytes(bytes: u64, color: bool) -> u32 {
    (bytes / u64::from(bytes_per_texel(color)))
        .isqrt()
        .min(u64::from(PAGE_SIZE)) as u32
}

// Intrinsically large bitmap strikes and wide outlines retain their original logical bounds.
fn fit_image(image: &mut Image, limit: u32) {
    let old = image.placement;
    let longest = old.width.max(old.height);
    if longest <= limit {
        return;
    }
    let reduce = |size| ((u64::from(size) * u64::from(limit)) / u64::from(longest)).max(1) as usize;
    let [width, height] = [reduce(old.width), reduce(old.height)];
    let stride = old.width as usize;
    let bpp = if image.content == Content::Mask { 1 } else { 4 };
    for y in 0..height {
        let source_y = (y as u64 * u64::from(old.height) / height as u64) as usize;
        for x in 0..width {
            let source_x = (x as u64 * u64::from(old.width) / width as u64) as usize;
            let source = (source_y * stride + source_x) * bpp;
            let target = (y * width + x) * bpp;
            image.data.copy_within(source..source + bpp, target);
        }
    }
    image.data.truncate(width * height * bpp);
    image.placement.width = width as u32;
    image.placement.height = height as u32;
}

fn ink_may_reach_clip(
    scaler: &mut Scaler<'_>,
    face: FontRef<'_>,
    glyph: u16,
    size: f32,
    (bold, skew, stroke): (f32, Option<Transform>, f32),
    visible: &mut impl FnMut(Rect) -> bool,
) -> bool {
    // Swash exposes bitmap placements once the strike is decoded.
    if stroke == 0.0
        && [face.color_strikes(), face.alpha_strikes()]
            .into_iter()
            .any(|strikes| strikes.find_by_nearest_ppem(size as u16, glyph).is_some())
    {
        return true;
    }
    [
        scaler.scale_outline(glyph),
        (stroke == 0.0)
            .then(|| scaler.scale_color_outline(glyph))
            .flatten(),
    ]
    .into_iter()
    .flatten()
    .any(|mut outline| {
        if bold != 0.0 && !outline.is_color() {
            outline.embolden(bold, bold);
        }
        if let Some(skew) = skew {
            outline.transform(&skew);
        }
        let bounds = outline.bounds();
        // Include subpixel shifts and rounding when Swash produces the image.
        let outset = 2.0 + stroke * 0.5;
        visible(Rect::new(
            bounds.min.x - outset,
            -bounds.max.y - outset,
            bounds.width() + 2.0 * outset,
            bounds.height() + 2.0 * outset,
        ))
    })
}

fn encode_srgb(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

fn subpixel(position: f32) -> (f32, u8) {
    let quarter = (position * 4.0).round() * 0.25;
    let pixel = quarter.floor();
    (pixel, ((quarter - pixel) * 4.0) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stroked_glyph_uses_a_wider_monochrome_mask_with_a_hollow_center() {
        let font = FontRef::from_index(font_test_data::AHEM, 0).unwrap();
        let glyph = font.charmap().map('A');
        let mut context = ScaleContext::new();
        let mut scaler = context.builder(font).size(28.0).build();
        let stroke_q4 = quantize_stroke(3.0, 2.0);
        assert_eq!(stroke_q4, 96);
        assert_eq!(quantize_stroke(0.0, 2.0), 0);
        let fill = glyph_render(0.0).render(&mut scaler, glyph).unwrap();
        let stroke = glyph_render(f32::from(stroke_q4) / 16.0)
            .render(&mut scaler, glyph)
            .unwrap();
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

    #[test]
    fn oversized_color_strike_fits_a_page_with_its_channels_and_placement_intact() {
        let mut image = Image::new();
        image.content = Content::Color;
        image.placement.width = 12;
        image.placement.height = 6;
        image.placement.top = 9;
        image.placement.left = -2;
        for row in 0..6 {
            for column in 0..12 {
                image.data.extend([column, row, 43, 128]);
            }
        }
        fit_image(&mut image, 4);
        assert_eq!((image.placement.width, image.placement.height), (4, 2));
        assert_eq!((image.placement.left, image.placement.top), (-2, 9));
        assert_eq!(
            image.data.as_chunks::<4>().0,
            [
                [0, 0, 43, 128],
                [3, 0, 43, 128],
                [6, 0, 43, 128],
                [9, 0, 43, 128],
                [0, 3, 43, 128],
                [3, 3, 43, 128],
                [6, 3, 43, 128],
                [9, 3, 43, 128],
            ]
        );
    }

    #[test]
    fn quarter_pixel_binning_carries_across_the_integer_origin() {
        assert_eq!(subpixel(1.89), (2.0, 0));
        assert_eq!(subpixel(-0.26), (-1.0, 3));
        assert_eq!(subpixel(0.52), (0.0, 2));
        assert_eq!(subpixel(2.25), (2.0, 1));
    }
}
