//! Themed paint records for storage buffer upload.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::{
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
};

use bytemuck::{Pod, Zeroable};

use crate::MAX_GRADIENT_STOPS;

/// Index into the ROM pool for a gradient or background image template.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PaintTemplateId(pub u32);

/// Lexical `@theme` context ID supplied by the paint emitter.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PaintThemeContextId(pub u16);

/// Index into the gradient storage buffer.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GradientPayloadIndex(pub u32);

/// Index into the background image storage buffer.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BgImagePayloadIndex(pub u32);

/// Four-state ink slot bits interpreted by the caller's color resolver.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PaintInkRef(pub u32);

/// Decoded gradient template from the ROM paint pool.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientRomTemplate {
    /// Gradient kind (`0` linear, `1` radial, `2` conic).
    pub kind: u8,
    /// Number of used stops, from 2 to 8.
    pub stop_count: u8,
    /// Interpolation flags. Bit 0 selects Oklab interpolation.
    pub flags: u16,
    /// Linear angle or conic start angle in radians.
    pub angle_or_from_rad: f32,
    /// Gradient center as normalized `[x, y]` coordinates.
    pub center: [f32; 2],
    /// Ink reference for each stop.
    pub stops_ink: [PaintInkRef; MAX_GRADIENT_STOPS],
    /// Position of each stop along the gradient.
    pub stops_pos: [f32; MAX_GRADIENT_STOPS],
}

/// Decoded background image template from the ROM paint pool.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BgImageRomTemplate {
    /// Relocated image asset ID.
    pub asset_id: u32,
    /// Ink reference for the image tint.
    pub tint: PaintInkRef,
    /// Image fit mode (`0..=3`).
    pub fit: u8,
    /// Image repeat mode (`0..=3`).
    pub repeat: u8,
    /// Image sampling mode (`0..=1`).
    pub sampling: u8,
    /// Background image flags.
    pub flags: u8,
    /// Nine-slice insets in `[top, bottom, start, end]` order.
    pub slice_insets: [f32; 4],
}

/// Resolved gradient storage buffer record with a stride of eleven 16-byte rows.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Pod, Zeroable)]
pub struct GpuGradientPayload {
    /// Kind in bits 0–7, stop count in bits 8–15, and flags in bits 16–31.
    pub header_packed: u32,
    /// Linear angle or conic start angle in radians.
    pub angle_or_from_rad: f32,
    /// Normalized horizontal center.
    pub center_x: f32,
    /// Normalized vertical center.
    pub center_y: f32,
    /// Finite premultiplied linear RGBA per stop. Unused rows are zero.
    pub stop_colors: [[f32; 4]; MAX_GRADIENT_STOPS],
    /// Non-decreasing positions in `0.0..=1.0` for the used stops. Unused positions are zero.
    pub stop_positions: [f32; MAX_GRADIENT_STOPS],
}

/// Resolved background image storage buffer record with a stride of three 16-byte rows.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Pod, Zeroable)]
pub struct GpuBgImagePayload {
    /// Relocated image asset ID.
    pub asset_id: u32,
    /// Fit, repeat, sampling, and flags in order from the least significant byte.
    pub modes_packed: u32,
    /// Reserved words set to zero.
    pub reserved: [u32; 2],
    /// Finite premultiplied linear RGBA tint.
    pub tint_rgba: [f32; 4],
    /// Finite, non-negative insets in `[top, bottom, start, end]` order.
    pub slice_insets: [f32; 4],
}

const _: [(); 176] = [(); std::mem::size_of::<GpuGradientPayload>()];
const _: [(); 48] = [(); std::mem::size_of::<GpuBgImagePayload>()];

/// Converts straight linear RGBA to premultiplied linear RGBA.
///
/// Negative and non-finite channels become zero. Alpha is capped at one,
/// and finite HDR RGB values are preserved before multiplication.
#[must_use]
pub fn premultiply_linear_rgba(rgba: [f32; 4]) -> [f32; 4] {
    let [red, green, blue, alpha] = rgba.map(finite_non_negative);
    let alpha = alpha.min(1.0);
    [red * alpha, green * alpha, blue * alpha, alpha]
}

