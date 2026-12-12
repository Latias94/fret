use std::ops::Range;

use fret_render::{
    BgImagePayloadIndex, ClipShape, DrawCmd, DrawList, GlyphModulation, GlyphRunSource,
    GpuBgImagePayload, GpuGradientPayload, GradientPayloadIndex, PaintPayloadBuffer,
};
use rustc_hash::FxHashMap;

use super::{InheritedPaint, PaintNode, SubtreeMissReason};
use crate::{
    NodeId, UiTree,
    paint::{PaintContext, PaintDamage, PaintKey},
};

const MAX_RECYCLED_ENTRIES: usize = 16;

#[derive(Debug, Default)]
pub(in crate::paint) struct RichCache {
    entries: FxHashMap<NodeId, Entry>,
    recycled: Vec<Entry>,
    bindings: Vec<ThemeBinding>,
    resolved: Vec<ThemeBinding>,
}

#[derive(Debug, Default)]
struct Entry {
    stamp: Option<Stamp>,
    tracking_damage: bool,
    list: DrawList,
    marks: Vec<(usize, PaintKey)>,
    bindings: Vec<ThemeBinding>,
}

impl Entry {
    fn clear(&mut self) {
        self.stamp = None;
        self.list.clear();
        self.marks.clear();
        self.bindings.clear();
    }
}

#[derive(Debug, Clone, Copy)]
pub(in crate::paint) struct Stamp {
    pub(in crate::paint) revision: u64,
    pub(in crate::paint) inherited: InheritedPaint,
}

type Slots = (Option<GradientPayloadIndex>, Option<BgImagePayloadIndex>);

#[derive(Debug, Clone, Copy)]
struct ThemeBinding {
    command: usize,
    node: NodeId,
    slots: Slots,
}

#[derive(Debug)]
pub(in crate::paint) struct Capture {
    pub(in crate::paint) end: usize,
    pub(in crate::paint) scope_depth: usize,
    node: NodeId,
    command: usize,
    glyph: usize,
    mark: Option<usize>,
    admitted: bool,
    reason: SubtreeMissReason,
    stamp: Stamp,
}

impl Capture {
    pub(in crate::paint) fn disable(&mut self) {
        self.admitted = false;
    }
}

impl RichCache {
    /// Order changes invalidate content, not the storage associated with surviving roots.
    pub(super) fn invalidate(&mut self) {
        for entry in self.entries.values_mut() {
            entry.stamp = None;
        }
    }

    pub(super) fn recycle_invalid(&mut self) {
        for (_, entry) in self.entries.extract_if(|_, entry| entry.stamp.is_none()) {
            recycle(&mut self.recycled, entry);
        }
    }

    pub(in crate::paint) fn try_replay(
        &mut self,
        tree: &UiTree,
        node: PaintNode,
        parent: PaintContext,
        initial: SubtreeMissReason,
        out: &mut DrawList,
        damage: Option<&mut PaintDamage>,
    ) -> Result<(), SubtreeMissReason> {
        let entry = self.entries.get(&node.id).ok_or(initial)?;
        let previous = entry.stamp.ok_or(initial)?;
        if entry.tracking_damage != damage.is_some() {
            return Err(SubtreeMissReason::FirstExtraction);
        }
        let inherited =
            InheritedPaint::new(tree, node, parent).ok_or(SubtreeMissReason::UnsupportedFeature)?;
        if inherited != previous.inherited {
            return Err(SubtreeMissReason::DirtyLayout);
        }
        if tree.subtree_paint_revision(node.id) != previous.revision {
            return Err(SubtreeMissReason::DirtyPaint);
        }
        self.resolved.clear();
        for &binding in &entry.bindings {
            let slots = tree.resolve_themed_background(
                binding.node,
                tree.themed_background(binding.node),
                out,
            );
            if !same_rows(&entry.list, binding.slots, out, slots) {
                return Err(SubtreeMissReason::DirtyPaint);
            }
            self.resolved.push(ThemeBinding { slots, ..binding });
        }
        let command = out.commands().len();
        let copied = Replay::new(&entry.list, 0..entry.list.glyphs().len(), out).commands(
            entry.list.commands(),
            &self.resolved,
            out,
        );
        debug_assert!(
            copied,
            "a resident paint slice must contain only admitted commands"
        );
        if let Some(damage) = damage {
            for &(end, key) in &entry.marks {
                damage.mark_at(key, command + end);
            }
        }
        Ok(())
    }

    pub(in crate::paint) fn discard(&mut self, node: NodeId) {
        if let Some(entry) = self.entries.remove(&node) {
            recycle(&mut self.recycled, entry);
        }
    }

    pub(in crate::paint) fn capture(
        &mut self,
        node: PaintNode,
        scope_depth: usize,
        out: &DrawList,
        damage: Option<&PaintDamage>,
        reason: SubtreeMissReason,
        stamp: Stamp,
    ) -> Capture {
        self.bindings.clear();
        Capture {
            node: node.id,
            end: node.end,
            scope_depth,
            command: out.commands().len(),
            glyph: out.glyphs().len(),
            mark: damage.map(PaintDamage::mark_count),
            admitted: true,
            reason,
            stamp,
        }
    }

