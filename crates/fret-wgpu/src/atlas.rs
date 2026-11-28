//! Glyph rasterization and page-local dirty uploads for the monochrome and color atlases.

use std::{fmt, sync::Arc};

use etagere::{AllocId, Allocation, BucketedAtlasAllocator, Rectangle, Size, point2, size2};
use fret_render::{GlyphKey, PositionedGlyph, Rect};
use rustc_hash::FxHashMap;
use swash::scale::{
    Render, ScaleContext, Source, StrikeWith,
    image::{Content, Image},
};
use swash::zeno::{Angle, Transform, Vector};
use swash::{CacheKey, FontRef};

use crate::renderer::RenderError;

const PAGE_SIZE: u32 = 512;
const PAGES_PER_FORMAT: usize = 8;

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
struct CachedTile {
    tile: Tile,
    allocation: AllocId,
    pin: Arc<()>,
}

#[derive(Debug)]
struct Entry {
    tile: Option<CachedTile>,
    used: u64,
}

impl Entry {
    fn touch(&mut self, serial: u64, pins: &mut Vec<Arc<()>>) -> Option<Tile> {
        let tile = self.tile.as_ref()?;
        if self.used != serial {
            self.used = serial;
            pins.push(Arc::clone(&tile.pin));
        }
        Some(tile.tile)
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
    pages: Vec<Page>,
    serial: u64,
    scaler: ScaleContext,
    face_keys: FxHashMap<u32, CacheKey>,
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
            pages: Vec::new(),
            serial: 0,
            scaler: ScaleContext::new(),
            face_keys: FxHashMap::default(),
            scratch: Image::new(),
            layout: layout.clone(),
            sampler: sampler.clone(),
        }
    }

    pub fn begin_frame(&mut self) {
        self.serial += 1;
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.face_keys.clear();
        self.pages.clear();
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
        glyph: PositionedGlyph,
        raster: GlyphRaster,
        fonts: &impl Fn(u32) -> Option<FontSource<'a>>,
        pins: &mut Vec<Arc<()>>,
    ) -> Result<Option<Tile>, RenderError> {
        let mut key = glyph.key;
        if key.size_px_q4 == 0 {
            return Ok(None);
        }
        let mut scale = raster.scale;
        if raster.zoom != 1.0 {
            let base = f32::from(key.size_px_q4);
            key.size_px_q4 = (base * raster.zoom).round().clamp(1.0, f32::from(u16::MAX)) as u16;
            scale *= f32::from(key.size_px_q4) / base;
        }
        let [dx, dy] = raster.offset;
        let (x, sub_x) = subpixel(glyph.x * scale + dx);
        let (y, sub_y) = subpixel(glyph.y * scale + dy);
        let variant = Variant {
            glyph: key,
            subpixel: [sub_x, sub_y],
        };
        let tile = if let Some(entry) = self.entries.get_mut(&variant) {
            entry.touch(self.serial, pins)
        } else {
            let mut entry = self.rasterize(device, variant, fonts)?;
            let tile = entry.touch(self.serial, pins);
            self.entries.insert(variant, entry);
            tile
        };
        Ok(tile.map(|mut tile| {
            let r = &mut tile.bounds;
            r.x = (x + r.x - dx) / scale;
            r.y = (y + r.y - dy) / scale;
            r.width /= scale;
            r.height /= scale;
            tile
        }))
    }

    fn rasterize<'a>(
        &mut self,
        device: &wgpu::Device,
        variant: Variant,
        fonts: &impl Fn(u32) -> Option<FontSource<'a>>,
    ) -> Result<Entry, RenderError> {
        let GlyphKey {
            font_id,
            glyph_id,
            size_px_q4,
        } = variant.glyph;
        let source = fonts(font_id).ok_or(RenderError::MissingFont(font_id))?;
        let mut face = FontRef::from_index(source.data, source.index as usize)
            .ok_or(RenderError::InvalidFont(font_id))?;
        face.key = *self.face_keys.entry(font_id).or_insert(face.key);
        let size = f32::from(size_px_q4) / 16.0;
        let mut scaler = self
            .scaler
            .builder(face)
            .size(size)
            .hint(true)
            .normalized_coords(source.normalized_coords.iter())
            .build();
        let [x, y] = variant.subpixel.map(|v| f32::from(v) * 0.25);
        self.scratch.clear();
        let rendered = Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
            Source::Bitmap(StrikeWith::BestFit),
        ])
        .offset(Vector::new(x, -y))
        .embolden(if source.embolden { size / 32.0 } else { 0.0 })
        .transform(
            source
                .skew_degrees
                .map(|skew| Transform::skew(Angle::from_degrees(skew), Angle::ZERO)),
        )
        .render_into(&mut scaler, glyph_id, &mut self.scratch);
        let p = self.scratch.placement;
        let mut entry = Entry {
            tile: None,
            used: 0,
        };
        if rendered && p.width > 0 && p.height > 0 {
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
            let size = size2(p.width as i32 + 2, p.height as i32 + 2);
            let (page, allocation) = self.allocate(device, size, color)?;
            let min = allocation.rectangle.min;
            let uv = self.pages[page].write((min.x as u32, min.y as u32), &self.scratch);
            // Swash offsets outlines during rasterization. Bitmap strikes use sampled placement.
            let (dx, dy) = match self.scratch.source {
                Source::Bitmap(_) | Source::ColorBitmap(_) => (x, y),
                _ => (0.0, 0.0),
            };
            let bounds = Rect::new(
                p.left as f32 + dx,
                -(p.top as f32) + dy,
                p.width as f32,
                p.height as f32,
            );
            entry.tile = Some(CachedTile {
                tile: Tile {
                    page: page as u32,
                    color,
                    uv,
                    bounds,
                },
                allocation: allocation.id,
                pin: Arc::new(()),
            });
        }
        Ok(entry)
    }

    fn allocate(
        &mut self,
        device: &wgpu::Device,
        size: Size,
        color: bool,
    ) -> Result<(usize, Allocation), RenderError> {
        let limit = device.limits().max_texture_dimension_2d;
        let required = size.width.max(size.height) as u32;
        if required > limit {
            return Err(RenderError::GlyphAtlasFull);
        }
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
            let extent = required.next_power_of_two().max(PAGE_SIZE).min(limit);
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
                .filter_map(|(&variant, entry)| {
                    let tile = entry.tile.as_ref()?;
                    let page = tile.tile.page as usize;
                    (Arc::strong_count(&tile.pin) == 1
                        && tile.tile.color == color
                        && self.pages[page].extent >= required)
                        .then_some((variant, entry.used, page, tile.allocation))
                })
                .min_by_key(|&(_, used, _, _)| used);
            let Some((variant, _, page, id)) = oldest else {
                return Err(RenderError::GlyphAtlasFull);
            };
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

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn full_atlas_evicts_the_oldest_tile_and_pins_current_tiles() {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, _) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        let layout = crate::renderer::texture_layout(&device);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let mut atlas = GlyphAtlas::new(&layout, &sampler);
        // Each allocation fills more than half the page in both dimensions.
        let half = PAGE_SIZE as i32 / 2 + 1;
        let size = size2(half, half);
        let key = |glyph_id| Variant {
            glyph: GlyphKey {
                glyph_id,
                ..Default::default()
            },
            subpixel: [0, 0],
        };
        let insert = |atlas: &mut GlyphAtlas, index| {
            let (page, allocation) = atlas.allocate(&device, size, false).unwrap();
            let tile = Tile {
                page: page as u32,
                color: false,
                uv: [0.0; 4],
                bounds: Rect::default(),
            };
            atlas.entries.insert(
                key(index),
                Entry {
                    tile: Some(CachedTile {
                        tile,
                        allocation: allocation.id,
                        pin: Arc::new(()),
                    }),
                    used: atlas.serial,
                },
            );
            page
        };
        for index in 0..PAGES_PER_FORMAT as u16 {
            atlas.begin_frame();
            assert_eq!(insert(&mut atlas, index), index as usize);
        }
        let first_surface = Arc::clone(&atlas.entries[&key(0)].tile.as_ref().unwrap().pin);
        assert_eq!(insert(&mut atlas, PAGES_PER_FORMAT as u16), 1);
        assert!(atlas.entries.contains_key(&key(0)));
        assert!(!atlas.entries.contains_key(&key(1)));
        drop(first_surface);
        assert_eq!(insert(&mut atlas, PAGES_PER_FORMAT as u16 + 1), 0);
        let pins: Vec<_> = atlas
            .entries
            .values()
            .map(|entry| Arc::clone(&entry.tile.as_ref().unwrap().pin))
            .collect();
        assert_eq!(pins.len(), PAGES_PER_FORMAT);
        assert!(matches!(
            atlas.allocate(&device, size, false),
            Err(RenderError::GlyphAtlasFull)
        ));
    }
}