/// Proportionally shrinks opposing insets to fit the destination on each axis.
///
/// Insets are in `[top, bottom, start, end]` order. Negative and non-finite
/// inputs are treated as zero. The axis sum uses `f64` to avoid overflow.
#[must_use]
pub fn clamp_nine_slice_insets(
    [top, bottom, start, end]: [f32; 4],
    dst_width: f32,
    dst_height: f32,
) -> [f32; 4] {
    let [top, bottom] = clamp_slice_axis([top, bottom], dst_height);
    let [start, end] = clamp_slice_axis([start, end], dst_width);
    [top, bottom, start, end]
}

fn clamp_slice_axis(insets: [f32; 2], extent: f32) -> [f32; 2] {
    let insets = insets.map(finite_non_negative);
    let [first, second] = insets.map(f64::from);
    let sum = first + second;
    let extent = f64::from(finite_non_negative(extent));
    if sum <= extent {
        return insets;
    }
    let scale = extent / sum;
    [(first * scale) as f32, (second * scale) as f32]
}

fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

fn finite_non_negative(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

impl GradientRomTemplate {
    /// Packs this template using straight linear RGBA from the lexical ink resolver.
    pub fn resolve(
        &self,
        theme: PaintThemeContextId,
        mut resolve_ink: impl FnMut(PaintThemeContextId, PaintInkRef) -> [f32; 4],
    ) -> Option<GpuGradientPayload> {
        self.resolve_stops(|ink| resolve_ink(theme, ink))
    }

    fn resolve_stops(
        &self,
        mut resolve_ink: impl FnMut(PaintInkRef) -> [f32; 4],
    ) -> Option<GpuGradientPayload> {
        let count = usize::from(self.stop_count);
        if !(2..=MAX_GRADIENT_STOPS).contains(&count) {
            return None;
        }
        let [center_x, center_y] = self.center.map(finite_or_zero);
        let mut payload = GpuGradientPayload {
            header_packed: u32::from(self.kind)
                | (u32::from(self.stop_count) << 8)
                | (u32::from(self.flags) << 16),
            angle_or_from_rad: finite_or_zero(self.angle_or_from_rad),
            center_x,
            center_y,
            ..GpuGradientPayload::zeroed()
        };

        let mut previous = 0.0;
        let output = payload
            .stop_colors
            .iter_mut()
            .zip(&mut payload.stop_positions);
        let input = self.stops_ink.into_iter().zip(self.stops_pos);
        for ((color, position), (ink, offset)) in output.zip(input).take(count) {
            *color = premultiply_linear_rgba(resolve_ink(ink));
            previous = finite_non_negative(offset).min(1.0).max(previous);
            *position = previous;
        }
        Some(payload)
    }
}

impl BgImageRomTemplate {
    /// Packs this template with a resolved straight linear tint.
    pub fn resolve(&self, tint: [f32; 4]) -> GpuBgImagePayload {
        GpuBgImagePayload {
            asset_id: self.asset_id,
            modes_packed: u32::from_le_bytes([self.fit, self.repeat, self.sampling, self.flags]),
            reserved: [0; 2],
            tint_rgba: premultiply_linear_rgba(tint),
            slice_insets: self.slice_insets.map(finite_non_negative),
        }
    }
}

static PAYLOAD_IDS: AtomicU64 = AtomicU64::new(0);

/// Non-consuming content identity for renderer upload caches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PaintPayloadCacheKey {
    /// Identity of the owning buffer.
    pub id: u64,
    /// Content revisions of the gradient and background image storage, respectively.
    pub revisions: [u64; 2],
    /// Visible row counts in the same order as `revisions`.
    pub lengths: [usize; 2],
}

