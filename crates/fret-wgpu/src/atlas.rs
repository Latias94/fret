//! Glyph rasterization and page-local dirty uploads for the monochrome and color atlases.

use std::{fmt, sync::Arc};

use etagere::{AllocId, Allocation, BucketedAtlasAllocator, Rectangle, Size, point2, size2};
use fret_render::{FontScope, GlyphKey, PositionedGlyph, Rect};
use rustc_hash::{FxHashMap, FxHashSet};
use swash::FontRef;
use swash::scale::{
    Render, ScaleContext, Scaler, Source, StrikeWith,
    image::{Content, Image},
};
use swash::zeno::{Angle, Transform, Vector};

use crate::renderer::RenderError;

const PAGE_SIZE: u32 = 512;
const PAGES_PER_FORMAT: usize = 8;
pub(crate) const MAX_GLYPH_Q4: u16 = 254 * 16;
const MAX_EMPTY_GLYPHS: usize = 256;

/// Borrowed font face and variation instance for resolving draw-list glyph IDs.
#[derive(Debug, Clone, Copy)]
pub struct FontSource<'a> {
    pub data: &'a [u8],
    pub index: u32,
    pub normalized_coords: &'a [i16],
    pub embolden: bool,
    pub skew_degrees: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Variant {
    font_scope: FontScope,
    glyph: GlyphKey,
    subpixel: [u8; 2],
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

#[derive(Debug)]
struct Entry {
    tile: Tile,
    allocation: AllocId,
    pin: Arc<()>,
    used: u64,
}

impl Entry {
    fn touch(&mut self, serial: u64, pins: &mut Vec<Arc<()>>) -> Tile {
        if self.used != serial {
            self.used = serial;
            pins.push(Arc::clone(&self.pin));
        }
        self.tile
    }
}

struct Page {
    allocator: BucketedAtlasAllocator,
    texture: wgpu::Texture,
    pub binding: wgpu::BindGroup,
    pixels: Vec<u8>,
    extent: u32,
    color: bool,
    dirty: Option<Rectangle>,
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
        for row in 0..height as usize + 2 {
            let start = (y as usize + row) * stride + x as usize * bpp;
            let target = &mut self.pixels[start..start + row_bytes + 2 * bpp];
            if row == 0 || row == height as usize + 1 {
                target.fill(0);
            } else {
                target[..bpp].fill(0);
                target[bpp + row_bytes..].fill(0);
                let source = (row - 1) * row_bytes;
                target[bpp..bpp + row_bytes]
                    .copy_from_slice(&image.data[source..source + row_bytes]);
            }
        }
        let rect = Rectangle::new(
            point2(x as i32, y as i32),
            point2((x + width + 2) as i32, (y + height + 2) as i32),
        );
        self.dirty = Some(self.dirty.map_or(rect, |dirty| dirty.union(&rect)));
        let extent = self.extent as f32;
        [
            (x + 1) as f32 / extent,
            (y + 1) as f32 / extent,
            (x + 1 + width) as f32 / extent,
            (y + 1 + height) as f32 / extent,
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

pub(crate) struct GlyphAtlas {
    entries: FxHashMap<Variant, Entry>,
    empty: FxHashSet<Variant>,
    pages: Vec<Page>,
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
            empty: FxHashSet::default(),
            pages: Vec::new(),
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
        self.pages.len()
    }

    pub fn binding(&self, page: u32) -> &wgpu::BindGroup {
        &self.pages[page as usize].binding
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
        let position = |p, offset| {
            if resampled {
                (p * scale, 0)
            } else {
                subpixel(p * scale + offset)
            }
        };
        let (x, sub_x) = position(glyph.x, dx);
        let (y, sub_y) = position(glyph.y, dy);
        let variant = Variant {
            font_scope,
            glyph: key,
            subpixel: [sub_x, sub_y],
        };
        let place = |r: Rect| {
            Rect::new(
                (x + r.x - dx) / scale,
                (y + r.y - dy) / scale,
                r.width / scale,
                r.height / scale,
            )
        };
        if let Some(entry) = self.entries.get_mut(&variant) {
            let bounds = place(entry.tile.bounds);
            return Ok(visible(bounds).then(|| Tile {
                bounds,
                ..entry.touch(self.serial, pins)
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
        let Some(mut entry) = self.rasterize(device, variant, source, pen_clipped, visible)? else {
            return Ok(None);
        };
        let mut tile = entry.touch(self.serial, pins);
        self.entries.insert(variant, entry);
        tile.bounds = place(tile.bounds);
        Ok(Some(tile))
    }

    fn rasterize(
        &mut self,
        device: &wgpu::Device,
        variant: Variant,
        source: FontSource<'_>,
        pen_clipped: bool,
        mut visible: impl FnMut(Rect) -> bool,
    ) -> Result<Option<Entry>, RenderError> {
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
        let usable = extent.saturating_sub(2);
        let requested = f32::from(size_px_q4) / 16.0;
        let mut size = requested;
        let (p, dx, dy, restore_scale) = loop {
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
            let [x, y] = variant
                .subpixel
                .map(|v| f32::from(v) * 0.25 * (size / requested));
            self.scratch.clear();
            let rendered = render
                .offset(Vector::new(x, -y))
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
            let longest = p.width.max(p.height);
            if longest <= usable {
                // Bitmap strikes do not apply the subpixel offset while rasterizing.
                let (dx, dy) = match self.scratch.source {
                    Source::Bitmap(_) | Source::ColorBitmap(_) => (x, y),
                    _ => (0.0, 0.0),
                };
                break (p, dx, dy, requested / size);
            }
            // An unusually wide outline or strike can exceed its nominal size in pixels.
            size *= (usable as f32 / longest as f32).min(0.75);
            if size < 1.0 / 16.0 {
                return Err(RenderError::GlyphAtlasFull);
            }
        };
        let bounds = Rect::new(
            (p.left as f32 + dx) * restore_scale,
            (-(p.top as f32) + dy) * restore_scale,
            p.width as f32 * restore_scale,
            p.height as f32 * restore_scale,
        );
        if !visible(bounds) {
            return Ok(None);
        }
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
        let (page, allocation) = self.allocate(
            device,
            extent,
            size2(p.width as i32 + 2, p.height as i32 + 2),
            color,
        )?;
        let min = allocation.rectangle.min;
        let uv = self.pages[page].write((min.x as u32, min.y as u32), &self.scratch);
        Ok(Some(Entry {
            tile: Tile {
                page: page as u32,
                color,
                uv,
                bounds,
            },
            allocation: allocation.id,
            pin: Arc::new(()),
            used: 0,
        }))
    }

    fn allocate(
        &mut self,
        device: &wgpu::Device,
        extent: u32,
        size: Size,
        color: bool,
    ) -> Result<(usize, Allocation), RenderError> {
        let mut count = 0;
        for (index, page) in self
            .pages
            .iter_mut()
            .enumerate()
            .filter(|(_, p)| p.color == color)
        {
            count += 1;
            if let Some(allocation) = page.allocator.allocate(size) {
                return Ok((index, allocation));
            }
        }
        if count < PAGES_PER_FORMAT {
            let mut page = Page::new(device, &self.layout, &self.sampler, extent, color);
            let allocation = page
                .allocator
                .allocate(size)
                .ok_or(RenderError::GlyphAtlasFull)?;
            let index = self.pages.len();
            self.pages.push(page);
            return Ok((index, allocation));
        }

        // Prepared surfaces and recorded passes pin their tiles independently.
        loop {
            let oldest = self
                .entries
                .iter()
                .filter(|(_, entry)| {
                    entry.tile.color == color && Arc::strong_count(&entry.pin) == 1
                })
                .min_by_key(|(_, entry)| entry.used);
            let Some((&variant, entry)) = oldest else {
                return Err(RenderError::GlyphAtlasFull);
            };
            let (page, id) = (entry.tile.page as usize, entry.allocation);
            self.entries.remove(&variant);
            self.pages[page].allocator.deallocate(id);
            if let Some(allocation) = self.pages[page].allocator.allocate(size) {
                return Ok((page, allocation));
            }
        }
    }

    pub fn flush(&mut self, queue: &wgpu::Queue) -> u64 {
        self.pages.iter_mut().map(|page| page.flush(queue)).sum()
    }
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
    fn quarter_pixel_binning_carries_across_the_integer_origin() {
        assert_eq!(subpixel(1.89), (2.0, 0));
        assert_eq!(subpixel(-0.26), (-1.0, 3));
        assert_eq!(subpixel(0.52), (0.0, 2));
        assert_eq!(subpixel(2.25), (2.0, 1));
    }
}
