use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use etagere::{Allocation, BucketedAtlasAllocator, Size, size2};
use fret_render::raster::RasterImage;

use super::{IconVariant, PADDING, Variant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PageKind {
    Coverage,
    Color,
    Distance,
}

impl PageKind {
    pub fn layers(self, device: &wgpu::Device) -> u32 {
        match self {
            Self::Distance => 4.min(device.limits().max_texture_array_layers),
            _ => 1,
        }
    }

    pub fn bytes_per_texel(self) -> u32 {
        if self == Self::Color { 4 } else { 1 }
    }
}

pub(super) struct Page {
    allocators: Vec<BucketedAtlasAllocator>,
    pub(super) glyphs: Vec<Variant>,
    pub(super) icons: Vec<IconVariant>,
    pub binding: wgpu::BindGroup,
    pub extent: u32,
    pub kind: PageKind,
    pub pin: Arc<PageLease>,
    pub used: u64,
    texture: wgpu::Texture,
    uploads: Uploads,
}

#[derive(Debug, Default)]
pub(super) struct PageLease(AtomicBool);

impl PageLease {
    pub fn retire(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn reuse(&self) {
        self.0.store(false, Ordering::Relaxed);
    }

    pub fn is_retired(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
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
        kind: PageKind,
    ) -> Self {
        let layers = kind.layers(device);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Fret glyph atlas page"),
            size: wgpu::Extent3d {
                width: extent,
                height: extent,
                depth_or_array_layers: layers,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: if kind == PageKind::Color {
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
            &texture.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(if kind == PageKind::Distance {
                    wgpu::TextureViewDimension::D2Array
                } else {
                    wgpu::TextureViewDimension::D2
                }),
                ..Default::default()
            }),
        );
        Self {
            allocators: (0..layers)
                .map(|_| BucketedAtlasAllocator::new(size2(extent as i32, extent as i32)))
                .collect(),
            glyphs: Vec::new(),
            icons: Vec::new(),
            texture,
            binding,
            extent,
            kind,
            uploads: Uploads::default(),
            pin: Arc::default(),
            used: 0,
        }
    }

    pub fn touch(&mut self, serial: u64) -> Option<Arc<PageLease>> {
        if std::mem::replace(&mut self.used, serial) == serial {
            return None;
        }
        self.pin.reuse();
        Some(Arc::clone(&self.pin))
    }

    pub fn is_pinned(&self) -> bool {
        Arc::strong_count(&self.pin) > 1
    }

    pub fn is_cold(&self, serial: u64) -> bool {
        self.used != serial && !self.is_pinned()
    }

    pub fn byte_len(&self) -> u64 {
        u64::from(self.extent).pow(2)
            * u64::from(self.kind.bytes_per_texel() * self.texture.depth_or_array_layers())
    }

    pub fn allocate(&mut self, size: Size) -> Option<(u32, Allocation)> {
        self.allocators
            .iter_mut()
            .enumerate()
            .find_map(|(layer, allocator)| {
                allocator.allocate(size).map(|rect| (layer as u32, rect))
            })
    }

    pub fn reset(&mut self) {
        self.pin.reuse();
        self.allocators
            .iter_mut()
            .for_each(BucketedAtlasAllocator::clear);
        self.uploads_submitted();
    }

    pub fn write(&mut self, [x, y, z]: [u32; 3], image: &RasterImage) -> [u32; 2] {
        let (width, height) = (image.placement.width, image.placement.height);
        let size = wgpu::Extent3d {
            width: width + 2 * PADDING,
            height: height + 2 * PADDING,
            depth_or_array_layers: 1,
        };
        let bpp = self.kind.bytes_per_texel() as usize;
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
            origin: wgpu::Origin3d { x, y, z },
            size,
            offset,
        });
        let (x, y) = (x + PADDING, y + PADDING);
        [x | (y << 16), (x + width) | ((y + height) << 16)]
    }

    pub fn stage(
        &mut self,
        upload: &mut impl FnMut(
            wgpu::TexelCopyTextureInfo<'_>,
            wgpu::Extent3d,
            u32,
            &[u8],
        ) -> Result<(), crate::RenderError>,
    ) -> Result<u64, crate::RenderError> {
        let Uploads {
            bytes,
            regions,
            merged,
        } = &mut self.uploads;
        let bpp = self.kind.bytes_per_texel();
        regions.sort_unstable_by_key(|region| {
            (
                region.origin.z,
                region.origin.y,
                region.size.height,
                region.origin.x,
            )
        });
        let mut remaining = &regions[..];
        while let Some((first, tail)) = remaining.split_first() {
            let mut size = first.size;
            let mut count = 1;
            for next in tail {
                if next.origin.z != first.origin.z
                    || next.origin.y != first.origin.y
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
            upload(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.texture,
                    mip_level: 0,
                    origin: first.origin,
                    aspect: wgpu::TextureAspect::All,
                },
                size,
                stride,
                payload,
            )?;
            remaining = &remaining[count..];
        }
        Ok(bytes.len() as u64)
    }

    pub fn uploads_submitted(&mut self) {
        self.uploads.bytes.clear();
        self.uploads.regions.clear();
        self.uploads.merged.clear();
    }
}
