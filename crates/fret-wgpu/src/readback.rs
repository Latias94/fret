//! Checked RGBA8 readback for offscreen targets.

use std::{sync::mpsc, time::Duration};

use crate::staging::{MapState, MapStatus, poll_device};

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
    /// The queue is bound to the device used for its first copy. Device equality
    /// is a best-effort check within a single wgpu instance.
    #[error("asynchronous readback queue belongs to a different device")]
    ForeignDevice,
    /// The caller rejected the submission containing the copy.
    #[error("asynchronous readback submission rejected")]
    SubmissionRejected,
    /// The device was lost before the ticket was taken.
    #[error("asynchronous readback device lost")]
    DeviceLost,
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

/// Identifies a copy within the queue that issued the ticket.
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
    lost: bool,
}

#[derive(Debug, Default)]
struct ReadbackSlot {
    buffer: Option<wgpu::Buffer>,
    map: MapStatus,
    pending: Option<PendingCopy>,
}

#[derive(Debug)]
struct PendingCopy {
    ticket: ReadbackTicket,
    layout: Rgba8Readback,
    submission: CopySubmission,
}

#[derive(Debug, PartialEq, Eq)]
enum CopySubmission {
    Unconfirmed,
    Confirmed,
    Rejected,
}

impl ReadbackSlot {
    fn ready_ticket(&self, lost: bool) -> Option<ReadbackTicket> {
        let pending = self.pending.as_ref()?;
        (lost
            || pending.submission == CopySubmission::Rejected
            || self.map.state() == MapState::Abandoned
            || (pending.submission == CopySubmission::Confirmed
                && self.map.state() != MapState::Waiting))
            .then_some(pending.ticket)
    }
}

impl AsyncReadbackQueue {
    /// Creates a queue admitting at most `capacity` outstanding copies. Storage is lazy.
    pub fn new(capacity: usize) -> Self {
        Self {
            device: None,
            capacity,
            next_ticket: 0,
            slots: Vec::new(),
            lost: false,
        }
    }

