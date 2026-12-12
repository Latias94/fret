use std::hash::Hasher;

use fret_render::{ClipShape, DamageRegion, DrawCmd, DrawList, GlyphRunSource, Rect, UiSurface};

use super::{ExtractionHooks, PaintCache, PaintDamage, ScrollPaint, extract_impl};
use crate::{NodeId, UiTree, text::TextLayoutCache};

mod scroll;

#[derive(Debug, Default)]
pub(super) struct Verifier {
    scratch: DrawList,
    damage: Option<Box<PaintDamage>>,
    cached_bytes: Transcript,
    fresh_bytes: Transcript,
}

impl Verifier {
    pub(super) fn begin(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        damage: Option<&PaintDamage>,
        previous: &DrawList,
    ) {
        self.damage =
            damage.map(|damage| Box::new(damage.verification_baseline((tree.id(), root))));
        self.scratch = previous.clone();
    }

    pub(super) fn check<const PUBLIC: bool>(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        scale: f32,
        cached: &DrawList,
        damage: DamageRegion,
    ) {
        let mut fresh = PaintCache {
            bypass_subtrees: true,
            damage: self.damage.take(),
            ..PaintCache::default()
        };
        extract_impl::<PUBLIC>(
            tree,
            root,
            text,
            &mut fresh,
            scale,
            &mut self.scratch,
            ExtractionHooks::default(),
        );
        self.check_lists(tree, root, scale, cached);
        assert_eq!(
            damage,
            fresh.damage_region(),
            "paint cache damage: {:?}",
            (tree.id(), root, scale)
        );
    }

    pub(super) fn check_scroll(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        surface: UiSurface,
        cached: &DrawList,
        scroll: &ScrollPaint,
    ) {
        let scale = surface.scale_factor();
        self.scratch = cached.clone();
        let mut fresh = PaintCache {
            bypass_subtrees: true,
            ..Default::default()
        };
        let mut replay = ScrollPaint::default();
        extract_impl::<false>(
            tree,
            root,
            text,
            &mut fresh,
            scale,
            &mut self.scratch,
            ExtractionHooks {
                scroll_paint: Some(&mut replay),
                scroll_anchors: &scroll.groups,
                ..Default::default()
            },
        );
        let context = (tree.id(), root, scale);
        assert_eq!(
            replay.unsupported, None,
            "scroll cache admission changed: {context:?}"
        );
        assert!(
            replay.update_offsets(tree, scale),
            "scroll cache offsets outside overscan: {context:?}"
        );
        assert_eq!(
            scroll.groups, replay.groups,
            "scroll cache groups: {context:?}"
        );
        assert_eq!(
            scroll.offsets, replay.offsets,
            "scroll cache offsets: {context:?}"
        );
        self.check_lists(tree, root, scale, cached);

        extract_impl::<false>(
            tree,
            root,
            text,
            &mut PaintCache {
                bypass_subtrees: true,
                ..Default::default()
            },
            scale,
            &mut self.scratch,
            ExtractionHooks::default(),
        );
        let (width, height) = surface.logical_size();
        let viewport = Rect::new(0.0, 0.0, width, height);
        let grid = tree.screen_snap(root);
        let cached = scroll::visible(cached, &scroll.offsets, grid, viewport);
        let fresh = scroll::visible(&self.scratch, &[], grid, viewport);
        assert!(
            cached.is_some() && fresh.is_some(),
            "invalid scroll verification stream: {context:?}"
        );
        if let Some((cached, fresh)) = cached.zip(fresh) {
            cached.check(&fresh, context);
        }
    }

