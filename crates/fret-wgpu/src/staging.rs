//! Caller-owned, fence-recycled uploads for buffers and uncompressed texture tiles.

use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

/// Row pitch and suballocation alignment for staged texture copies, including D3D12.
pub const STAGING_TEXTURE_ROW_ALIGNMENT: u32 = 512;
/// Default size of each reusable staging buffer.
pub const DEFAULT_STAGING_CHUNK_SIZE: u64 = 128 * 1024;
const IDLE_FRAMES: u64 = 600;
const ALIGNMENT: u64 = STAGING_TEXTURE_ROW_ALIGNMENT as u64;

/// Failure to record or reclaim a staged upload.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StagingError {
    /// The caller must finish or abort the current frame before beginning another.
    #[error("a staging frame is already open")]
    FrameAlreadyOpen,
    /// Uploads require an open frame.
    #[error("no staging frame is open")]
    FrameNotOpen,
    /// The upload would exceed a limit or violate a copy's layout requirements.
    #[error("invalid staging copy extent, size, offset, or destination")]
    InvalidCopy,
    /// The device did not provide writable mapped memory.
    #[error(transparent)]
    Map(#[from] wgpu::MapRangeError),
    /// Polling the device did not complete successfully.
    #[error(transparent)]
    Poll(#[from] wgpu::PollError),
}

/// The encoder and open staging ring used by a frame preparation.
#[derive(Debug)]
pub struct FrameRingUpload<'a> {
    /// Receives the upload copies, before any commands that read their destinations.
    pub encoder: &'a mut wgpu::CommandEncoder,
    /// Supplies mapped upload memory on the renderer's device.
    pub ring: &'a mut StagingRing,
}

/// Reusable mapped staging chunks on one device.
///
/// Call [`Self::begin_frame`], encode copies, then call [`Self::finish`] on the same
/// encoder before submitting it. [`Self::recall`] never waits for the GPU. Uploads
/// larger than a chunk use one-shot buffers, never adding to retained capacity.
/// Recreate the ring along with its device after device loss.
#[derive(Debug)]
pub struct StagingRing {
    device: wgpu::Device,
    chunk_size: u64,
    max_size: u64,
    chunks: Vec<Chunk>,
    one_shots: Vec<wgpu::Buffer>,
    frame: u64,
    open: bool,
}

#[derive(Debug)]
struct Chunk {
    mapped: Option<wgpu::BufferViewMut>,
    buffer: wgpu::Buffer,
    map: MapStatus,
    end: u64,
    last_used: u64,
}

impl StagingRing {
    /// Creates a ring with 128 KiB chunks, allocating GPU buffers on demand.
    pub fn new(device: &wgpu::Device) -> Self {
        Self::with_chunk_size(device, DEFAULT_STAGING_CHUNK_SIZE)
    }

    /// Creates a ring with the specified chunk size, aligned and clamped to device limits.
    pub fn with_chunk_size(device: &wgpu::Device, chunk_size: u64) -> Self {
        let max_size = device.limits().max_buffer_size.min(isize::MAX as u64)
            & !(wgpu::COPY_BUFFER_ALIGNMENT - 1);
        let chunk_size = chunk_size
            .max(ALIGNMENT)
            .checked_next_multiple_of(ALIGNMENT)
            .unwrap_or(max_size)
            .min(max_size);
        Self {
            device: device.clone(),
            chunk_size,
            max_size,
            chunks: Vec::new(),
            one_shots: Vec::new(),
            frame: 0,
            open: false,
        }
    }

    /// Number of reusable chunks, including those still in flight.
    pub fn resident_chunks(&self) -> usize {
        self.chunks.len()
    }

    /// Reclaims completed buffers, advances idle age, and opens a new staging frame.
    pub fn begin_frame(&mut self) -> Result<(), StagingError> {
        if self.open {
            return Err(StagingError::FrameAlreadyOpen);
        }
        self.frame = self.frame.wrapping_add(1);
        self.recall()?;
        self.open = true;
        Ok(())
    }