    pub(in crate::paint) fn bind_theme(&mut self, node: NodeId, command: usize, slots: Slots) {
        self.bindings.push(ThemeBinding {
            node,
            command,
            slots,
        });
    }

    pub(in crate::paint) fn finish(
        &mut self,
        capture: Capture,
        out: &DrawList,
        damage: Option<&PaintDamage>,
    ) -> SubtreeMissReason {
        let commands = &out.commands()[capture.command..];
        let glyphs = capture.glyph..out.glyphs().len();
        if !capture.admitted || commands.len() > 4_096 || glyphs.len() > 4_096 {
            self.discard(capture.node);
            return SubtreeMissReason::UnsupportedFeature;
        }
        let entry = self
            .entries
            .entry(capture.node)
            .or_insert_with(|| self.recycled.pop().unwrap_or_default());
        entry.clear();
        for binding in &self.bindings {
            let (gradient, image) = binding.slots;
            let slots = (
                gradient
                    .and_then(|index| out.paint_payloads()?.gradient(index).copied())
                    .and_then(|row| entry.list.paint_payloads_mut().push_dynamic_gradient(row)),
                image
                    .and_then(|index| out.paint_payloads()?.bg_image(index).copied())
                    .and_then(|row| entry.list.paint_payloads_mut().push_dynamic_bg_image(row)),
            );
            if !same_rows(out, binding.slots, &entry.list, slots) {
                return SubtreeMissReason::UnsupportedFeature;
            }
            entry.bindings.push(ThemeBinding {
                command: binding.command - capture.command,
                slots,
                ..*binding
            });
        }
        if !Replay::new(out, glyphs, &mut entry.list).commands(
            commands,
            &entry.bindings,
            &mut entry.list,
        ) {
            return SubtreeMissReason::UnsupportedFeature;
        }
        if let Some((damage, mark)) = damage.zip(capture.mark) {
            entry.marks.extend(
                damage
                    .marks_from(mark)
                    .iter()
                    .map(|&(end, key)| (end - capture.command, key)),
            );
        }
        entry.tracking_damage = capture.mark.is_some();
        entry.stamp = Some(capture.stamp);
        capture.reason
    }
}

fn recycle(pool: &mut Vec<Entry>, mut entry: Entry) {
    if pool.len() < MAX_RECYCLED_ENTRIES {
        entry.clear();
        pool.push(entry);
    }
}

fn same_rows(left: &DrawList, old: Slots, right: &DrawList, new: Slots) -> bool {
    let left = left.paint_payloads();
    let right = right.paint_payloads();
    same_row::<GpuGradientPayload>(
        left.map(PaintPayloadBuffer::gradient_ssbo_bytes),
        old.0.map(|index| index.0),
        right.map(PaintPayloadBuffer::gradient_ssbo_bytes),
        new.0.map(|index| index.0),
    ) && same_row::<GpuBgImagePayload>(
        left.map(PaintPayloadBuffer::bg_image_ssbo_bytes),
        old.1.map(|index| index.0),
        right.map(PaintPayloadBuffer::bg_image_ssbo_bytes),
        new.1.map(|index| index.0),
    )
}

fn same_row<Row>(
    old_bytes: Option<&[u8]>,
    old: Option<u32>,
    new_bytes: Option<&[u8]>,
    new: Option<u32>,
) -> bool {
    match (old, new) {
        (None, None) => true,
        (Some(old), Some(new)) => old_bytes
            .and_then(|bytes| bytes.chunks_exact(size_of::<Row>()).nth(old as usize))
            .zip(new_bytes.and_then(|bytes| bytes.chunks_exact(size_of::<Row>()).nth(new as usize)))
            .is_some_and(|(left, right)| left == right),
        _ => false,
    }
}

struct Replay<'a> {
    source: &'a DrawList,
    glyph_base: u32,
    glyph_destination: u32,
}

impl<'a> Replay<'a> {
    fn new(source: &'a DrawList, glyphs: Range<usize>, out: &mut DrawList) -> Self {
        let glyph_base = glyphs.start as u32;
        let glyph_destination = out.glyphs().len() as u32;
        if !glyphs.is_empty() {
            let count = glyphs.len() as u32;
            let glyphs = &source.glyphs()[glyphs];
            let mods = source.glyph_modulations(GlyphRunSource::Text {
                start: glyph_base,
                count,
            });
            if let Some(mods) =
                mods.filter(|mods| mods.iter().any(|&scale| scale != GlyphModulation::IDENTITY))
            {
                out.append_modulated_glyphs_at(glyphs, [0.0; 2], |index| ([0.0; 2], mods[index]));
            } else {
                out.append_glyphs_at(glyphs, [0.0; 2]);
            }
            out.glyphs_mut()[glyph_destination as usize..].copy_from_slice(glyphs);
        }
        Self {
            source,
            glyph_base,
            glyph_destination,
        }
    }

