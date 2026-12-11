use std::{fmt, num::NonZeroU32};

use fret_render::Color;

use crate::{
    DirtyFlags, NodeId, NodeKind, UiTree,
    runtime::{StrRef, TextLeafPayload},
    text::{ResolvedTextStyle, TextContent, TextOverflow, TextShadow, TextStroke},
};

use super::KindColumn;

#[derive(Debug, Default)]
pub(super) struct TextLeaf {
    payload: TextLeafPayload,
    has_options: bool,
    effects: TextEffects,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct TextEffects {
    pub(crate) stroke: Option<TextStroke>,
    pub(crate) shadow: Option<TextShadow>,
}

impl TextEffects {
    pub(super) fn is_empty(self) -> bool {
        self.stroke.is_none() && self.shadow.is_none()
    }
}

impl KindColumn {
    pub(crate) fn text_content(&self, id: NodeId) -> Option<TextContent<'_>> {
        self.text_leaves
            .get(id)
            .and_then(|leaf| leaf.payload.cached_text.retained())
            .map(TextContent::Plain)
            .or_else(|| self[id].text_content())
    }

    pub(super) fn has_cached_text(&self, id: NodeId) -> bool {
        self.text_leaves
            .get(id)
            .is_some_and(|leaf| leaf.payload.cached_text.retained().is_some())
    }

    pub(super) fn clear_cached_text(&mut self, id: NodeId) -> bool {
        let Some(leaf) = self.text_leaves.get_mut(id) else {
            return false;
        };
        if leaf.payload.cached_text.retained().is_none() {
            return false;
        }
        if leaf.has_options || !leaf.effects.is_empty() {
            leaf.payload.cached_text = Default::default();
        } else {
            self.text_leaves.remove(id);
        }
        true
    }

    pub(crate) fn resolve_text_leaf<'a>(
        &'a self,
        id: NodeId,
        mut style: ResolvedTextStyle<'a>,
    ) -> ResolvedTextStyle<'a> {
        if let Some(leaf) = self.text_leaves.get(id).filter(|leaf| leaf.has_options) {
            style.max_lines = leaf.payload.max_lines.map(NonZeroU32::from);
            style.text_overflow = if leaf.payload.truncate {
                TextOverflow::Ellipsis
            } else {
                TextOverflow::Clip
            };
        }
        style
    }
}

impl UiTree {
    /// Reuses frame string storage, retires completed explicit exit snapshots, and settles
    /// per-frame Mod quota diagnostics.
    ///
    /// Call once per frame only when driving bindings manually without `MountedBundle::flush`;
    /// `MountedBundle::flush` invokes this method itself and clears prior Mod diagnostics on entry.
    pub fn begin_frame(&mut self) {
        self.frame_scratch.reset_frame();
        self.reclaim_exit_snapshots();
        self.check_mod_frame_quotas();
    }

    /// Formats into the current frame's reusable UTF-8 buffer.
    pub fn format_into_scratch(&mut self, args: fmt::Arguments<'_>) -> Option<StrRef> {
        self.frame_scratch.write_fmt(args)
    }

    /// Copies borrowed text into the current frame's reusable UTF-8 buffer.
    pub fn push_scratch_str(&mut self, text: &str) -> Option<StrRef> {
        self.frame_scratch.push_str(text)
    }

    /// Resolves a string handle against the current frame or the supplied read-only bytes.
    pub fn resolve_str<'a>(&'a self, rom: &'a [u8], text: StrRef) -> Option<&'a str> {
        self.frame_scratch.resolve(rom, text)
    }

    /// Applies a frame-local string to an existing display text node.
    /// Returns whether the retained bytes changed.
    pub fn set_node_text_from_scratch(&mut self, id: NodeId, text: StrRef) -> bool {
        text.is_scratch() && self.set_node_text_from_str_ref(id, &[], text)
    }

    /// Copies a checked string into a plain display leaf's reusable storage.
    /// Editable or selectable text continues to use its existing document API.
    pub fn set_node_text_from_str_ref(&mut self, id: NodeId, rom: &[u8], text: StrRef) -> bool {
        if self.text_edits.contains_key(id) || self.is_exiting_snapshot(id) {
            return false;
        }
        let Some(NodeKind::Text(_)) = self.kinds.get(id) else {
            return false;
        };
        let Some(next) = self.frame_scratch.resolve(rom, text) else {
            return false;
        };
        if matches!(self.kinds.text_content(id), Some(TextContent::Plain(text)) if text == next) {
            return false;
        }
        let Some(leaf) = self
            .kinds
            .text_leaves
            .entry(id)
            .map(|entry| entry.or_default())
        else {
            return false;
        };
        if !leaf.payload.cached_text.store(next) {
            return false;
        }
        self.mark_dirty(
            id,
            DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::A11Y,
        );
        true
    }