    /// Unmaps upload memory and schedules chunk remapping on submission of `encoder`.
    /// Discarding that encoder instead releases those chunks on the next recall.
    pub fn finish(&mut self, encoder: &mut wgpu::CommandEncoder) -> Result<(), StagingError> {
        self.check_open()?;
        for chunk in self.chunks.iter_mut().filter(|chunk| chunk.end != 0) {
            chunk.mapped = None;
            chunk.buffer.unmap();
            encoder.map_buffer_on_submit(
                &chunk.buffer,
                wgpu::MapMode::Write,
                ..,
                chunk.map.request(),
            );
            chunk.end = 0;
        }
        for buffer in self.one_shots.drain(..) {
            buffer.unmap();
        }
        self.open = false;
        Ok(())
    }

    /// Resets an open frame without submitting. Drop the upload encoder before calling this.
    pub fn abort_frame(&mut self) {
        for chunk in &mut self.chunks {
            chunk.end = 0;
        }
        self.one_shots.clear();
        self.open = false;
    }

    /// Polls without waiting. Keeps one warm chunk and releases excess chunks idle for 600 frames.
    pub fn recall(&mut self) -> Result<(), StagingError> {
        if let Err(error) = self.device.poll(wgpu::PollType::Poll) {
            self.chunks.clear();
            self.one_shots.clear();
            self.open = false;
            return Err(error.into());
        }
        let mut kept = false;
        self.chunks.retain(|chunk| match chunk.map.state() {
            MapState::Waiting => true,
            MapState::Failed => false,
            MapState::Ready => {
                let keep = !kept
                    || chunk.end != 0
                    || self.frame.wrapping_sub(chunk.last_used) < IDLE_FRAMES;
                kept = true;
                keep
            }
        });
        Ok(())
    }

