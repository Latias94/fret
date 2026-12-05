use std::iter::successors;

use fret_base::{BaseRuntime, ControlKind, ControlState, PartId};
use fret_core::{
    NodeId, NodeKind, UiTree,
    layout::{Direction, LayoutDirection},
    semantics::{Orientation, SemanticsFlags},
};
use fret_render::{Affine2d, Rect};

use super::{Measurements, OracleFinding, OracleStatus, OracleVerdict};

const EDGE_TOLERANCE: f32 = 0.5;

/// Checks supported controller-part geometry in a settled surface.
///
/// RTL coverage requires an overflowing `ScrollArea` with a distinct vertical
/// track. It uses projected geometry even if the track has faded out.
/// Alignment coverage requires a two-thumb `Slider` with solid box indicators
/// under the same track. Icon ink, custom-painted indicators and horizontal
/// scrollbar corners are not measured. No finding means no applicable evidence.
pub fn inspect_geometry(tree: &UiTree, root: NodeId, base: &BaseRuntime) -> Vec<OracleFinding> {
    tree.node_ids()
        .filter_map(|node| base.state(base.control(node)?))
        .filter(|control| tree.interaction_root(control.node()) == root)
        .filter_map(|control| match control.spec().kind {
            ControlKind::ScrollArea => inspect_rtl_scrollbar(tree, control),
            ControlKind::Slider => inspect_range_fill(tree, control),
            _ => None,
        })
        .collect()
}

fn inspect_rtl_scrollbar(tree: &UiTree, control: &ControlState) -> Option<OracleFinding> {
    let viewport = control.part(PartId("viewport"))?;
    let track = control.part(PartId("vertical-track"))?;
    let overflow = tree.scroll_limit(viewport)[1].abs();
    if !is_rtl(tree, viewport)
        || !overflow.is_finite()
        || overflow <= EDGE_TOLERANCE
        || tree.parent(viewport) != Some(control.node())
        || tree.parent(track) != Some(control.node())
    {
        return None;
    }
    let viewport = projected_rect(tree, viewport, tree.scroll_viewport_rect(viewport)?)?;
    let actual = part_rect(tree, track)?;
    if viewport.width - actual.width <= EDGE_TOLERANCE * 2.0 {
        return None;
    }
    let left = (actual.x - viewport.x).abs();
    let right = (actual.x + actual.width - (viewport.x + viewport.width)).abs();
    let (verdict, status, message) = if left <= EDGE_TOLERANCE {
        (
            OracleVerdict::Pass,
            OracleStatus::Enforced,
            "RTL vertical scrollbar track is on the physical left",
        )
    } else if right <= EDGE_TOLERANCE {
        (
            OracleVerdict::Fail,
            OracleStatus::Enforced,
            "RTL vertical scrollbar track is on the physical right",
        )
    } else {
        (
            OracleVerdict::NeedsReview,
            OracleStatus::Measured,
            "RTL vertical scrollbar track aligns with neither viewport edge",
        )
    };
    let reference = Rect::new(viewport.x, actual.y, actual.width, actual.height);
    Some(
        OracleFinding::new(
            "rtl-scrollbar-side",
            verdict,
            status,
            message,
            geometry(actual, reference),
        )
        .at(tree, track),
    )
}

fn inspect_range_fill(tree: &UiTree, control: &ControlState) -> Option<OracleFinding> {
    let track = control.part(PartId("track"))?;
    let fill = control.part(PartId("fill"))?;
    let mut thumbs = control
        .parts()
        .iter()
        .filter(|part| part.owner.part == PartId("thumb"))
        .map(|part| part.node);
    let [first, second] = [thumbs.next()?, thumbs.next()?];
    if thumbs.next().is_some()
        || [fill, first, second]
            .iter()
            .any(|&part| tree.parent(part) != Some(track) || !solid_box(tree, part))
    {
        return None;
    }
    let axis = match tree.state_attr(track, "data-orientation")? {
        "horizontal" => Orientation::Horizontal,
        "vertical" => Orientation::Vertical,
        _ => return None,
    };
    let segment = |rect: Rect| match axis {
        Orientation::Horizontal => (rect.x, rect.width),
        Orientation::Vertical => (rect.y, rect.height),
    };
    let center = |rect| {
        let (start, extent) = segment(rect);
        start + extent * 0.5
    };
    let first_center = center(part_rect(tree, first)?);
    let second_center = center(part_rect(tree, second)?);
    let start = first_center.min(second_center);
    let end = first_center.max(second_center);
    if end - start <= EDGE_TOLERANCE {
        return None;
    }
    let actual = part_rect(tree, fill)?;
    let (actual_start, extent) = segment(actual);
    let aligned = (actual_start - start).abs() <= EDGE_TOLERANCE
        && (actual_start + extent - end).abs() <= EDGE_TOLERANCE;
    let (verdict, message) = if aligned {
        (
            OracleVerdict::Pass,
            "Range fill endpoints meet both thumb centers",
        )
    } else {
        (
            OracleVerdict::Fail,
            "Range fill endpoints do not meet both thumb centers",
        )
    };
    let reference = match axis {
        Orientation::Horizontal => Rect::new(start, actual.y, end - start, actual.height),
        Orientation::Vertical => Rect::new(actual.x, start, actual.width, end - start),
    };
    Some(
        OracleFinding::new(
            "indicator-geometry-alignment",
            verdict,
            OracleStatus::Enforced,
            message,
            geometry(actual, reference),
        )
        .at(tree, fill),
    )
}

