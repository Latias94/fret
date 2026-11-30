//! Glyph rasterization and page-local dirty uploads for the monochrome and color atlases.

mod icon;

use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use etagere::{Allocation, BucketedAtlasAllocator, Rectangle, Size, point2, size2};
use fret_render::{FontScope, FontSource, GlyphKey, IconId, PositionedGlyph, Rect};
use rustc_hash::{FxHashMap, FxHashSet};
use swash::FontRef;
use swash::scale::{
    Render, ScaleContext, Scaler, Source, StrikeWith,
    image::{Content, Image},
};
use swash::zeno::{Angle, Transform, Vector};

use crate::renderer::RenderError;

const PAGE_SIZE: u32 = 1024;
pub(crate) const MAX_GLYPH_Q4: u16 = (PAGE_SIZE as u16 / 2 - 2) * 16;
const MAX_EMPTY_GLYPHS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Variant {
    font_scope: FontScope,
    glyph: GlyphKey,
    subpixel_x: u8,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Tile {
    pub page: u32,
    pub color: bool,
    pub uv: [f32; 4],
    pub bounds: Rect,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct GlyphRaster {
    pub scale: f32,
    pub zoom: f32,
    pub offset: [f32; 2],
}

struct Page {
    allocator: BucketedAtlasAllocator,
    texture: wgpu::Texture,
    pub binding: wgpu::BindGroup,
    pixels: Vec<u8>,
    extent: u32,
    color: bool,
    dirty: Option<Rectangle>,
    pin: Arc<()>,
    used: u64,
}

impl Page {
    fn new(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        extent: u32,
        color: bool,
    ) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Fret glyph atlas page"),
            size: wgpu::Extent3d {
                width: extent,
                height: extent,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: if color {
                wgpu::TextureFormat::Rgba8UnormSrgb
            } else {
                wgpu::TextureFormat::R8Unorm
            },
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let binding = crate::renderer::texture_binding(
            device,
            layout,
            sampler,
            &texture.create_view(&Default::default()),
        );
        Self {
            allocator: BucketedAtlasAllocator::new(size2(extent as i32, extent as i32)),
            texture,
            binding,
            pixels: vec![0; (extent * extent * if color { 4 } else { 1 }) as usize],
            extent,
            color,
            dirty: None,
            pin: Arc::new(()),
            used: 0,
        }
    }

    fn touch(&mut self, serial: u64, pins: &mut Vec<Arc<()>>) {
        if self.used != serial {
            self.used = serial;
            pins.push(Arc::clone(&self.pin));
        }
    }

    fn bytes_per_pixel(&self) -> u32 {
        if self.color { 4 } else { 1 }
    }

    fn write(&mut self, (x, y): (u32, u32), image: &Image) -> [f32; 4] {
        let width = image.placement.width;
        let height = image.placement.height;
        let bpp = self.bytes_per_pixel() as usize;
        let stride = self.extent as usize * bpp;
        let row_bytes = width as usize * bpp;
        let padding = glyph_padding(self.extent);
        let padded_rows = (height + 2 * padding) as usize;
        let column_padding = padding as usize * bpp;
        for row in 0..padded_rows {
            let start = (y as usize + row) * stride + x as usize * bpp;
            let target = &mut self.pixels[start..start + row_bytes + 2 * column_padding];
            if let Some(row) = row
                .checked_sub(padding as usize)
                .filter(|&row| row < height as usize)
            {
                let source = row * row_bytes;
                target[..column_padding].fill(0);
                target[column_padding + row_bytes..].fill(0);
                target[column_padding..column_padding + row_bytes]
                    .copy_from_slice(&image.data[source..source + row_bytes]);
            } else {
                target.fill(0);
            }
        }
        let rect = Rectangle::new(
            point2(x as i32, y as i32),
            point2(
                (x + width + 2 * padding) as i32,
                (y + height + 2 * padding) as i32,
            ),
        );
        self.dirty = Some(self.dirty.map_or(rect, |dirty| dirty.union(&rect)));
        let extent = self.extent as f32;
        let (x, y) = (x + padding, y + padding);
        [
            x as f32 / extent,
            y as f32 / extent,
            (x + width) as f32 / extent,
            (y + height) as f32 / extent,
        ]
    }

    fn flush(&mut self, queue: &wgpu::Queue) -> u64 {
        let Some(dirty) = self.dirty.take() else {
            return 0;
        };
        let stride = self.extent * self.bytes_per_pixel();
        let x = dirty.min.x as u32;
        let y = dirty.min.y as u32;
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            &self.pixels[(y * stride + x * self.bytes_per_pixel()) as usize..],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width: dirty.width() as u32,
                height: dirty.height() as u32,
                depth_or_array_layers: 1,
            },
        );
        u64::from(dirty.width() as u32 * dirty.height() as u32 * self.bytes_per_pixel())
    }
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
    collect_pages: Arc<AtomicBool>,
    serial: u64,
    revision: u64,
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
            .field("pages", &self.pages.len())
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
            collect_pages: Arc::default(),
            serial: 0,
            revision: 0,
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
    }

    pub fn clear(&mut self) {
        self.revision += 1;
        self.entries.clear();
        self.icons.clear();
        self.empty.clear();
        self.scaler = ScaleContext::new();
        self.scaler_scope = FontScope::new(0, 0);
        self.scaler_epoch = 0;
        self.pages.clear();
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
        let mut reclaimed = 0;
        for slot in &mut self.pages {
            if slot
                .as_ref()
                .is_some_and(|page| Arc::strong_count(&page.pin) == 1)
            {
                *slot = None;
                reclaimed += 1;
            }
        }
        if reclaimed > 0 {
            self.entries
                .retain(|_, entry| self.pages[entry.page as usize].is_some());
            self.icons
                .retain(|_, tile| self.pages[tile.page as usize].is_some());
            while self.pages.last().is_some_and(Option::is_none) {
                self.pages.pop();
            }
        }
        reclaimed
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
        (font_scope, glyph): (FontScope, PositionedGlyph),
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
        let [dx, dy] = if resampled { [0.0; 2] } else { raster.offset };
        let (x, subpixel_x) = if resampled {
            (glyph.x * scale, 0)
        } else {
            subpixel(glyph.x * scale + dx)
        };
        let y = (glyph.y * scale + dy).round();
        let variant = Variant {
            font_scope,
            glyph: key,
            subpixel_x,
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
            let margin = f32::from(key.size_px_q4) / 4.0 + 2.0;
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
        let mut render = Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
            Source::Bitmap(StrikeWith::BestFit),
        ]);
        let skew = source
            .skew_degrees
            .map(|skew| Transform::skew(Angle::from_degrees(skew), Angle::ZERO));
        render.transform(skew);
        let extent = PAGE_SIZE.min(device.limits().max_texture_dimension_2d);
        if extent == 0 {
            return Ok(None);
        }
        let usable = extent - 2 * glyph_padding(extent);
        let requested = f32::from(size_px_q4) / 16.0;
        let size = requested.min(usable as f32);
        let restore_scale = requested / size;
        let mut scaler = self
            .scaler
            .builder_with_id(face, scaler_id)
            .size(size)
            .hint(true)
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
                (bold, skew),
                &mut visible,
            )
        {
            return Ok(None);
        }
        let x = f32::from(variant.subpixel_x) * 0.25 / restore_scale;
        self.scratch.clear();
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
        fit_image(&mut self.scratch, usable);
        let color = self.scratch.content == Content::Color;
        if color {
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
        Ok(self.store_image(device, extent, color, bounds))
    }

    fn store_image(
        &mut self,
        device: &wgpu::Device,
        extent: u32,
        color: bool,
        bounds: Rect,
    ) -> Option<Tile> {
        let placement = self.scratch.placement;
        let padding = 2 * glyph_padding(extent);
        let size = size2(
            (placement.width + padding) as i32,
            (placement.height + padding) as i32,
        );
        let (page, allocation) = self.allocate(device, extent, size, color)?;
        let min = allocation.rectangle.min;
        let uv = self.pages[page]
            .as_mut()?
            .write((min.x as u32, min.y as u32), &self.scratch);
        Some(Tile {
            page: page as u32,
            color,
            uv,
            bounds,
        })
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
        self.reclaim_unused_pages();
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
        self.pages
            .iter_mut()
            .flatten()
            .map(|page| page.flush(queue))
            .sum()
    }
}

fn glyph_padding(extent: u32) -> u32 {
    u32::from(extent > 2)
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
    (bold, skew): (f32, Option<Transform>),
    visible: &mut impl FnMut(Rect) -> bool,
) -> bool {
    // Swash exposes bitmap placements once the strike is decoded.
    if [face.color_strikes(), face.alpha_strikes()]
        .into_iter()
        .any(|strikes| strikes.find_by_nearest_ppem(size as u16, glyph).is_some())
    {
        return true;
    }
    [
        scaler.scale_outline(glyph),
        scaler.scale_color_outline(glyph),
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
        visible(Rect::new(
            bounds.min.x - 2.0,
            -bounds.max.y - 2.0,
            bounds.width() + 4.0,
            bounds.height() + 4.0,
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
