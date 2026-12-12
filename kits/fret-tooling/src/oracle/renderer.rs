use fret_core::{NodeId, UiTree, layout::Display};
use fret_render::{
    Affine2d, BackgroundClip, BorderStyle, DrawCmd, DrawList, GlyphRunSource, PixelSnap, QuadPaint,
};

use super::{Measurements, OracleFinding, OracleStatus, OracleVerdict};

const MIN_FS_SIMPLE_RATIO: f64 = 0.98;

#[derive(Debug, Clone, Copy, Default)]
pub struct RestingQuads {
    eligible: usize,
    total: usize,
}

impl RestingQuads {
    pub fn ratio(self) -> Option<f64> {
        (self.total != 0).then(|| self.eligible as f64 / self.total as f64)
    }

    pub fn finding(self) -> Option<OracleFinding> {
        let ratio = self.ratio()?;
        let verdict = if ratio < MIN_FS_SIMPLE_RATIO {
            OracleVerdict::NeedsReview
        } else {
            OracleVerdict::Pass
        };
        Some(OracleFinding::new(
            "fs_simple_ratio",
            verdict,
            OracleStatus::Measured,
            format!(
                "{} of {} emitted resting quads are eligible for fs_simple (target 98% for flat chrome/grids; rounded or bordered controls intentionally use fs_main SDF)",
                self.eligible, self.total,
            ),
            Measurements::QuadFastPath {
                eligible_quads: self.eligible,
                total_quads: self.total,
                ratio,
                min: MIN_FS_SIMPLE_RATIO,
            },
        ))
    }
}

/// Samples flat-quad shader eligibility on the public resting draw stream, before GPU culling.
pub fn inspect_resting_quads(draw: &DrawList, dpi: f32) -> RestingQuads {
    let mut sample = RestingQuads::default();
    let mut transforms = Vec::new();
    let identity = Affine2d::IDENTITY.matrix();
    let mut world = identity;
    let snap = PixelSnap::new(dpi, Affine2d::IDENTITY);
    for command in draw.commands() {
        match *command {
            DrawCmd::PushTransform(id) => {
                if let Some(local) = draw.transform(id) {
                    transforms.push(world);
                    if *local != identity {
                        world = local.map(|column| {
                            std::array::from_fn(|row| {
                                world[0][row] * column[0]
                                    + world[1][row] * column[1]
                                    + world[2][row] * column[2]
                                    + world[3][row] * column[3]
                            })
                        });
                    }
                }
            }
            DrawCmd::PopTransform => world = transforms.pop().unwrap_or(identity),
            DrawCmd::SdfQuad {
                bounds,
                border_width,
                paint,
                opacity,
                ..
            } if bounds.width > 0.0 && bounds.height > 0.0 && opacity > 0.0 => {
                sample.total += 1;
                // Match fret-wgpu's quad_style packing after screen-space border snapping.
                if world == identity
                    && !snap
                        .map_or(border_width, |snap| snap.border(border_width))
                        .0
                        .into_iter()
                        .any(positive_length)
                    && paint.is_none_or(|id| {
                        draw.quad_paint(id)
                            .is_some_and(|paint| simple_paint(draw, paint))
                    })
                {
                    sample.eligible += 1;
                }
            }
            _ => {}
        }
    }
    sample
}

fn simple_paint(draw: &DrawList, paint: &QuadPaint) -> bool {
    let corners = paint.corners;
    ![
        corners.top_left,
        corners.top_right,
        corners.bottom_right,
        corners.bottom_left,
    ]
    .into_iter()
    .any(positive_length)
        && paint.decoration.is_none_or(|id| {
            draw.decoration(id).is_some_and(|decoration| {
                !(positive_length(decoration.ring_width) && decoration.ring_color.a > 0.0)
                    && decoration.shadows.is_empty()
                    && decoration
                        .gradient
                        .is_none_or(|gradient| gradient.stops().is_empty())
                    && decoration.border_style != BorderStyle::Dashed
                    && decoration.background_clip != BackgroundClip::PaddingBox
            })
        })
}

fn positive_length(value: f32) -> bool {
    value > 0.0 && (12.0 * value).is_finite()
}