fn geometry(actual: Rect, reference: Rect) -> Measurements {
    Measurements::Geometry {
        bounds: Some(actual),
        clip: Some(reference),
    }
}

fn is_rtl(tree: &UiTree, node: NodeId) -> bool {
    ancestors(tree, node)
        .find_map(|node| match tree.style(node)?.direction {
            LayoutDirection::Inherit => None,
            LayoutDirection::Ltr => Some(Direction::Ltr),
            LayoutDirection::Rtl => Some(Direction::Rtl),
        })
        .unwrap_or_else(|| tree.root_direction())
        == Direction::Rtl
}

fn solid_box(tree: &UiTree, node: NodeId) -> bool {
    matches!(tree.kind(node), Some(NodeKind::Box))
        && ancestors(tree, node).all(|ancestor| {
            tree.style(ancestor).is_some_and(|style| {
                style.opacity > 0.0 && (ancestor != node || style.background.a > 0.0)
            })
        })
}

fn ancestors(tree: &UiTree, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    successors(Some(node), |&node| tree.parent(node))
}

fn part_rect(tree: &UiTree, node: NodeId) -> Option<Rect> {
    let bounds = tree.local_bounds(node)?;
    projected_rect(tree, node, Rect::new(0.0, 0.0, bounds.width, bounds.height))
}

fn projected_rect(tree: &UiTree, node: NodeId, local: Rect) -> Option<Rect> {
    if ancestors(tree, node).any(|ancestor| {
        tree.semantic_flags(ancestor).intersects(
            SemanticsFlags::HIDDEN
                | SemanticsFlags::SECRET
                | SemanticsFlags::AGENT_HIDDEN
                | SemanticsFlags::DEBUG_OVERLAY,
        ) || tree.style(ancestor).is_some_and(|style| {
            [style.reveal_width, style.reveal_height]
                .into_iter()
                .flatten()
                .any(|ratio| ratio < 1.0)
        })
    }) {
        return None;
    }
    let world = axis_aligned(tree.world_affine(node)?)?;
    let rect = world.bounds(local);
    ([rect.x, rect.y, rect.width, rect.height]
        .into_iter()
        .all(f32::is_finite)
        && rect.width > 0.0
        && rect.height > 0.0)
        .then_some(rect)
}

fn axis_aligned(world: Affine2d) -> Option<Affine2d> {
    let [scale_x, skew_y, skew_x, scale_y, _, _] = world.to_cols_array();
    (scale_x > 0.0 && scale_y > 0.0 && skew_y == 0.0 && skew_x == 0.0).then_some(world)
}

#[cfg(test)]
mod tests {
    use fret_base::UiSurfaceRuntime;
    use fret_core::{layout::ViewportMetrics, paint::PaintCache, text::TextLayoutCache};
    use fret_data::{
        DataStore,
        frame::{SurfaceFrame, SurfaceFrameInput},
        parse_blueprint,
    };
    use fret_render::DrawList;

    use super::*;

    fn mounted(source: &str, direction: Direction) -> (UiTree, NodeId, BaseRuntime) {
        let mut tree = UiTree::new();
        tree.set_root_language(direction, None);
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
        let input = SurfaceFrameInput::new(root, ViewportMetrics::new([240.0, 160.0]), 1.0, 0.016);
        for _ in 0..3 {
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
        }
        (tree, root, base)
    }

    fn scroll_area(height: i32, direction_override: &str) -> String {
        format!(
            r#"
            @fret(1)
            template Story {{
                scroll_area {{
                    width: 240px
                    height: 160px
                    flex-direction: "column"
                    visibility: "always"
                    scroll_view @part(viewport) {{
                        key: "viewport"
                        width: 240px
                        height: 160px
                        scroll-axis: "vertical"
                        border-width: 3px
                        {direction_override}
                        box {{ width: 100px; height: {height}px; flex-shrink: 0 }}
                    }}
                    box @part(vertical-track) {{
                        key: "track"
                        width: 8px
                        box @part(vertical-thumb) {{ width: 8px }}
                    }}
                }}
            }}
            "#
        )
    }