    fn check_lists(&mut self, tree: &UiTree, root: NodeId, scale: f32, cached: &DrawList) {
        let list = &self.scratch;
        let context = (tree.id(), root, scale);
        assert_eq!(
            cached.font_scope(),
            list.font_scope(),
            "paint cache font scope: {context:?}"
        );
        assert_eq!(
            cached.pixel_origin().map(f32::to_bits),
            list.pixel_origin().map(f32::to_bits),
            "paint cache pixel grid: {context:?}"
        );
        assert_eq!(
            cached.commands().len(),
            list.commands().len(),
            "paint cache command count: {context:?}"
        );
        assert_eq!(
            cached.glyphs().len(),
            list.glyphs().len(),
            "paint cache glyph count: {context:?}"
        );
        for (index, (left, right)) in cached.glyphs().iter().zip(list.glyphs()).enumerate() {
            assert!(
                left.key == right.key
                    && [left.x, left.y].map(f32::to_bits) == [right.x, right.y].map(f32::to_bits),
                "paint cache glyph {index}: {context:?}"
            );
        }
        assert_eq!(
            cached.icons(),
            list.icons(),
            "paint cache icons: {context:?}"
        );
        for (index, (left, right)) in cached.commands().iter().zip(list.commands()).enumerate() {
            self.cached_bytes.0.clear();
            self.fresh_bytes.0.clear();
            cached.hash_command(left, &mut self.cached_bytes);
            list.hash_command(right, &mut self.fresh_bytes);
            assert!(
                same_slots(cached, left, list, right) && self.cached_bytes.0 == self.fresh_bytes.0,
                "paint cache command {index}: {context:?}\ncached {left:?}\n fresh {right:?}"
            );
            if let (
                DrawCmd::GlyphRun { source: left, .. },
                DrawCmd::GlyphRun { source: right, .. },
            ) = (left, right)
            {
                assert_eq!(
                    cached.glyph_modulations(*left),
                    list.glyph_modulations(*right),
                    "paint cache glyph modulation {index}: {context:?}"
                );
            }
        }
        let rows = |list: &DrawList| list.paint_payloads().map(|rows| rows.cache_key().lengths);
        assert_eq!(
            rows(cached),
            rows(list),
            "paint cache themed payload lengths: {context:?}"
        );
        if let Some((cached, fresh)) = cached.paint_payloads().zip(list.paint_payloads()) {
            assert!(
                cached.gradient_ssbo_bytes() == fresh.gradient_ssbo_bytes(),
                "paint cache gradient rows: {context:?}"
            );
            assert!(
                cached.bg_image_ssbo_bytes() == fresh.bg_image_ssbo_bytes(),
                "paint cache background image rows: {context:?}"
            );
        }
    }
}

/// Compares the exact inputs to DrawList's payload encoder instead of comparing hashes.
/// This includes float bits, shadow and gradient slices, resolved ink rows, and material bytes.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Transcript(Vec<u8>);

impl Transcript {
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

impl Hasher for Transcript {
    fn write(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(&bytes.len().to_ne_bytes());
        self.0.extend_from_slice(bytes);
    }

    fn finish(&self) -> u64 {
        0
    }
}

fn same_slots(cached: &DrawList, left: &DrawCmd, fresh: &DrawList, right: &DrawCmd) -> bool {
    match (left, right) {
        (DrawCmd::SdfQuad { paint: left, .. }, DrawCmd::SdfQuad { paint: right, .. }) => {
            left == right
                && left.and_then(|id| cached.quad_gradient(id))
                    == right.and_then(|id| fresh.quad_gradient(id))
                && left.and_then(|id| cached.quad_paint(id)?.decoration)
                    == right.and_then(|id| fresh.quad_paint(id)?.decoration)
        }
        (DrawCmd::Sprite { paint: left, .. }, DrawCmd::Sprite { paint: right, .. })
        | (
            DrawCmd::ExternalTexture { paint: left, .. },
            DrawCmd::ExternalTexture { paint: right, .. },
        ) => {
            left == right
                && left.and_then(|id| cached.texture_bg_image(id).map(|row| row.index))
                    == right.and_then(|id| fresh.texture_bg_image(id).map(|row| row.index))
        }
        (
            DrawCmd::PushClip(ClipShape::Polygon(left)),
            DrawCmd::PushClip(ClipShape::Polygon(right)),
        ) => left == right,
        (
            DrawCmd::PushLayer {
                color_matrix: left, ..
            },
            DrawCmd::PushLayer {
                color_matrix: right,
                ..
            },
        ) => left == right,
        (DrawCmd::PushTransform(left), DrawCmd::PushTransform(right)) => left == right,
        (
            DrawCmd::CustomMaterial { payload: left, .. },
            DrawCmd::CustomMaterial { payload: right, .. },
        ) => left == right,
        (DrawCmd::GlyphRun { source: left, .. }, DrawCmd::GlyphRun { source: right, .. }) => {
            match (left, right) {
                (
                    GlyphRunSource::Icon { index: left, .. },
                    GlyphRunSource::Icon { index: right, .. },
                ) => left == right,
                _ => left == right,
            }
        }
        _ => true,
    }
}