pub fn warmed_upload_finding(instance_bytes: u64, atlas_bytes: u64) -> OracleFinding {
    let verdict = if instance_bytes == 0 && atlas_bytes == 0 {
        OracleVerdict::Pass
    } else {
        OracleVerdict::Fail
    };
    OracleFinding::new(
        "warmed_upload_bytes",
        verdict,
        OracleStatus::Enforced,
        format!(
            "The repeated frame uploaded {instance_bytes} instance/clip bytes and {atlas_bytes} atlas bytes"
        ),
        Measurements::RendererUpload {
            instance_bytes,
            atlas_bytes,
        },
    )
}

/// `FRT-RT-013` (`zero-ink-surface`): flags a settled surface with nonempty layout
/// bounds and no visible paint, including paint suppression at zero opacity.
pub fn inspect_zero_ink(tree: &UiTree, root: NodeId, draw: &DrawList) -> Option<OracleFinding> {
    let emitted_primitives = count_visible_primitives(draw);
    if emitted_primitives > 0 {
        return None;
    }
    let mut laid_out_nodes = 0usize;
    let mut paint_hidden_nodes = 0usize;
    let children = tree.children(root);
    let mut stack = Vec::with_capacity(children.len().max(1));
    if children.is_empty() {
        stack.push((root, false));
    } else {
        let root_transparent = tree.style(root).is_some_and(|style| style.opacity <= 0.0);
        stack.extend(children.iter().map(|&child| (child, root_transparent)));
    }
    while let Some((id, transparent_parent)) = stack.pop() {
        let style = tree.style(id);
        if (tree.layers().is_layer_root(id) && !tree.layers().contains(id))
            || style
                .as_ref()
                .is_some_and(|style| style.display == Display::None)
        {
            continue;
        }
        let transparent = transparent_parent || style.is_some_and(|style| style.opacity <= 0.0);
        if tree
            .bounds(id)
            .is_some_and(|bounds| bounds.width > 0.0 && bounds.height > 0.0)
        {
            laid_out_nodes += 1;
            if transparent || !tree.is_painted(id) {
                paint_hidden_nodes += 1;
            }
        }
        stack.extend(tree.children(id).iter().map(|&child| (child, transparent)));
    }
    if laid_out_nodes == 0 {
        return None;
    }
    let (verdict, status, message) = if paint_hidden_nodes > 0 {
        (
            OracleVerdict::Fail,
            OracleStatus::Enforced,
            format!(
                "0 paint primitives emitted across {laid_out_nodes} laid-out nodes ({paint_hidden_nodes} hidden from paint)"
            ),
        )
    } else {
        (
            OracleVerdict::NeedsReview,
            OracleStatus::Measured,
            format!(
                "0 paint primitives emitted across {laid_out_nodes} laid-out nodes (surface is completely transparent or unstyled)"
            ),
        )
    };
    Some(OracleFinding::new(
        "FRT-RT-013",
        verdict,
        status,
        message,
        Measurements::PaintCoverage {
            laid_out_nodes,
            emitted_primitives,
            paint_hidden_nodes,
        },
    ))
}