    fn commands(
        &self,
        commands: &[DrawCmd],
        bindings: &[ThemeBinding],
        out: &mut DrawList,
    ) -> bool {
        let source = self.source;
        let mut bindings = bindings.iter().peekable();
        let mut slots = Slots::default();
        for (index, cmd) in commands.iter().enumerate() {
            while let Some(binding) = bindings.next_if(|binding| binding.command == index) {
                slots = binding.slots;
            }
            match *cmd {
                DrawCmd::SdfQuad {
                    bounds,
                    fill,
                    border_width,
                    paint: Some(id),
                    opacity,
                } => {
                    let mut paint = source.quad_paint(id).copied().unwrap_or_default();
                    paint.decoration = paint
                        .decoration
                        .and_then(|id| source.decoration(id))
                        .map(|view| out.push_decoration_view(view));
                    if let Some(gradient) = source.quad_gradient(id).and(slots.0) {
                        out.push_gradient_quad(bounds, gradient, border_width, opacity, paint);
                    } else {
                        out.push_quad(bounds, fill, border_width, opacity, paint);
                    }
                }
                DrawCmd::Sprite {
                    bounds,
                    texture,
                    uv,
                    tint,
                    paint: Some(id),
                } => {
                    let paint = source.texture_paint(id).copied().unwrap_or_default();
                    let fit = source.texture_fit(id).unwrap_or_default();
                    if let Some((image, index)) = source.texture_bg_image(id).zip(slots.1) {
                        out.push_bg_image(bounds, index, paint.corners, image.opacity, image.rtl);
                    } else {
                        out.push_fitted_sprite(bounds, texture, uv, tint, paint, fit);
                    }
                }
                DrawCmd::ExternalTexture {
                    bounds,
                    texture,
                    uv,
                    tint,
                    paint: Some(id),
                } => {
                    let corners = source
                        .texture_paint(id)
                        .map_or_else(Default::default, |paint| paint.corners);
                    out.push_external_texture(bounds, texture, uv, tint, corners);
                }
                DrawCmd::PushClip(ClipShape::Polygon(id)) => {
                    if let Some(polygon) = source.clip_polygon(id) {
                        out.push_clip_polygon(polygon.clone());
                    }
                }
                DrawCmd::PushTransform(id) => {
                    if let Some((&matrix, snap)) =
                        source.transform(id).zip(source.transform_snap(id))
                    {
                        out.push_transform_with_snap(matrix, snap);
                    }
                }
                DrawCmd::PushLayer {
                    opacity,
                    blend_mode,
                    bounds,
                    color_matrix: Some(id),
                } => {
                    let color_matrix = source
                        .color_matrix(id)
                        .map(|&matrix| out.push_color_matrix(matrix));
                    out.push(DrawCmd::PushLayer {
                        opacity,
                        blend_mode,
                        bounds,
                        color_matrix,
                    });
                }
                DrawCmd::CustomMaterial {
                    bounds,
                    material,
                    opacity,
                    payload,
                    vertex_count,
                } => {
                    out.push_material(
                        bounds,
                        material,
                        source.material_payload(payload).unwrap_or_default(),
                        opacity,
                        vertex_count,
                    );
                }
                DrawCmd::GlyphRun {
                    source: run,
                    color,
                    offset,
                    stroke_width,
                    tint_color_glyphs,
                } => {
                    let translate = |start| self.glyph_destination + (start - self.glyph_base);
                    let source = match run {
                        GlyphRunSource::Text { start, count } => GlyphRunSource::Text {
                            start: translate(start),
                            count,
                        },
                        GlyphRunSource::PrivateText { start, count } => {
                            GlyphRunSource::PrivateText {
                                start: translate(start),
                                count,
                            }
                        }
                        GlyphRunSource::Icon { index, bounds } => {
                            if let Some(icon) = source.icons().get(index as usize) {
                                out.push_icon(icon, bounds, color);
                            }
                            continue;
                        }
                    };
                    out.push(DrawCmd::GlyphRun {
                        source,
                        color,
                        offset,
                        stroke_width,
                        tint_color_glyphs,
                    });
                }
                DrawCmd::SdfQuad { paint: None, .. }
                | DrawCmd::Sprite { paint: None, .. }
                | DrawCmd::ExternalTexture { paint: None, .. }
                | DrawCmd::PushClip(ClipShape::Box(_))
                | DrawCmd::PopClip
                | DrawCmd::PopTransform
                | DrawCmd::PushLayer {
                    color_matrix: None, ..
                }
                | DrawCmd::PopLayer
                | DrawCmd::BackdropBlur { .. }
                | DrawCmd::RenderSlot { .. } => out.push(cmd.clone()),
                _ => return false,
            }
        }
        true
    }
}
