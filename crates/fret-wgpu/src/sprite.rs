//! Upload straight-alpha sRGB sprite pixels for linear-premultiplied sampling.

use fret_render::{AlphaMode, Color, ColorTransfer};

use crate::{ExternalTextureDesc, TextureSamplerDesc};

/// An invalid static sprite extent, mip count, or RGBA8 payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SpriteUploadError {
    /// A texture dimension is zero or exceeds the upload limit.
    #[error("sprite extent must be nonzero and fit the device")]
    Extent,
    /// The number of supplied levels does not fit the mip chain.
    #[error("sprite needs at least one mip and at most {max} mips")]
    MipCount {
        /// Maximum mip count for the requested texture extent.
        max: u32,
    },
    /// One level has the wrong byte length for its extent.
    #[error("sprite mip {level} must contain {expected} tightly packed RGBA8 bytes")]
    PixelCount {
        /// Zero-based mip index, with zero the largest level.
        level: usize,
        /// Required number of tightly packed RGBA8 bytes at that level.
        expected: u64,
    },
}

/// Uploads tightly packed, straight-alpha sRGB RGBA8 levels, largest first.
/// Each level is premultiplied in linear space before sRGB encoding. The resulting
/// view decodes in hardware, so bilinear and trilinear filters interpolate premultiplied light.
/// Supply any prefiltered levels with the same alpha and transfer convention as level zero.
pub fn upload_srgb_sprite(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: Option<&str>,
    size: [u32; 2],
    levels: &[&[u8]],
    sampler: TextureSamplerDesc,
) -> Result<ExternalTextureDesc, SpriteUploadError> {
    let limit = device.limits().max_texture_dimension_2d;
    if size
        .into_iter()
        .any(|n| !(1..=limit.min(u32::MAX / 4)).contains(&n))
    {
        return Err(SpriteUploadError::Extent);
    }
    let max = size[0].max(size[1]).ilog2() + 1;
    if levels.is_empty() || levels.len() > max as usize {
        return Err(SpriteUploadError::MipCount { max });
    }
    let mip_extent = |level: usize| size.map(|n| (n >> level).max(1));
    for (level, rgba) in levels.iter().enumerate() {
        let [width, height] = mip_extent(level);
        let expected = u64::from(width) * u64::from(height) * 4;
        if expected != rgba.len() as u64 {
            return Err(SpriteUploadError::PixelCount { level, expected });
        }
    }

    let [width, height] = size;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label,
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: levels.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let srgb: [f32; 256] = std::array::from_fn(|i| Color::from_srgb8(i as u8, 0, 0, 255).r);
    let mut upload = Vec::new();
    for (level, rgba) in levels.iter().enumerate() {
        let [width, height] = mip_extent(level);
        upload.clear();
        upload.extend_from_slice(rgba);
        for pixel in upload.as_chunks_mut::<4>().0 {
            match pixel[3] {
                0 => pixel[..3].fill(0),
                255 => {}
                alpha => {
                    let alpha = f32::from(alpha) / 255.0;
                    for channel in &mut pixel[..3] {
                        *channel = encode_srgb8(srgb[usize::from(*channel)] * alpha);
                    }
                }
            }
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                mip_level: level as u32,
                ..texture.as_image_copy()
            },
            &upload,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }
    Ok(ExternalTextureDesc::from_texture(
        texture,
        ColorTransfer::Linear,
        AlphaMode::Premultiplied,
        sampler,
    ))
}

fn encode_srgb8(linear: f32) -> u8 {
    let encoded = if linear <= 0.003_130_8 {
        12.92 * linear
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    (255.0 * encoded).round() as u8
}