/// Storage buffer backing store with stable slots for themed ROM paint.
///
/// Static indices belong to one template and one lexical theme context for
/// the lifetime of the buffer. Call [`Self::begin_frame`] before emitting
/// dynamic gradients and [`Self::take_dirty`] after all paint has been emitted.
#[derive(Debug)]
pub struct PaintPayloadBuffer {
    id: u64,
    themes: HashMap<Option<PaintThemeContextId>, ThemePaintCache>,
    gradients: PayloadRows<GpuGradientPayload>,
    bg_images: PayloadRows<GpuBgImagePayload>,
    last_reported: Option<PaintPayloadCacheKey>,
}

impl Default for PaintPayloadBuffer {
    fn default() -> Self {
        Self {
            id: PAYLOAD_IDS.fetch_add(1, Ordering::Relaxed),
            themes: HashMap::new(),
            gradients: PayloadRows::default(),
            bg_images: PayloadRows::default(),
            last_reported: None,
        }
    }
}

impl Clone for PaintPayloadBuffer {
    fn clone(&self) -> Self {
        Self {
            themes: self.themes.clone(),
            gradients: self.gradients.clone(),
            bg_images: self.bg_images.clone(),
            ..Self::default()
        }
    }
}

impl PaintPayloadBuffer {
    /// Creates an empty paint payload buffer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Ends the lifetime of the previous frame's transient indices.
    ///
    /// Truncates the visible gradient rows to the static watermark, retaining
    /// the backing storage to reuse and compare rows during the next frame.
    /// Dynamic slots below the watermark become available for reuse when
    /// static and dynamic emission interleave.
    pub fn begin_frame(&mut self) {
        self.gradients.begin_frame();
        self.bg_images.begin_frame();
    }

    /// Borrows the active gradient records as bytes for upload.
    ///
    /// After static and dynamic emission interleave, the slice can include
    /// unreferenced rows below the static watermark.
    #[must_use]
    pub fn gradient_ssbo_bytes(&self) -> &[u8] {
        bytemuck::cast_slice(self.gradients.active())
    }

    /// Borrows the background image records as bytes for upload.
    #[must_use]
    pub fn bg_image_ssbo_bytes(&self) -> &[u8] {
        bytemuck::cast_slice(self.bg_images.active())
    }

    /// Looks up a visible gradient row for an indexed draw.
    #[must_use]
    pub fn gradient(&self, index: GradientPayloadIndex) -> Option<&GpuGradientPayload> {
        self.gradients.active().get(index.0 as usize)
    }

    /// Looks up a visible background image row for an indexed draw.
    #[must_use]
    pub fn bg_image(&self, index: BgImagePayloadIndex) -> Option<&GpuBgImagePayload> {
        self.bg_images.active().get(index.0 as usize)
    }

    /// Returns a key that survives replay of identical warmed frame data.
    #[must_use]
    pub fn cache_key(&self) -> PaintPayloadCacheKey {
        PaintPayloadCacheKey {
            id: self.id,
            revisions: [self.gradients.revision, self.bg_images.revision],
            lengths: [self.gradients.len, self.bg_images.len],
        }
    }

    /// Resolves a gradient template in a lexical theme context.
    ///
    /// The resolver supplies straight linear RGBA and runs only when filling
    /// or refreshing a slot. Returns `None` for an invalid stop count on that
    /// path or when a new slot cannot be allocated or indexed.
    pub fn resolve_gradient(
        &mut self,
        template_id: PaintTemplateId,
        theme_ctx: PaintThemeContextId,
        template: &GradientRomTemplate,
        resolve_ink: impl FnMut(PaintThemeContextId, PaintInkRef) -> [f32; 4],
    ) -> Option<GradientPayloadIndex> {
        self.resolve_gradient_at_revision(template_id, theme_ctx, template, 0, resolve_ink)
    }

