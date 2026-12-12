use fret_render::{MAX_BOX_SHADOWS, MAX_GRADIENT_STOPS};
use smallvec::SmallVec;

use super::{MAX_NODES, rect_bits};
use crate::{
    NodeKind, UiTree,
    paint::{PaintContext, PaintExtractionStats, PaintNode},
    spatial::{ProjectionDomain, ProjectionSpace, TransformSpace},
    text::{ResolvedTextStyle, TextContent, TextDirection},
};

/// The inputs inherited across a paint subtree boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::paint) struct InheritedPaint {
    anchor: [u32; 4],
    clip: Option<[u32; 4]>,
    layout_origin: Option<[u32; 2]>,
    world: [[u32; 4]; 4],
    projective: bool,
}

impl InheritedPaint {
    pub(in crate::paint) fn new(
        tree: &UiTree,
        node: PaintNode,
        parent: PaintContext,
    ) -> Option<Self> {
        if parent.subpixel
            || parent.opacity != 1.0
            || parent.space.has_endpoints()
            || parent.space.preserve_pixel_edges
        {
            return None;
        }
        Some(Self {
            anchor: rect_bits(node.rect(tree, parent.layout_origin)?),
            clip: parent.clip.map(rect_bits),
            layout_origin: parent.layout_origin.map(|origin| origin.map(f32::to_bits)),
            world: parent.space.world.matrix().map(|col| col.map(f32::to_bits)),
            projective: matches!(parent.space.world, TransformSpace::Projective(_)),
        })
    }
}

pub(in crate::paint) struct ProbeContext {
    pub(in crate::paint) parent_origin: Option<[f32; 2]>,
    pub(in crate::paint) transforms: bool,
    pub(in crate::paint) root_font_size: f32,
}

pub(in crate::paint) fn supports_rich(
    tree: &UiTree,
    nodes: &[PaintNode],
    context: ProbeContext,
    stats: &mut PaintExtractionStats,
) -> Option<()> {
    let start = nodes[0].end - nodes.len();
    let mut ancestors = SmallVec::<[(usize, [f32; 2]); MAX_NODES]>::new();
    for (index, &node) in nodes.iter().enumerate() {
        let index = index + start;
        while ancestors.last().is_some_and(|&(end, _)| end == index) {
            ancestors.pop();
        }
        let origin = ancestors
            .last()
            .map(|&(_, origin)| origin)
            .or(context.parent_origin);
        let id = node.id;
        stats.probe_node();
        if tree.is_exiting_snapshot(id) || tree.portal_host(id).is_some() {
            return None;
        }
        let bounds = node.rect(tree, origin)?;
        if node.end > index + 1 {
            ancestors.push((node.end, [bounds.x, bounds.y]));
        }
        if context.transforms
            && tree
                .project_box(
                    id,
                    bounds,
                    ProjectionSpace::new(TransformSpace::IDENTITY),
                    None,
                    Some(ProjectionDomain::Paint),
                )
                .space
                .has_endpoints()
        {
            return None;
        }
        if let Some(decoration) = tree.styles.decoration(id) {
            let view = decoration.as_view();
            if view.shadows.len() > MAX_BOX_SHADOWS
                || view
                    .gradient
                    .is_some_and(|gradient| gradient.stops().len() > MAX_GRADIENT_STOPS)
            {
                return None;
            }
        }
        match &tree.kinds[id] {
            NodeKind::RichText(_) => return None,
            NodeKind::Sprite { .. } if tree.resolved_atlas_region(id).is_some() => return None,
            NodeKind::Custom { .. } if tree.material_paint_leases.contains_key(id) => return None,
            _ => {}
        }
        if let Some(content) = tree.text_content(id) {
            let TextContent::Plain(text) = content else {
                return None;
            };
            let (_, style) = tree.text_layout_inputs_at(id, bounds, context.root_font_size);
            if text.len() > 512
                || tree.text_edit(id).is_some()
                || tree.text_presentation(id) != Default::default()
                || style.direction == TextDirection::Rtl
                || (style.direction != TextDirection::Ltr && !text.is_ascii())
                || !supports_text_style(style)
            {
                return None;
            }
        }
    }
    Some(())
}

fn supports_text_style(style: ResolvedTextStyle<'_>) -> bool {
    style.text_effect.is_none()
        && style.text_modifier_range.is_none()
        && style.inline_token_paints.is_empty()
        && !style.font_features.spilled()
        && !style.font_variations.spilled()
        && style.font_family.len() <= 128
        && style.locale.is_none_or(|locale| locale.len() <= 128)
}
