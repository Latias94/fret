use std::sync::Arc;

use etagere::{BucketedAtlasAllocator, size2};
use swash::scale::image::Image;

use super::PADDING;

pub(super) struct Page {
    pub allocator: BucketedAtlasAllocator,
    pub binding: wgpu::BindGroup,
    pub extent: u32,
    pub color: bool,
    pub pin: Arc<()>,
    pub used: u64,
    texture: wgpu::Texture,
    uploads: Uploads,
}

#[derive(Default)]
struct Uploads {
    bytes: Vec<u8>,
    regions: Vec<Region>,
    merged: Vec<u8>,
}

struct Region {
    origin: wgpu::Origin3d,
    size: wgpu::Extent3d,
    offset: usize,
}

impl Page {
    pub fn new(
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
            extent,
            color,
            uploads: Uploads::default(),
            pin: Arc::new(()),
            used: 0,
        }
    }

    pub fn touch(&mut self, serial: u64, pins: &mut Vec<Arc<()>>) {
        if self.used != serial {
            self.used = serial;
            pins.push(Arc::clone(&self.pin));
        }
    }

    pub fn is_pinned(&self) -> bool {
        Arc::strong_count(&self.pin) > 1
    }

    pub fn byte_len(&self) -> u64 {
        u64::from(self.extent).pow(2) * u64::from(bytes_per_texel(self.color))
    }

    pub fn reset(&mut self) {
        self.allocator.clear();
        self.uploads.bytes.clear();
        self.uploads.regions.clear();
    }

    pub fn write(&mut self, (x, y): (u32, u32), image: &Image) -> [u32; 2] {
        let (width, height) = (image.placement.width, image.placement.height);
        let size = wgpu::Extent3d {
            width: width + 2 * PADDING,
            height: height + 2 * PADDING,
            depth_or_array_layers: 1,
        };
        let bpp = bytes_per_texel(self.color) as usize;
        let stride = size.width as usize * bpp;
        let row_bytes = width as usize * bpp;
        let pad_bytes = PADDING as usize * bpp;
        let offset = self.uploads.bytes.len();
        // Include a transparent filter border when overwriting a recycled tile.
        self.uploads
            .bytes
            .resize(offset + stride * size.height as usize, 0);
        let top = offset + stride * PADDING as usize;
        let rows = &mut self.uploads.bytes[top..top + stride * height as usize];
        for (src, dst) in image
            .data
            .chunks_exact(row_bytes)
            .zip(rows.chunks_exact_mut(stride))
        {
            dst[pad_bytes..pad_bytes + row_bytes].copy_from_slice(src);
        }
        self.uploads.regions.push(Region {
            origin: wgpu::Origin3d { x, y, z: 0 },
            size,
            offset,
        });
        let (x, y) = (x + PADDING, y + PADDING);
        [x | (y << 16), (x + width) | ((y + height) << 16)]
    }

    pub fn flush(&mut self, queue: &wgpu::Queue) -> u64 {
        let Uploads {
            bytes,
            regions,
            merged,
        } = &mut self.uploads;
        let bpp = bytes_per_texel(self.color);
        regions
            .sort_unstable_by_key(|region| (region.origin.y, region.size.height, region.origin.x));
        let mut remaining = &regions[..];
        while let Some((first, tail)) = remaining.split_first() {
            let mut size = first.size;
            let mut count = 1;
            for next in tail {
                if next.origin.y != first.origin.y
                    || next.size.height != size.height
                    || next.origin.x != first.origin.x + size.width
                {
                    break;
                }
                size.width += next.size.width;
                count += 1;
            }
            let stride = size.width * bpp;
            let len = (stride * size.height) as usize;
            let payload = if count == 1 {
                &bytes[first.offset..first.offset + len]
            } else {
                merged.resize(len, 0);
                let mut x = 0;
                for tile in &remaining[..count] {
                    let tile_stride = (tile.size.width * bpp) as usize;
                    for row in 0..size.height as usize {
                        let src = tile.offset + row * tile_stride;
                        let dst = row * stride as usize + x;
                        merged[dst..dst + tile_stride]
                            .copy_from_slice(&bytes[src..src + tile_stride]);
                    }
                    x += tile_stride;
                }
                &merged[..]
            };
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.texture,
                    mip_level: 0,
                    origin: first.origin,
                    aspect: wgpu::TextureAspect::All,
                },
                payload,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
                size,
            );
            remaining = &remaining[count..];
        }
        let count = bytes.len() as u64;
        bytes.clear();
        regions.clear();
        merged.clear();
        count
    }
}

pub(super) fn bytes_per_texel(color: bool) -> u32 {
    if color { 4 } else { 1 }
}