    /// Resolves a gradient keyed by a caller's revision of the template and its themed inks.
    pub fn resolve_gradient_at_revision(
        &mut self,
        template_id: PaintTemplateId,
        theme_ctx: PaintThemeContextId,
        template: &GradientRomTemplate,
        revision: u64,
        mut resolve_ink: impl FnMut(PaintThemeContextId, PaintInkRef) -> [f32; 4],
    ) -> Option<GradientPayloadIndex> {
        self.resolve_gradient_slot(
            Some(theme_ctx),
            TemplateKey::Gradient(template_id),
            template,
            revision,
            |ink| resolve_ink(theme_ctx, ink),
        )
    }

    /// Resolves each gradient stop against its own lexical theme context.
    /// `None` selects base inks and unused entries are ignored.
    /// The revision includes changes to the template and the effective ink tables.
    pub fn resolve_gradient_with_contexts(
        &mut self,
        template_id: PaintTemplateId,
        mut contexts: [Option<PaintThemeContextId>; MAX_GRADIENT_STOPS],
        template: &GradientRomTemplate,
        revision: u64,
        mut resolve_ink: impl FnMut(Option<PaintThemeContextId>, PaintInkRef) -> [f32; 4],
    ) -> Option<GradientPayloadIndex> {
        let count = usize::from(template.stop_count);
        if !(2..=MAX_GRADIENT_STOPS).contains(&count) {
            return None;
        }
        contexts[count..].fill(None);
        let mut stops = contexts.into_iter();
        self.resolve_gradient_slot(
            contexts[0],
            TemplateKey::LexicalGradient(template_id, contexts),
            template,
            revision,
            |ink| resolve_ink(stops.next().flatten(), ink),
        )
    }

    fn resolve_gradient_slot(
        &mut self,
        context: Option<PaintThemeContextId>,
        key: TemplateKey,
        template: &GradientRomTemplate,
        revision: u64,
        resolve_ink: impl FnMut(PaintInkRef) -> [f32; 4],
    ) -> Option<GradientPayloadIndex> {
        let theme = theme_cache(&mut self.themes, context)?;
        theme
            .resolve(key, revision, |slot| {
                let payload = template.resolve_stops(resolve_ink)?;
                if let Some(index) = slot {
                    self.gradients.write(index as usize, payload)?;
                    Some(index)
                } else {
                    self.gradients.push_static(payload)
                }
            })
            .map(GradientPayloadIndex)
    }

    /// Resolves a background image template in a lexical theme context.
    ///
    /// The resolver supplies straight linear RGBA and runs only when filling
    /// or refreshing a slot. Returns `None` when a new slot cannot be allocated
    /// or indexed.
    pub fn resolve_bg_image(
        &mut self,
        template_id: PaintTemplateId,
        theme_ctx: PaintThemeContextId,
        template: &BgImageRomTemplate,
        resolve_ink: impl FnMut(PaintThemeContextId, PaintInkRef) -> [f32; 4],
    ) -> Option<BgImagePayloadIndex> {
        self.resolve_bg_image_at_revision(template_id, theme_ctx, template, 0, resolve_ink)
    }

    /// Resolves a background image keyed by the caller's template and themed tint revision.
    pub fn resolve_bg_image_at_revision(
        &mut self,
        template_id: PaintTemplateId,
        theme_ctx: PaintThemeContextId,
        template: &BgImageRomTemplate,
        revision: u64,
        mut resolve_ink: impl FnMut(PaintThemeContextId, PaintInkRef) -> [f32; 4],
    ) -> Option<BgImagePayloadIndex> {
        self.resolve_bg_image_with_context(
            template_id,
            Some(theme_ctx),
            template,
            revision,
            |ink| resolve_ink(theme_ctx, ink),
        )
    }

    /// Resolves the background image tint in its effective lexical context.
    /// `None` selects base inks. The revision includes changes to the template and ink tables.
    pub fn resolve_bg_image_with_context(
        &mut self,
        template_id: PaintTemplateId,
        context: Option<PaintThemeContextId>,
        template: &BgImageRomTemplate,
        revision: u64,
        resolve_ink: impl FnOnce(PaintInkRef) -> [f32; 4],
    ) -> Option<BgImagePayloadIndex> {
        let theme = theme_cache(&mut self.themes, context)?;
        theme
            .resolve(TemplateKey::BgImage(template_id), revision, |slot| {
                let payload = template.resolve(resolve_ink(template.tint));
                if let Some(index) = slot {
                    self.bg_images.write(index as usize, payload)?;
                    Some(index)
                } else {
                    self.bg_images.push_static(payload)
                }
            })
            .map(BgImagePayloadIndex)
    }