    /// Stages a copy into a `COPY_DST` buffer. Offset and length must be 4-byte aligned.
    pub fn copy_buffer(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        destination: &wgpu::Buffer,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), StagingError> {
        let size = bytes.len() as u64;
        if !offset.is_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT)
            || offset
                .checked_add(size)
                .is_none_or(|end| end > destination.size())
            || !destination.usage().contains(wgpu::BufferUsages::COPY_DST)
        {
            return Err(StagingError::InvalidCopy);
        }
        let (source, start) = self.stage(size, |view, start| {
            view.slice(start..start + bytes.len())
                .copy_from_slice(bytes);
        })?;
        encoder.copy_buffer_to_buffer(source, start, destination, offset, size);
        Ok(())
    }

    /// Stages tightly packed rows into an uncompressed, single-sample color texture.
    /// One call copies one 2D tile (which can be in an array layer).
    pub fn copy_texture(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        destination: wgpu::TexelCopyTextureInfo<'_>,
        extent: wgpu::Extent3d,
        bytes: &[u8],
    ) -> Result<(), StagingError> {
        let texture = destination.texture;
        let format = texture.format();
        if texture.dimension() != wgpu::TextureDimension::D2
            || texture.sample_count() != 1
            || !texture.usage().contains(wgpu::TextureUsages::COPY_DST)
            || destination.mip_level >= texture.mip_level_count()
            || destination.aspect != wgpu::TextureAspect::All
            || format.is_depth_stencil_format()
            || format.block_dimensions() != (1, 1)
            || extent.depth_or_array_layers != 1
        {
            return Err(StagingError::InvalidCopy);
        }
        let size = texture
            .size()
            .mip_level_size(destination.mip_level, texture.dimension());
        let origin = destination.origin;
        if origin.z >= size.depth_or_array_layers
            || origin
                .x
                .checked_add(extent.width)
                .is_none_or(|end| end > size.width)
            || origin
                .y
                .checked_add(extent.height)
                .is_none_or(|end| end > size.height)
        {
            return Err(StagingError::InvalidCopy);
        }
        let bpp = format
            .block_copy_size(None)
            .ok_or(StagingError::InvalidCopy)?;
        let row = extent
            .width
            .checked_mul(bpp)
            .filter(|row| *row != 0)
            .ok_or(StagingError::InvalidCopy)?;
        let stride = row
            .checked_next_multiple_of(STAGING_TEXTURE_ROW_ALIGNMENT)
            .ok_or(StagingError::InvalidCopy)?;
        let payload = u64::from(row) * u64::from(extent.height);
        if payload != bytes.len() as u64 {
            return Err(StagingError::InvalidCopy);
        }
        let copy_size = u64::from(stride) * u64::from(extent.height);
        let (source, offset) = self.stage(copy_size, |view, start| {
            for (index, row) in bytes.chunks_exact(row as usize).enumerate() {
                let start = start + index * stride as usize;
                view.slice(start..start + row.len()).copy_from_slice(row);
            }
        })?;
        encoder.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: source,
                layout: wgpu::TexelCopyBufferLayout {
                    offset,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            destination,
            extent,
        );
        Ok(())
    }

    pub(crate) fn check_open(&self) -> Result<(), StagingError> {
        if self.open {
            Ok(())
        } else {
            Err(StagingError::FrameNotOpen)
        }
    }

    pub(crate) fn check_device(&self, device: &wgpu::Device) -> Result<(), StagingError> {
        if self.device != *device {
            return Err(StagingError::InvalidCopy);
        }
        self.check_open()
    }

    fn stage(
        &mut self,
        size: u64,
        write: impl FnOnce(&mut wgpu::BufferViewMut, usize),
    ) -> Result<(&wgpu::Buffer, u64), StagingError> {
        self.check_open()?;
        if size == 0 || size > self.max_size || !size.is_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT) {
            return Err(StagingError::InvalidCopy);
        }
        if size > self.chunk_size {
            let buffer = mapped_buffer(&self.device, size, "Fret one-shot upload");
            write(&mut buffer.get_mapped_range_mut(..)?, 0);
            self.one_shots.push(buffer);
            return self
                .one_shots
                .last()
                .map(|buffer| (buffer, 0))
                .ok_or(StagingError::InvalidCopy);
        }
        let index = self.chunks.iter().position(|chunk| {
            chunk.map.state() == MapState::Ready
                && chunk.end.next_multiple_of(ALIGNMENT) + size <= self.chunk_size
        });
        let chunk = if let Some(index) = index {
            &mut self.chunks[index]
        } else {
            self.chunks.push(Chunk {
                mapped: None,
                buffer: mapped_buffer(&self.device, self.chunk_size, "Fret staging chunk"),
                map: MapStatus::default(),
                end: 0,
                last_used: self.frame,
            });
            self.chunks.last_mut().ok_or(StagingError::InvalidCopy)?
        };
        if chunk.mapped.is_none() {
            chunk.mapped = Some(chunk.buffer.get_mapped_range_mut(..)?);
        }
        let start = chunk.end.next_multiple_of(ALIGNMENT);
        let mapped = chunk.mapped.as_mut().ok_or(StagingError::InvalidCopy)?;
        write(mapped, start as usize);
        chunk.end = start + size;
        chunk.last_used = self.frame;
        Ok((&chunk.buffer, start))
    }
}

fn mapped_buffer(device: &wgpu::Device, size: u64, label: &str) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: true,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MapState {
    Ready,
    Waiting,
    Failed,
}

/// Completion can outlive the queue or ring, and dropping an unsubmitted callback is terminal.
#[derive(Debug, Default)]
pub(crate) struct MapStatus(Arc<AtomicU8>);

impl MapStatus {
    pub(crate) fn state(&self) -> MapState {
        match self.0.load(Ordering::Acquire) {
            state if state == MapState::Ready as u8 => MapState::Ready,
            state if state == MapState::Waiting as u8 => MapState::Waiting,
            _ => MapState::Failed,
        }
    }

    pub(crate) fn request(&self) -> impl FnOnce(Result<(), wgpu::BufferAsyncError>) + use<> {
        self.0.store(MapState::Waiting as u8, Ordering::Release);
        let request = MapRequest(Some(Arc::clone(&self.0)));
        move |result| request.complete(result)
    }
}

struct MapRequest(Option<Arc<AtomicU8>>);

impl MapRequest {
    fn complete(mut self, result: Result<(), wgpu::BufferAsyncError>) {
        if let Some(status) = self.0.take() {
            let state = if result.is_ok() {
                MapState::Ready
            } else {
                MapState::Failed
            };
            status.store(state as u8, Ordering::Release);
        }
    }
}