    #[test]
    fn rtl_scrollbar_measures_real_padding_edge_and_detects_the_wrong_side() {
        let (mut tree, root, base) = mounted(&scroll_area(320, ""), Direction::Rtl);
        let viewport = tree.find_by_key(root, "viewport").unwrap();
        assert!(tree.scroll_limit(viewport)[1] > 0.0);
        let findings = inspect_geometry(&tree, root, &base);
        let [finding] = findings.as_slice() else {
            panic!("expected measured overflowing scrollbar: {findings:?}");
        };
        assert_eq!(finding.rule_id, "rtl-scrollbar-side");
        assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
        let Measurements::Geometry {
            bounds: Some(bounds),
            clip: Some(expected),
        } = finding.measurements
        else {
            panic!("expected track and target geometry");
        };
        assert_eq!(bounds.x, 3.0);
        assert_eq!(bounds, expected);

        let track = finding.node_id.unwrap();
        let wrong_side = tree.bounds(track).unwrap().translated([226.0, 0.0]);
        tree.node_mut(track)
            .unwrap()
            .set_bounds(wrong_side)
            .unwrap();
        let findings = inspect_geometry(&tree, root, &base);
        assert_eq!(findings[0].verdict, OracleVerdict::Fail, "{findings:?}");
        assert_eq!(findings[0].status, OracleStatus::Enforced);

        tree.node_mut(track)
            .unwrap()
            .set_bounds(wrong_side.translated([-50.0, 0.0]))
            .unwrap();
        let findings = inspect_geometry(&tree, root, &base);
        assert_eq!(
            findings[0].verdict,
            OracleVerdict::NeedsReview,
            "{findings:?}"
        );
        assert_eq!(findings[0].status, OracleStatus::Measured);
    }

    #[test]
    fn rtl_scrollbar_does_not_claim_coverage_without_overflow_or_effective_rtl() {
        for (height, override_, direction) in [
            (40, "", Direction::Rtl),
            (320, "", Direction::Ltr),
            (320, r#"direction: "ltr""#, Direction::Rtl),
        ] {
            let (tree, root, base) = mounted(&scroll_area(height, override_), direction);
            assert!(inspect_geometry(&tree, root, &base).is_empty());
        }
        let (tree, root, base) = mounted(&scroll_area(320, r#"direction: "rtl""#), Direction::Ltr);
        assert_eq!(
            inspect_geometry(&tree, root, &base)[0].verdict,
            OracleVerdict::Pass
        );
    }

    fn slider(orientation: &str, second_thumb: bool, value: &str) -> String {
        let second_thumb = if second_thumb {
            r#"box @part(thumb) { width: 16px; height: 16px; bg: #887766 }"#
        } else {
            ""
        };
        format!(
            r#"
            @fret(1)
            template Story {{
                slider {{
                    orientation: "{orientation}"
                    value: {value}
                    box @part(track) {{
                        width: 120px
                        height: 40px
                        box @part(fill) {{ key: "fill"; bg: #223344 }}
                        box @part(thumb) {{ width: 16px; height: 16px; bg: #887766 }}
                        {second_thumb}
                    }}
                }}
            }}
            "#
        )
    }

    #[test]
    fn range_fill_meets_thumb_centers_and_detects_an_eight_pixel_overshoot() {
        for (orientation, direction) in [
            ("horizontal", Direction::Ltr),
            ("horizontal", Direction::Rtl),
            ("vertical", Direction::Ltr),
        ] {
            let (mut tree, root, base) = mounted(&slider(orientation, true, "[25, 80]"), direction);
            let findings = inspect_geometry(&tree, root, &base);
            let [finding] = findings.as_slice() else {
                panic!("expected measured two-thumb slider: {findings:?}");
            };
            assert_eq!(finding.rule_id, "indicator-geometry-alignment");
            assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
            let fill = finding.node_id.unwrap();
            let mut bounds = tree.bounds(fill).unwrap();
            if orientation == "horizontal" {
                bounds.width += 8.0;
            } else {
                bounds.height += 8.0;
            }
            tree.node_mut(fill).unwrap().set_bounds(bounds).unwrap();
            let findings = inspect_geometry(&tree, root, &base);
            assert_eq!(findings[0].verdict, OracleVerdict::Fail, "{findings:?}");
            assert_eq!(findings[0].status, OracleStatus::Enforced);
        }
    }

    #[test]
    fn range_fill_omits_single_thumb_and_coincident_endpoints() {
        for (second_thumb, value) in [(false, "25"), (true, "[25, 25]")] {
            let (tree, root, base) =
                mounted(&slider("horizontal", second_thumb, value), Direction::Ltr);
            assert!(inspect_geometry(&tree, root, &base).is_empty());
        }
    }
}