    /// Marks this context's slots for refresh after its `PAINT` state changes.
    pub fn invalidate_theme(&mut self, theme_ctx: PaintThemeContextId) {
        for (&context, theme) in &mut self.themes {
            if context == Some(theme_ctx) {
                theme.invalidate();
            } else {
                for (key, slot) in &mut theme.slots {
                    if matches!(key, TemplateKey::LexicalGradient(_, contexts) if contexts.contains(&Some(theme_ctx)))
                    {
                        slot.generation = INVALID_GENERATION;
                    }
                }
            }
        }
    }

    /// Marks the gradient template's slots for refresh in every cached theme.
    pub fn invalidate_template_gradient(&mut self, template_id: PaintTemplateId) {
        for theme in self.themes.values_mut() {
            for (key, slot) in &mut theme.slots {
                if matches!(*key, TemplateKey::Gradient(id) | TemplateKey::LexicalGradient(id, _) if id == template_id)
                {
                    slot.generation = INVALID_GENERATION;
                }
            }
        }
    }

    /// Marks the background image template's slots for refresh in every cached theme.
    pub fn invalidate_template_bg_image(&mut self, template_id: PaintTemplateId) {
        for theme in self.themes.values_mut() {
            if let Some(slot) = theme.slots.get_mut(&TemplateKey::BgImage(template_id)) {
                slot.generation = INVALID_GENERATION;
            }
        }
    }

    /// Stores an already packed gradient for the current frame.
    ///
    /// The payload must contain premultiplied colors and sanitized stops.
    /// Returns `None` if a row cannot be allocated or indexed.
    pub fn push_dynamic_gradient(
        &mut self,
        payload: GpuGradientPayload,
    ) -> Option<GradientPayloadIndex> {
        self.gradients
            .push_dynamic(payload)
            .map(GradientPayloadIndex)
    }

    /// Retains an already packed background image for the current frame.
    pub fn push_dynamic_bg_image(
        &mut self,
        payload: GpuBgImagePayload,
    ) -> Option<BgImagePayloadIndex> {
        self.bg_images
            .push_dynamic(payload)
            .map(BgImagePayloadIndex)
    }

