//! Compact storage records gathered in batch order into one GPU instance stream.

use bytemuck::{Pod, Zeroable, cast_slice};
use fret_render::{Color, Rect, UvRect};

use crate::batch::{Batch, Pipeline};

pub(super) type Word = [u32; 4];

/// These records match the word layouts read by the built-in shaders.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct QuadInstance {
    pub bounds: Rect,
    pub fill: [f32; 4],
    pub effects: [f32; 4],
    // Clip, contour, and decoration references.
    pub meta: Word,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct QuadContour {
    pub border_color: [f32; 4],
    pub radii: [f32; 4],
    pub widths: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct DecorationRecord {
    pub rim: [f32; 4],
    pub ring: [f32; 4],
    pub shadow_color: [f32; 4],
    pub gradient_start: [f32; 4],
    pub gradient_end: [f32; 4],
    pub geometry: [f32; 4],
    pub shadow: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct GlyphInstance {
    pub bounds: Rect,
    pub color: [f32; 4],
    // Clip, two packed texel coordinates, and mask kind.
    pub meta: Word,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct ImageInstance {
    pub bounds: Rect,
    pub tint: [f32; 4],
    pub uv: [f32; 4],
    // Clip, alpha/transfer flags, sprite insets, and inset scale.
    pub meta: Word,
}

impl ImageInstance {
    // Premultiplied color with sampling clamped to the occupied layer texels.
    pub(super) const ISOLATED_LAYER_FLAGS: u32 = 1 | 4;

    pub fn new(bounds: Rect, tint: Color, uv: UvRect, clip: u32, flags: u32) -> Self {
        Self {
            bounds,
            tint: tint.to_array(),
            uv: [uv.u0, uv.v0, uv.u1, uv.v1],
            meta: [clip, flags, 0, 0],
        }
    }
}

pub(super) fn unit_opacity(opacity: f32) -> f32 {
    if opacity.is_nan() {
        0.0
    } else {
        opacity.clamp(0.0, 1.0)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct MaterialInstance {
    pub bounds: Rect,
    pub payload: [Word; 4],
    pub clip: u32,
    pub payload_len: u32,
    pub opacity: f32,
    pub reserved: u32,
}

const _: () = {
    assert!(size_of::<QuadInstance>() == 64);
    assert!(size_of::<GlyphInstance>() == 48);
    assert!(size_of::<ImageInstance>() == 64);
    assert!(size_of::<MaterialInstance>() == 96);
};

impl Pipeline {
    fn words(self) -> u32 {
        let bytes = match self {
            Self::Quad => size_of::<QuadInstance>(),
            Self::Glyph(_) => size_of::<GlyphInstance>(),
            Self::Sprite(_) | Self::External(_) | Self::Backdrop(_) | Self::Layer(_) => {
                size_of::<ImageInstance>()
            }
            Self::Custom(_) => size_of::<MaterialInstance>(),
        };
        (bytes / size_of::<Word>()) as u32
    }
}

#[derive(Debug, Default)]
pub(super) struct Instances {
    words: Vec<Word>,
    offsets: Vec<u32>,
    extra: Vec<Word>,
    batches: Vec<PackedBatch>,
    extra_start: u32,
}

#[derive(Debug)]
struct PackedBatch {
    first: u32,
    padding: u32,
}

impl Instances {
    pub fn clear(&mut self) {
        self.words.clear();
        self.offsets.clear();
        self.extra.clear();
        self.batches.clear();
    }

    pub fn len(&self) -> usize {
        self.offsets.len()
    }

    #[inline]
    pub fn push(&mut self, instance: &impl Pod) {
        self.offsets.push(self.words.len() as u32);
        self.words
            .extend_from_slice(cast_slice(std::slice::from_ref(instance)));
    }

    pub fn set_bounds(&mut self, index: usize, bounds: Rect) {
        self.words[self.offsets[index] as usize] = bytemuck::cast(bounds);
    }

    pub fn set_image_uv(&mut self, index: usize, uv: UvRect) {
        self.words[self.offsets[index] as usize + 2] = bytemuck::cast(uv);
    }

    pub fn extra(&mut self, record: &impl Pod) -> u32 {
        let index = self.extra.len() as u32 + 1;
        self.extra
            .extend_from_slice(cast_slice(std::slice::from_ref(record)));
        index
    }

    pub fn extra_start(&self) -> u32 {
        self.extra_start
    }

    /// Align each batch so first-instance is an index in its shader's record stride.
    pub fn pack(&mut self, batches: &[Batch]) -> u64 {
        let mut offset = 0_u32;
        for batch in batches {
            let stride = batch.key.pipeline.words();
            let first = offset.div_ceil(stride);
            let padding = first * stride - offset;
            self.batches.push(PackedBatch { first, padding });
            offset += padding + (batch.end - batch.start) * stride;
        }
        self.extra_start = offset;
        (u64::from(offset) + self.extra.len() as u64) * size_of::<Word>() as u64
    }

    pub fn range(&self, index: usize, count: u32) -> std::ops::Range<u32> {
        let first = self.batches[index].first;
        first..first + count
    }

    pub fn write(
        &self,
        mut target: wgpu::WriteOnly<'_, [u8]>,
        batches: &[Batch],
        permutation: &[u32],
    ) {
        for (batch, packed) in batches.iter().zip(&self.batches) {
            let padding = packed.padding as usize * size_of::<Word>();
            let stride = batch.key.pipeline.words() as usize * size_of::<Word>();
            let entries = &permutation[batch.start as usize..batch.end as usize];
            let (mut pad, remaining) = target.split_at(padding);
            pad.copy_from_slice(&[0; 80][..padding]);
            let (output, remaining) = remaining.split_at(entries.len() * stride);
            match batch.key.pipeline {
                Pipeline::Glyph(_) => {
                    self.write_batch::<{ size_of::<GlyphInstance>() }>(output, entries)
                }
                Pipeline::Custom(_) => {
                    self.write_batch::<{ size_of::<MaterialInstance>() }>(output, entries)
                }
                // Image and quad records have the same stride.
                _ => self.write_batch::<{ size_of::<QuadInstance>() }>(output, entries),
            }
            target = remaining;
        }
        target.copy_from_slice(cast_slice(&self.extra));
    }

    fn write_batch<const BYTES: usize>(&self, output: wgpu::WriteOnly<'_, [u8]>, entries: &[u32]) {
        let (records, _) = output.into_chunks::<BYTES>();
        let data = cast_slice::<_, u8>(&self.words);
        records.write_iter(entries.iter().map(|&entry| {
            let start = self.offsets[entry as usize] as usize * size_of::<Word>();
            data[start..start + BYTES]
                .try_into()
                .expect("packed instance stride")
        }));
    }
}