    /// Encodes a copy from a single-sample RGBA8 texture of the requested extent.
    /// Confirm an accepted submission with [`Self::confirm_submitted`]. A submission
    /// index or a successful map alone does not prove the copy ran. Reject a failed
    /// submission with [`Self::reject_submission`]. Discarding the encoder cancels the map.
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
        slot.pending = Some(PendingCopy {
            ticket,
            layout,
            submission: CopySubmission::Unconfirmed,
        });
        Ok(ticket)
    }

    /// Confirms that the encoder for `ticket` was accepted. Call after checking submission
    /// errors, for example with [`crate::submit_checked`]. Returns whether it was pending.
    pub fn confirm_submitted(&mut self, ticket: ReadbackTicket) -> bool {
        self.resolve_submission(ticket, CopySubmission::Confirmed)
    }

    /// Settles `ticket` as rejected. Its buffer will never be reused, even if a deferred
    /// map callback reports success after the rejection.
    pub fn reject_submission(&mut self, ticket: ReadbackTicket) -> bool {
        self.resolve_submission(ticket, CopySubmission::Rejected)
    }

    /// Cancels this copy. Discard the unsubmitted encoder before calling this.
    pub fn abort_unsubmitted(&mut self, ticket: ReadbackTicket) -> bool {
        self.reject_submission(ticket)
    }

    fn resolve_submission(&mut self, ticket: ReadbackTicket, outcome: CopySubmission) -> bool {
        if self.lost {
            return false;
        }
        for slot in &mut self.slots {
            if let Some(pending) = &mut slot.pending
                && pending.ticket == ticket
                && pending.submission == CopySubmission::Unconfirmed
            {
                if outcome == CopySubmission::Rejected {
                    slot.buffer = None;
                }
                pending.submission = outcome;
                return true;
            }
        }
        false
    }

    /// Discards all buffer storage and settles outstanding tickets as `DeviceLost`.
    /// Call this when the host observes device loss, including on the web.
    pub fn mark_device_lost(&mut self) {
        self.lost = true;
        for slot in &mut self.slots {
            slot.buffer = None;
        }
        self.device = None;
    }

    /// Counts completed tickets, including failures, without polling or running callbacks.
    pub fn ready_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.ready_ticket(self.lost).is_some())
            .count()
    }

    /// Drives `Device::poll(Poll)` callbacks on the calling thread without waiting
    /// for GPU execution. Use [`Self::ready_count`] with a host-owned polling loop.
    /// A failed or unwinding poll settles all outstanding tickets as `DeviceLost`.
    pub fn poll_ready(&mut self, device: &wgpu::Device) -> Result<usize, ReadbackError> {
        self.check_device(device)?;
        if !poll_device(device) {
            self.mark_device_lost();
            return Err(ReadbackError::DeviceLost);
        }
        Ok(self.ready_count())
    }

    /// Takes the earliest enqueued ready ticket and its packed RGBA8 pixels or error.
    /// Skips waiting tickets without polling or running callbacks.
    pub fn try_take(&mut self) -> Option<(ReadbackTicket, Result<Vec<u8>, ReadbackError>)> {
        let lost = self.lost;
        let next_ticket = self.next_ticket;
        let (_, slot) = self
            .slots
            .iter_mut()
            .filter_map(|slot| Some((slot.ready_ticket(lost)?, slot)))
            .max_by_key(|(ticket, _)| next_ticket.wrapping_sub(ticket.0))?;
        let PendingCopy {
            ticket,
            layout,
            submission,
        } = slot.pending.take()?;
        let result = if lost {
            Err(ReadbackError::DeviceLost)
        } else if submission == CopySubmission::Rejected {
            Err(ReadbackError::SubmissionRejected)
        } else if submission == CopySubmission::Confirmed && slot.map.state() == MapState::Ready {
            slot.buffer
                .as_ref()
                .ok_or(ReadbackError::MapFailed)
                .and_then(|buffer| layout.read_mapped(buffer))
        } else {
            Err(ReadbackError::MapFailed)
        };
        if result.is_err() {
            slot.buffer = None;
            slot.map = MapStatus::default();
        }
        Some((ticket, result))
    }

    fn check_device(&self, device: &wgpu::Device) -> Result<(), ReadbackError> {
        if self.lost {
            return Err(ReadbackError::DeviceLost);
        }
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
        assert_eq!(copies.poll_ready(&device).unwrap(), 0);
        assert!(copies.confirm_submitted(ticket));
        assert_eq!(copies.poll_ready(&device).unwrap(), 1);
        let (found, pixels) = copies.try_take().unwrap();
        assert_eq!(found, ticket);
        assert_eq!(pixels.unwrap().len(), PIXELS.as_flattened().len());
    }

    #[test]
    fn reuse_of_an_early_slot_cannot_starve_an_older_ready_ticket() {
        let (device, queue) = wgpu::Device::noop(&Default::default());
        let texture = rgba8_texture(&device, SIZE);
        let mut copies = AsyncReadbackQueue::new(2);
        let mut waiting = device.create_command_encoder(&Default::default());
        let oldest = copies
            .enqueue_copy(&device, &mut waiting, &texture, SIZE)
            .unwrap();
        let submit = |copies: &mut AsyncReadbackQueue| {
            let mut encoder = device.create_command_encoder(&Default::default());
            let ticket = copies
                .enqueue_copy(&device, &mut encoder, &texture, SIZE)
                .unwrap();
            queue.submit([encoder.finish()]);
            assert!(copies.confirm_submitted(ticket));
            copies.poll_ready(&device).unwrap();
            ticket
        };
        let next = submit(&mut copies);
        assert_eq!(copies.try_take().unwrap().0, next);
        let older_ready = submit(&mut copies);
        queue.submit([waiting.finish()]);
        assert!(copies.confirm_submitted(oldest));
        assert_eq!(copies.poll_ready(&device).unwrap(), 2);
        assert_eq!(copies.try_take().unwrap().0, oldest);
        let newest = submit(&mut copies);
        assert_eq!(copies.try_take().unwrap().0, older_ready);
        assert_eq!(copies.try_take().unwrap().0, newest);
    }

    #[test]
    fn explicit_loss_settles_waiting_and_already_mapped_tickets() {
        let (device, queue) = wgpu::Device::noop(&Default::default());
        let texture = rgba8_texture(&device, SIZE);
        let mut copies = AsyncReadbackQueue::new(2);
        let mut waiting = device.create_command_encoder(&Default::default());
        let first = copies
            .enqueue_copy(&device, &mut waiting, &texture, SIZE)
            .unwrap();
        let mut completed = device.create_command_encoder(&Default::default());
        let second = copies
            .enqueue_copy(&device, &mut completed, &texture, SIZE)
            .unwrap();
        queue.submit([completed.finish()]);
        assert!(copies.confirm_submitted(second));
        assert_eq!(copies.poll_ready(&device).unwrap(), 1);
        copies.mark_device_lost();
        assert!(matches!(
            copies.poll_ready(&device),
            Err(ReadbackError::DeviceLost)
        ));
        assert!(matches!(
            copies.enqueue_copy(&device, &mut waiting, &texture, SIZE),
            Err(ReadbackError::DeviceLost)
        ));
        assert_eq!(copies.ready_count(), 2);
        for ticket in [first, second] {
            assert!(
                matches!(copies.try_take(), Some((found, Err(ReadbackError::DeviceLost))) if found == ticket)
            );
        }
        drop(waiting);
        assert!(
            copies
                .slots
                .iter()
                .all(|slot| slot.pending.is_none() && slot.buffer.is_none())
        );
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