    /// Consumes the upload signal for the current storage buffer contents.
    ///
    /// Replaying the same dynamic payload bytes after [`Self::begin_frame`]
    /// leaves the signal clear when the final length and static slots agree.
    pub fn take_dirty(&mut self) -> bool {
        let key = self.cache_key();
        self.last_reported
            .replace(key)
            .map_or(key.lengths != [0; 2], |last| last != key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum TemplateKey {
    Gradient(PaintTemplateId),
    LexicalGradient(
        PaintTemplateId,
        [Option<PaintThemeContextId>; MAX_GRADIENT_STOPS],
    ),
    BgImage(PaintTemplateId),
}

const INVALID_GENERATION: u32 = u32::MAX;

#[derive(Debug, Clone)]
struct CachedSlot {
    index: u32,
    generation: u32,
    source_revision: u64,
}

#[derive(Debug, Default, Clone)]
struct ThemePaintCache {
    slots: HashMap<TemplateKey, CachedSlot>,
    generation: u32,
}

fn theme_cache(
    themes: &mut HashMap<Option<PaintThemeContextId>, ThemePaintCache>,
    theme: Option<PaintThemeContextId>,
) -> Option<&mut ThemePaintCache> {
    if !themes.contains_key(&theme) {
        themes.try_reserve(1).ok()?;
    }
    Some(themes.entry(theme).or_default())
}

impl ThemePaintCache {
    fn resolve(
        &mut self,
        key: TemplateKey,
        source_revision: u64,
        write: impl FnOnce(Option<u32>) -> Option<u32>,
    ) -> Option<u32> {
        if let Some(slot) = self.slots.get_mut(&key) {
            if slot.generation != self.generation || slot.source_revision != source_revision {
                write(Some(slot.index))?;
                slot.generation = self.generation;
                slot.source_revision = source_revision;
            }
            return Some(slot.index);
        }

        self.slots.try_reserve(1).ok()?;
        let index = write(None)?;
        self.slots.insert(
            key,
            CachedSlot {
                index,
                generation: self.generation,
                source_revision,
            },
        );
        Some(index)
    }

    /// Marks all slots stale before recycling the generation counter.
    fn invalidate(&mut self) {
        self.generation += 1;
        if self.generation == INVALID_GENERATION {
            for slot in self.slots.values_mut() {
                slot.generation = INVALID_GENERATION;
            }
            self.generation = 0;
        }
    }
}

#[derive(Debug, Default, Clone)]
struct PayloadRows<T> {
    rows: Vec<T>,
    revision: u64,
    /// Length of the visible prefix. Retained rows beyond it support byte comparisons.
    len: usize,
    /// End of the prefix containing every static slot.
    static_end: usize,
    /// Dynamic slots below `static_end`, with this frame's occupied slots first.
    reusable_slots: Vec<u32>,
    used_reusable_slots: usize,
}

impl<T: Pod> PayloadRows<T> {
    fn begin_frame(&mut self) {
        self.len = self.static_end;
        self.used_reusable_slots = 0;
    }

    fn active(&self) -> &[T] {
        self.rows.get(..self.len).unwrap_or_default()
    }

    fn push_static(&mut self, payload: T) -> Option<u32> {
        if let Some(&index) = self.reusable_slots.get(self.used_reusable_slots) {
            self.write(index as usize, payload)?;
            self.reusable_slots.swap_remove(self.used_reusable_slots);
            return Some(index);
        }

        let index = u32::try_from(self.len).ok()?;
        let enclosed_tail = self.static_end..self.len;
        self.reusable_slots.try_reserve(enclosed_tail.len()).ok()?;
        self.write(self.len, payload)?;
        self.reusable_slots
            .extend(enclosed_tail.map(|index| index as u32));
        self.used_reusable_slots = self.reusable_slots.len();
        self.len += 1;
        self.static_end = self.len;
        Some(index)
    }

    fn push_dynamic(&mut self, payload: T) -> Option<u32> {
        if let Some(&index) = self.reusable_slots.get(self.used_reusable_slots) {
            self.write(index as usize, payload)?;
            self.used_reusable_slots += 1;
            return Some(index);
        }

        let index = u32::try_from(self.len).ok()?;
        self.write(self.len, payload)?;
        self.len += 1;
        Some(index)
    }

    fn write(&mut self, index: usize, payload: T) -> Option<()> {
        if index == self.rows.len() {
            self.rows.try_reserve(1).ok()?;
            self.rows.push(payload);
        } else {
            let row = self.rows.get_mut(index)?;
            if bytemuck::bytes_of(row) == bytemuck::bytes_of(&payload) {
                return Some(());
            }
            *row = payload;
        }
        self.revision = self.revision.wrapping_add(1);
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warmed_dynamic_tail_keeps_vector_capacity() {
        let mut buffer = PaintPayloadBuffer::new();
        let payload = GpuGradientPayload::zeroed();
        for _ in 0..5 {
            assert!(buffer.push_dynamic_gradient(payload).is_some());
        }
        assert!(buffer.take_dirty());
        let capacity = buffer.gradients.rows.capacity();

        buffer.begin_frame();
        assert_eq!(buffer.gradients.rows.capacity(), capacity);
        for _ in 0..5 {
            assert!(buffer.push_dynamic_gradient(payload).is_some());
        }
        assert_eq!(buffer.gradients.rows.capacity(), capacity);
        assert!(!buffer.take_dirty());
    }
}