fn count_visible_primitives(draw: &DrawList) -> usize {
    let mut count = 0usize;
    for command in draw.commands() {
        let visible = match *command {
            DrawCmd::SdfQuad {
                bounds,
                fill,
                border_width,
                paint,
                opacity,
            } => {
                bounds.width > 0.0
                    && bounds.height > 0.0
                    && opacity > 0.0
                    && (fill.a > 0.0
                        || border_width.0.into_iter().any(positive_length)
                        || paint.is_some())
            }
            DrawCmd::Sprite { bounds, tint, .. }
            | DrawCmd::ExternalTexture { bounds, tint, .. } => {
                bounds.width > 0.0 && bounds.height > 0.0 && tint.a > 0.0
            }
            DrawCmd::GlyphRun { source, color, .. } => {
                color.a > 0.0
                    && match source {
                        GlyphRunSource::Text { count, .. }
                        | GlyphRunSource::PrivateText { count, .. } => count > 0,
                        GlyphRunSource::Icon { bounds, .. } => {
                            bounds.width > 0.0 && bounds.height > 0.0
                        }
                    }
            }
            DrawCmd::CustomMaterial {
                bounds,
                opacity,
                vertex_count,
                ..
            } => bounds.width > 0.0 && bounds.height > 0.0 && opacity > 0.0 && vertex_count > 0,
            DrawCmd::BackdropBlur {
                bounds,
                radius,
                opacity,
                ..
            } => bounds.width > 0.0 && bounds.height > 0.0 && radius > 0.0 && opacity > 0.0,
            DrawCmd::RenderSlot { bounds, .. } => bounds.width > 0.0 && bounds.height > 0.0,
            DrawCmd::PushClip(_)
            | DrawCmd::PopClip
            | DrawCmd::PushTransform(_)
            | DrawCmd::PopTransform
            | DrawCmd::PushLayer { .. }
            | DrawCmd::PopLayer => false,
            _ => true,
        };
        if visible {
            count += 1;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_base::{BaseRuntime, UiSurfaceRuntime};
    use fret_core::{layout::ViewportMetrics, paint::PaintCache, text::TextLayoutCache};
    use fret_data::{
        DataStore,
        frame::{SurfaceFrame, SurfaceFrameInput},
        parse_blueprint,
    };
    use fret_render::Rect;

    fn render_story(source: &str) -> (UiTree, NodeId, DrawList) {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut base = BaseRuntime::default();
        let mut mount = base
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Story",
                Default::default(),
            )
            .unwrap();
        let root = mount.root();
        let mut text = TextLayoutCache::new();
        let mut paint = PaintCache::default();
        let mut draw = DrawList::default();
        let input = SurfaceFrameInput::new(root, ViewportMetrics::new([200.0, 100.0]), 1.0, 0.016);
        UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut tree,
                store: &mut store,
                text: &mut text,
                paint_cache: &mut paint,
                draw_list: &mut draw,
            },
            &mut base,
        )
        .step(input, [&mut mount])
        .unwrap();
        (tree, root, draw)
    }

    #[test]
    fn zero_ink_oracle_flags_aria_hidden_and_transparent_surfaces_while_passing_painted_ones() {
        // 1. Painted surface -> None (healthy).
        let (tree, root, draw) = render_story(
            r#"@fret(1)
            export component Story() {
                    box(w: 80px, h: 32px, bg: #3366cc, a11y: .decorative)
            }
            "#,
        );
        assert!(inspect_zero_ink(&tree, root, &draw).is_none());

        // 2. A node hidden from paint still has geometry.
        let (mut tree, root, draw) = render_story(
            r#"@fret(1)
            export component Story() {
                box(w: 80px, h: 32px)
            }
            "#,
        );
        let node = tree.children(root).first().copied().unwrap_or(root);
        let mut semantics = fret_core::semantics::SemanticsNode::default();
        semantics.flags = fret_core::semantics::SemanticsFlags::HIDDEN;
        tree.node_mut(node)
            .unwrap()
            .set_semantics(Some(semantics))
            .unwrap();
        let hidden = inspect_zero_ink(&tree, root, &draw).expect("hidden zero-ink finding");
        assert_eq!(hidden.rule_id, "FRT-RT-013");
        assert_eq!(hidden.verdict, OracleVerdict::Fail);
        assert_eq!(
            hidden.measurements,
            Measurements::PaintCoverage {
                laid_out_nodes: 1,
                emitted_primitives: 0,
                paint_hidden_nodes: 1,
            }
        );

        // 3. Unstyled/transparent laid-out box -> FRT-RT-013 NeedsReview.
        let (tree, root, mut draw) = render_story(
            r#"@fret(1)
            export component Story() {
                box(w: 80px, h: 32px)
            }
            "#,
        );
        let empty = inspect_zero_ink(&tree, root, &draw).expect("transparent zero-ink finding");
        assert_eq!(empty.rule_id, "FRT-RT-013");
        assert_eq!(empty.verdict, OracleVerdict::NeedsReview);
        assert_eq!(
            empty.measurements,
            Measurements::PaintCoverage {
                laid_out_nodes: 1,
                emitted_primitives: 0,
                paint_hidden_nodes: 0,
            }
        );

        // 4. Genuine RenderSlot counts as visible paint -> None.
        draw.push(DrawCmd::RenderSlot {
            id: 1,
            bounds: Rect::new(0.0, 0.0, 80.0, 32.0),
        });
        assert!(inspect_zero_ink(&tree, root, &draw).is_none());

        // 5. Display::None is intentionally unlaid-out -> None.
        let (tree, root, draw) = render_story(
            r#"@fret(1)
            export component Story() {
                box(w: 80px, h: 32px, display: .none)
            }
            "#,
        );
        assert!(inspect_zero_ink(&tree, root, &draw).is_none());
    }
}
