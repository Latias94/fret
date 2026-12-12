//! Checked RGBA8 readback for offscreen targets.

use std::{sync::mpsc, time::Duration};

use crate::staging::{MapState, MapStatus};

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
    /// All of the asynchronous queue's slots are in use.
    #[error("asynchronous readback queue is full")]
    QueueFull,
    /// Asynchronous mapping failed or the copy encoder was discarded.
    #[error("asynchronous readback mapping failed")]
    MapFailed,
    /// The queue is bound to the device used for its first copy.
    #[error("asynchronous readback queue belongs to a different device")]
    ForeignDevice,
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
        Self::checked_layout(size, limits)
    }

    fn checked_layout(size: [u32; 2], limits: &wgpu::Limits) -> Result<Self, ReadbackError> {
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
        self.validate_source(texture)?;
        let buffer = self.create_buffer(device);
        self.copy(&mut encoder, texture, &buffer);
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
        self.read_mapped(&buffer)
    }

    fn validate_source(&self, texture: &wgpu::Texture) -> Result<(), ReadbackError> {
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
        Ok(())
    }

    fn create_buffer(&self, device: &wgpu::Device) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fret RGBA8 readback"),
            size: self.buffer_size(),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
    }

    fn copy(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
        buffer: &wgpu::Buffer,
    ) {
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.stride),
                    rows_per_image: None,
                },
            },
            self.extent,
        );
    }

    fn read_mapped(&self, buffer: &wgpu::Buffer) -> Result<Vec<u8>, ReadbackError> {
        let bytes = buffer
            .get_mapped_range(..self.buffer_size())
            .map(|mapped| self.pack_rows(&mapped));
        buffer.unmap();
        Ok(bytes?)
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

/// Identifies the copy associated with one asynchronous readback result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReadbackTicket(u64);

/// Bounded, non-blocking readback queue with one reusable buffer per slot.
/// Ready results occupy a slot until taken. Recreate the queue after device loss.
#[derive(Debug)]
pub struct AsyncReadbackQueue {
    device: Option<wgpu::Device>,
    capacity: usize,
    next_ticket: u64,
    slots: Vec<ReadbackSlot>,
}

#[derive(Debug, Default)]
struct ReadbackSlot {
    buffer: Option<wgpu::Buffer>,
    map: MapStatus,
    pending: Option<(ReadbackTicket, Rgba8Readback)>,
}

impl AsyncReadbackQueue {
    /// Creates a queue admitting at most `capacity` outstanding copies. Storage is lazy.
    pub fn new(capacity: usize) -> Self {
        Self {
            device: None,
            capacity,
            next_ticket: 0,
            slots: Vec::new(),
        }
    }

    /// Encodes a copy from a single-sample RGBA8 texture of the requested extent.
    /// Submit this encoder to start mapping, or discard it to cancel the ticket.
    pub fn enqueue_copy(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
        extent: [u32; 2],
    ) -> Result<ReadbackTicket, ReadbackError> {
        self.check_device(device)?;
        let free = self.slots.iter().position(|slot| slot.pending.is_none());
        if free.is_none() && self.slots.len() == self.capacity {
            return Err(ReadbackError::QueueFull);
        }
        let layout = Rgba8Readback::checked_layout(extent, &device.limits())?;
        layout.validate_source(texture)?;
        self.device.get_or_insert_with(|| device.clone());
        let index = free.unwrap_or(self.slots.len());
        if index == self.slots.len() {
            self.slots.push(ReadbackSlot::default());
        }
        let slot = &mut self.slots[index];
        let needed = layout.buffer_size();
        if slot
            .buffer
            .as_ref()
            .is_some_and(|buffer| buffer.size() < needed)
        {
            slot.buffer = None;
        }
        let buffer = slot
            .buffer
            .get_or_insert_with(|| layout.create_buffer(device));
        layout.copy(encoder, texture, buffer);
        encoder.map_buffer_on_submit(buffer, wgpu::MapMode::Read, ..needed, slot.map.request());
        let ticket = ReadbackTicket(self.next_ticket);
        self.next_ticket = self.next_ticket.wrapping_add(1);
        slot.pending = Some((ticket, layout));
        Ok(ticket)
    }

    /// Polls once without waiting and returns the number of completed tickets, including failures.
    pub fn poll_ready(&mut self, device: &wgpu::Device) -> Result<usize, ReadbackError> {
        self.check_device(device)?;
        device.poll(wgpu::PollType::Poll)?;
        Ok(self
            .slots
            .iter()
            .filter(|slot| slot.pending.is_some() && slot.map.state() != MapState::Waiting)
            .count())
    }

    /// Takes one completed ticket and its tightly packed RGBA8 pixels or mapping error.
    /// Can return a later ticket while earlier copies are still waiting for submission.
    pub fn try_take(&mut self) -> Option<(ReadbackTicket, Result<Vec<u8>, ReadbackError>)> {
        let slot = self
            .slots
            .iter_mut()
            .find(|slot| slot.pending.is_some() && slot.map.state() != MapState::Waiting)?;
        let (ticket, layout) = slot.pending.take()?;
        let result = if slot.map.state() == MapState::Ready {
            slot.buffer
                .as_ref()
                .ok_or(ReadbackError::MapFailed)
                .and_then(|buffer| layout.read_mapped(buffer))
        } else {
            Err(ReadbackError::MapFailed)
        };
        if result.is_err() {
            slot.buffer = None;
        }
        Some((ticket, result))
    }

    fn check_device(&self, device: &wgpu::Device) -> Result<(), ReadbackError> {
        if self.device.as_ref().is_some_and(|bound| bound != device) {
            return Err(ReadbackError::ForeignDevice);
        }
        Ok(())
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

    fn rgba8_texture(device: &wgpu::Device, [width, height]: [u32; 2]) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("readback test texture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    }

    #[test]
    fn async_queue_rejects_bad_extents_and_caps_outstanding_tickets() {
        let (device, queue) = wgpu::Device::noop(&Default::default());
        let texture = rgba8_texture(&device, SIZE);
        let mut copies = AsyncReadbackQueue::new(1);
        let mut encoder = device.create_command_encoder(&Default::default());
        assert!(matches!(
            copies.enqueue_copy(&device, &mut encoder, &texture, [0, 2]),
            Err(ReadbackError::Size(_))
        ));
        assert!(matches!(
            copies.enqueue_copy(&device, &mut encoder, &texture, [1, 2]),
            Err(ReadbackError::SourceTexture(_))
        ));
        let ticket = copies
            .enqueue_copy(&device, &mut encoder, &texture, SIZE)
            .unwrap();
        assert!(copies.try_take().is_none());
        assert_eq!(copies.poll_ready(&device).unwrap(), 0);
        let mut second = device.create_command_encoder(&Default::default());
        assert!(matches!(
            copies.enqueue_copy(&device, &mut second, &texture, SIZE),
            Err(ReadbackError::QueueFull)
        ));
        drop(encoder);
        assert!(
            matches!(copies.try_take(), Some((found, Err(ReadbackError::MapFailed))) if found == ticket)
        );
        let ticket = copies
            .enqueue_copy(&device, &mut second, &texture, SIZE)
            .unwrap();
        queue.submit([second.finish()]);
        assert_eq!(copies.poll_ready(&device).unwrap(), 1);
        let (found, pixels) = copies.try_take().unwrap();
        assert_eq!(found, ticket);
        assert_eq!(pixels.unwrap().len(), PIXELS.as_flattened().len());
    }

    #[test]
    fn async_queue_can_be_dropped_before_submission_or_while_mapping() {
        let (device, queue) = wgpu::Device::noop(&Default::default());
        let texture = rgba8_texture(&device, SIZE);
        for submit_first in [false, true] {
            let mut copies = AsyncReadbackQueue::new(1);
            let mut encoder = device.create_command_encoder(&Default::default());
            copies
                .enqueue_copy(&device, &mut encoder, &texture, SIZE)
                .unwrap();
            let buffer = encoder.finish();
            if submit_first {
                queue.submit([buffer]);
                drop(copies);
            } else {
                drop(copies);
                queue.submit([buffer]);
            }
            device.poll(wgpu::PollType::Poll).unwrap();
        }
    }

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