    /// Borrows the live text used for measurement, painting, and semantics.
    /// Frame-backed display text is retained here independently of the authored `NodeKind`.
    pub fn text_content(&self, id: NodeId) -> Option<TextContent<'_>> {
        self.kinds.text_content(id)
    }

    /// Sets leaf-only options while keeping the leaf's current text and scratch capacity.
    /// The supplied `cached_text` is ignored.
    pub fn set_node_text_leaf_options(&mut self, id: NodeId, payload: TextLeafPayload) -> bool {
        if self.text_content(id).is_none() || self.is_exiting_snapshot(id) {
            return false;
        }
        let Some(leaf) = self
            .kinds
            .text_leaves
            .entry(id)
            .map(|entry| entry.or_default())
        else {
            return false;
        };
        let layout = !leaf.has_options
            || leaf.payload.truncate != payload.truncate
            || leaf.payload.max_lines != payload.max_lines;
        let paint = leaf.payload.text_outline != payload.text_outline
            || leaf.payload.text_shadow != payload.text_shadow;
        leaf.has_options = true;
        leaf.payload.truncate = payload.truncate;
        leaf.payload.max_lines = payload.max_lines;
        leaf.payload.text_outline = payload.text_outline;
        leaf.payload.text_shadow = payload.text_shadow;
        if layout || paint {
            let mut dirty = DirtyFlags::PAINT;
            dirty.set(DirtyFlags::LAYOUT | DirtyFlags::A11Y, layout);
            self.mark_dirty(id, dirty);
        }
        layout || paint
    }

    /// Clears leaf-only text options (`max_lines`/`truncate`) so node `TextStyle`
    /// controls shaping again, while preserving any retained cached text or paint effects.
    pub fn clear_node_text_leaf_options(&mut self, id: NodeId) -> bool {
        if self.is_exiting_snapshot(id) {
            return false;
        }
        let Some(leaf) = self.kinds.text_leaves.get_mut(id) else {
            return false;
        };
        if !leaf.has_options {
            return false;
        }
        leaf.has_options = false;
        leaf.payload.truncate = false;
        leaf.payload.max_lines = None;
        leaf.payload.text_outline = None;
        leaf.payload.text_shadow = None;
        if leaf.payload.cached_text.retained().is_none() && leaf.effects.is_empty() {
            self.kinds.text_leaves.remove(id);
        }
        self.mark_dirty(
            id,
            DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::A11Y,
        );
        true
    }

    /// Borrows the active leaf-only options (`max_lines`/`truncate`) if explicitly set.
    pub fn node_text_leaf_options(&self, id: NodeId) -> Option<&TextLeafPayload> {
        let leaf = self.kinds.text_leaves.get(id)?;
        leaf.has_options.then_some(&leaf.payload)
    }

    /// Borrows the options and retained scratch text of a participating text leaf.
    pub fn node_text_leaf_payload(&self, id: NodeId) -> Option<&TextLeafPayload> {
        Some(&self.kinds.text_leaves.get(id)?.payload)
    }

    /// Publishes evaluated leaf paint expressions without changing shaping metrics.
    pub fn set_node_text_paints(
        &mut self,
        id: NodeId,
        stroke: Option<TextStroke>,
        shadow: Option<TextShadow>,
    ) {
        if self.text_content(id).is_none() || self.is_exiting_snapshot(id) {
            return;
        }
        let effects = TextEffects { stroke, shadow };
        if effects.is_empty() && !self.kinds.text_leaves.contains_key(id) {
            return;
        }
        if let Some(entry) = self.kinds.text_leaves.entry(id) {
            let leaf = entry.or_default();
            if leaf.effects != effects {
                leaf.effects = effects;
                self.mark_dirty(id, DirtyFlags::PAINT);
            }
        }
    }

    pub(super) fn resolve_leaf_text_effects(&self, id: NodeId) -> TextEffects {
        let Some(leaf) = self.kinds.text_leaves.get(id) else {
            return TextEffects::default();
        };
        let raw = &leaf.payload;
        let resolve = |ink| self.resolve_ink(id, ink).unwrap_or(Color::TRANSPARENT);
        TextEffects {
            stroke: leaf.effects.stroke.or_else(|| {
                raw.text_outline.map(|outline| TextStroke {
                    width: outline.width,
                    color: resolve(outline.color),
                })
            }),
            shadow: leaf.effects.shadow.or_else(|| {
                raw.text_shadow.map(|shadow| TextShadow {
                    offset: shadow.offset,
                    color: resolve(shadow.color),
                })
            }),
        }
    }

    pub(crate) fn resolve_text_paint<'a>(
        &self,
        id: NodeId,
        mut style: ResolvedTextStyle<'a>,
    ) -> ResolvedTextStyle<'a> {
        let effects = self.text_effects(id);
        style.stroke = effects.stroke.or(style.stroke);
        style.shadow = effects.shadow.or(style.shadow);
        style
    }

    pub(crate) fn materialize_cached_text_for_editor(&mut self, id: NodeId) {
        if !self.kinds.has_cached_text(id) {
            return;
        }
        if let Some(TextContent::Plain(text)) = self.text_content(id) {
            let text = smol_str::SmolStr::new(text);
            if let Some(NodeKind::Text(authored)) = self.kinds.get_mut(id) {
                *authored = text;
            }
        }
        self.kinds.clear_cached_text(id);
    }
}
