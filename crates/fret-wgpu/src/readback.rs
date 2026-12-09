//! Blocking readback for native offscreen RGBA8 targets.

use std::{sync::mpsc, time::Duration};

const TIMEOUT: Duration = Duration::from_secs(10);

/// Errors from validating an offscreen target or reading its raw pixels.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ReadbackError {
    /// The current target cannot perform blocking readback.
    #[error("blocking RGBA8 readback requires a native target")]
    UnsupportedPlatform,
    /// The requested extent or staging buffer size exceeds the supported range.
    #[error("invalid RGBA8 readback size {0:?}")]
    Size([u32; 2]),
    /// The source does not match the required texture properties or the validated extent.
    #[error(
        "expected a single-layer, single-sample 2D RGBA8 texture of size {0:?} with COPY_SRC usage"
    )]
    SourceTexture([u32; 2]),
    /// The device failed while polling for completion.
    #[error(transparent)]
    Poll(#[from] wgpu::PollError),
    /// Mapping the readback buffer failed.
    #[error(transparent)]
    Map(#[from] wgpu::BufferAsyncError),
    /// The mapping callback timed out or disconnected.
    #[error(transparent)]
    Callback(#[from] mpsc::RecvTimeoutError),
    /// The mapped pixel range could not be read.
    #[error(transparent)]
    ReadPixels(#[from] wgpu::MapRangeError),
}

/// A checked copy layout for reading one native offscreen texture.
#[derive(Debug)]
pub struct Rgba8Readback {
    extent: wgpu::Extent3d,
    row_bytes: u32,
    stride: u32,
}

impl Rgba8Readback {
    /// Checks the extent and staging size against the device limits before allocating a target.
    /// Blocking reads are available on native targets.
    pub fn new(size: [u32; 2], limits: &wgpu::Limits) -> Result<Self, ReadbackError> {
        if cfg!(target_arch = "wasm32") {
            return Err(ReadbackError::UnsupportedPlatform);
        }
        let [width, height] = size;
        if size.contains(&0) || width.max(height) > limits.max_texture_dimension_2d {
            return Err(ReadbackError::Size(size));
        }
        let row_bytes = width.checked_mul(4).ok_or(ReadbackError::Size(size))?;
        let stride = row_bytes
            .checked_next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            .ok_or(ReadbackError::Size(size))?;
        let readback = Self {
            extent: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            row_bytes,
            stride,
        };
        if readback.buffer_size() > limits.max_buffer_size.min(isize::MAX as u64) {
            return Err(ReadbackError::Size(size));
        }
        Ok(readback)
    }

    /// Returns the validated offscreen target extent.
    pub fn extent(&self) -> wgpu::Extent3d {
        self.extent
    }

    /// Appends the base-level copy to `encoder`, submits it, and reads the tightly packed rows.
    /// The texture must use `Rgba8Unorm` or `Rgba8UnormSrgb` on the device used to check
    /// the layout. The result preserves the stored channel values, including premultiplied RGB.
    pub fn read(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        mut encoder: wgpu::CommandEncoder,
        texture: &wgpu::Texture,
    ) -> Result<Vec<u8>, ReadbackError> {
        if texture.size() != self.extent
            || texture.dimension() != wgpu::TextureDimension::D2
            || texture.sample_count() != 1
            || !matches!(
                texture.format(),
                wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb
            )
            || !texture.usage().contains(wgpu::TextureUsages::COPY_SRC)
        {
            return Err(ReadbackError::SourceTexture([
                self.extent.width,
                self.extent.height,
            ]));
        }
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fret RGBA8 readback"),
            size: self.buffer_size(),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.stride),
                    rows_per_image: None,
                },
            },
            self.extent,
        );
        let submission = queue.submit([encoder.finish()]);
        let (send, receive) = mpsc::sync_channel(1);
        buffer.map_async(wgpu::MapMode::Read, .., move |result| {
            let _ = send.send(result);
        });
        device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(TIMEOUT),
        })?;
        receive.recv_timeout(TIMEOUT)??;
        let bytes = {
            let mapped = buffer.get_mapped_range(..)?;
            self.pack_rows(&mapped)
        };
        buffer.unmap();
        Ok(bytes)
    }

    fn buffer_size(&self) -> u64 {
        u64::from(self.stride) * u64::from(self.extent.height)
    }

    fn pack_rows(&self, mapped: &[u8]) -> Vec<u8> {
        let row_bytes = self.row_bytes as usize;
        let mut bytes = Vec::with_capacity(row_bytes * self.extent.height as usize);
        for row in mapped.chunks_exact(self.stride as usize) {
            bytes.extend_from_slice(&row[..row_bytes]);
        }
        bytes
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    const SIZE: [u32; 2] = [3, 2];
    const PIXELS: [[u8; 4]; 6] = [
        [188, 137, 0, 128],
        [0, 137, 99, 64],
        [20, 30, 40, 0],
        [11, 22, 33, 255],
        [29, 30, 31, 200],
        [8, 7, 6, 5],
    ];

    #[test]
    fn rgba8_readback_strips_padding_without_altering_channels() {
        let readback = Rgba8Readback::new(SIZE, &wgpu::Limits::default()).unwrap();
        let mut padded = [0xab; 512];
        padded[..12].copy_from_slice(PIXELS[..3].as_flattened());
        padded[256..268].copy_from_slice(PIXELS[3..].as_flattened());
        assert_eq!(readback.pack_rows(&padded), PIXELS.as_flattened());
    }

    #[test]
    fn rgba8_readback_checks_padded_size_and_row_overflow() {
        let limits = wgpu::Limits {
            max_texture_dimension_2d: u32::MAX,
            max_buffer_size: 511,
            ..Default::default()
        };
        for size in [[0, 1], SIZE, [u32::MAX / 4 + 2, 1], [u32::MAX / 4, 1]] {
            assert!(matches!(
                Rgba8Readback::new(size, &limits),
                Err(ReadbackError::Size(rejected)) if rejected == size
            ));
        }
        assert!(Rgba8Readback::new([3, 1], &limits).is_ok());
    }

    #[test]
    fn rgba8_readback_submits_caller_commands_and_preserves_gpu_bytes() {
        let instance = wgpu::Instance::default();
        let (device, queue) =
            match pollster::block_on(instance.request_adapter(&Default::default())) {
                Ok(adapter) => pollster::block_on(adapter.request_device(&Default::default()))
                    .expect("readback device"),
                Err(error) => {
                    eprintln!("GPU unavailable ({error}); validating readback commands with NOOP");
                    wgpu::Device::noop(&Default::default())
                }
            };
        let readback = Rgba8Readback::new(SIZE, &device.limits()).unwrap();
        let make_texture = || {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some("RGBA8 readback test texture"),
                size: readback.extent(),
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let upload = make_texture();
        let target = make_texture();
        queue.write_texture(
            upload.as_image_copy(),
            PIXELS.as_flattened(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(12),
                rows_per_image: None,
            },
            readback.extent(),
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_texture(
            upload.as_image_copy(),
            target.as_image_copy(),
            readback.extent(),
        );
        let bytes = readback.read(&device, &queue, encoder, &target).unwrap();
        assert_eq!(bytes.len(), PIXELS.as_flattened().len());
        if device.adapter_info().backend != wgpu::Backend::Noop {
            assert_eq!(bytes, PIXELS.as_flattened());
        }
    }
}