impl Drop for MapRequest {
    fn drop(&mut self) {
        if let Some(status) = &self.0 {
            status.store(MapState::Failed as u8, Ordering::Release);
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    fn destination(device: &wgpu::Device) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: DEFAULT_STAGING_CHUNK_SIZE * 2,
            usage: wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    #[test]
    fn warmed_chunks_reuse_offsets_and_do_not_grow_for_large_copies() {
        let (device, queue) = wgpu::Device::noop(&Default::default());
        let mut ring = StagingRing::new(&device);
        let target = destination(&device);
        let bytes = [42; 4];
        let big = vec![87; DEFAULT_STAGING_CHUNK_SIZE as usize + 4];
        let mut encoder = device.create_command_encoder(&Default::default());
        assert!(matches!(
            ring.copy_buffer(&mut encoder, &target, 0, &bytes),
            Err(StagingError::FrameNotOpen)
        ));
        ring.begin_frame().unwrap();
        assert!(matches!(
            ring.begin_frame(),
            Err(StagingError::FrameAlreadyOpen)
        ));
        ring.copy_buffer(&mut encoder, &target, 0, &bytes).unwrap();
        ring.copy_buffer(&mut encoder, &target, 4, &bytes).unwrap();
        assert_eq!(ring.chunks[0].end, ALIGNMENT + 4);
        ring.copy_buffer(&mut encoder, &target, 0, &big).unwrap();
        assert_eq!(ring.one_shots.len(), 1);
        let first = ring.chunks[0].buffer.clone();
        ring.finish(&mut encoder).unwrap();
        let submission = queue.submit([encoder.finish()]);
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .unwrap();
        assert!(ring.one_shots.is_empty());
        for _ in 0..10 {
            let mut encoder = device.create_command_encoder(&Default::default());
            ring.begin_frame().unwrap();
            let allocation = allocation_counter::measure(|| {
                for _ in 0..8 {
                    ring.stage(4, |view, start| {
                        view.slice(start..start + 4).copy_from_slice(&bytes)
                    })
                    .unwrap();
                }
            });
            assert_eq!(allocation.count_total, 0);
            assert_eq!(ring.resident_chunks(), 1);
            assert_eq!(ring.chunks[0].buffer, first);
            ring.finish(&mut encoder).unwrap();
            let submission = queue.submit([encoder.finish()]);
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: None,
                })
                .unwrap();
        }
    }

    #[test]
    fn idle_shrink_keeps_one_warm_chunk_and_never_touches_in_flight_chunks() {
        let (device, _queue) = wgpu::Device::noop(&Default::default());
        let mut ring = StagingRing::with_chunk_size(&device, 512);
        let mut burst = device.create_command_encoder(&Default::default());
        ring.begin_frame().unwrap();
        for _ in 0..3 {
            ring.copy_buffer(&mut burst, &destination(&device), 0, &[0; 4])
                .unwrap();
        }
        assert_eq!(ring.resident_chunks(), 3);
        drop(burst);
        ring.abort_frame();
        for _ in 1..IDLE_FRAMES {
            ring.begin_frame().unwrap();
            assert_eq!(ring.resident_chunks(), 3);
            ring.abort_frame();
        }
        ring.begin_frame().unwrap();
        assert_eq!(ring.resident_chunks(), 1);
        let mut unsubmitted = device.create_command_encoder(&Default::default());
        ring.copy_buffer(&mut unsubmitted, &destination(&device), 0, &[0; 4])
            .unwrap();
        ring.finish(&mut unsubmitted).unwrap();
        ring.frame += IDLE_FRAMES;
        ring.recall().unwrap();
        assert_eq!(ring.chunks[0].map.state(), MapState::Waiting);
        drop(unsubmitted);
        ring.recall().unwrap();
        assert_eq!(ring.resident_chunks(), 0);
    }

    #[test]
    fn failed_remaps_are_discarded_without_writing_unmapped_memory() {
        let (device, _) = wgpu::Device::noop(&Default::default());
        let mut ring = StagingRing::new(&device);
        ring.begin_frame().unwrap();
        ring.stage(4, |_, _| {}).unwrap();
        ring.chunks[0].map.request()(Err(wgpu::BufferAsyncError));
        ring.abort_frame();
        ring.recall().unwrap();
        assert_eq!(ring.resident_chunks(), 0);
    }
}
