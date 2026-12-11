#![forbid(unsafe_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use allocation_counter::measure;
use fret_core::behaviors::scope::ScopeRecord;
use fret_core::behaviors::{
    Animation, Curve, DismissAttempt, DismissReason, FloatingSpec, KeyframeTrack, Layer, LayerKind,
    MotionProperty, OpenPresentation, OpeningId, OutsidePressPolicy, Placement, PlacementPipeline,
    PlacementSize, PlacementStatus, PlacementStep, PlacementTarget, PortalClip, PortalHost,
    PortalModal, PresentationDestination, PresentationSource, PresentationUpdate, TransitionSpec,
};
use fret_core::input::PointerPhase;
use fret_core::layout::{
    AnchorPlacement, AnchorPlacementSpec, AxisSizing, ContainerTopology, Display, LayoutPass,
    Length, Overflow, Position, RootSizing, Size, ViewportMetrics,
};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::semantics::SemanticsFlags;
use fret_core::text::TextLayoutCache;
use fret_core::{
    ActionId, ActiveInputDevice, ChangeSource, CommandDescriptor, CommitPolicy, ContextFallback,
    DirtyFlags, EditMode, FocusMode, InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, NodeStyle,
    PathId, PointerButton, PointerId, PseudoState, ScopeExtent, ScopeKind, SeatId, Transform2d,
    TreeError, UiAction, UiTree, UiValue, WriteBinding,
};
use fret_render::{Color, DrawCmd, DrawList, Rect};

const VIEW: [f32; 2] = [240.0, 180.0];

fn pass<'a>(surface: NodeId) -> LayoutPass<'a> {
    LayoutPass::new(ViewportMetrics::new(VIEW)).for_root(surface, RootSizing::Surface)
}

fn full_pass() -> LayoutPass<'static> {
    LayoutPass::new(ViewportMetrics::new(VIEW))
}

fn fixed([x, y, width, height]: [f32; 4]) -> NodeStyle {
    use AxisSizing::Fixed;
    use Length::Px;
    NodeStyle::default().with(|style| {
        style.topology = Some(ContainerTopology::Stack);
        style.w = Some(Fixed(Px(width)));
        style.h = Some(Fixed(Px(height)));
        style.offset_x = Some(Px(x));
        style.offset_y = Some(Px(y));
        style.focus_mode = FocusMode::All;
    })
}

fn child(tree: &mut UiTree, parent: NodeId, rect: [f32; 4]) -> NodeId {
    tree.spawn_child(parent, NodeKind::Box, fixed(rect))
        .unwrap()
}

fn surface(tree: &mut UiTree) -> NodeId {
    tree.spawn(NodeKind::Box, fixed([0.0, 0.0, VIEW[0], VIEW[1]]))
}

fn host(tree: &UiTree, surface: NodeId, panel: NodeId) -> PortalHost {
    tree.capture_portal_host(surface, panel, PortalClip::Surface, PortalModal::Local)
        .unwrap()
}

fn overlay(tree: &UiTree, host: PortalHost, layer: Layer) -> OpenPresentation<'static> {
    OpenPresentation::portal_overlay(host, layer, tree.capture_presentation_seat(SeatId::PRIMARY))
}

fn anchor_spec(target: NodeId, placement: AnchorPlacement) -> AnchorPlacementSpec {
    AnchorPlacementSpec {
        target,
        placement,
        offset: [0.0; 2],
        flip: false,
        clamp_to_viewport: false,
    }
}

fn floating(target: NodeId) -> FloatingSpec {
    FloatingSpec::new(
        PlacementTarget::Anchor(target),
        AnchorPlacement::BottomStart,
    )
}

fn floating_layer(surface: NodeId, layer: Layer, spec: FloatingSpec) -> OpenPresentation<'static> {
    let mut request = OpenPresentation::surface(surface, layer);
    request.floating = Some(spec);
    request
}

fn positioned_layer(root: NodeId, kind: LayerKind, target: PlacementTarget) -> Layer {
    Layer::new(root, kind).with(|layer| layer.placement_target = Some(target))
}

fn match_width(target: PlacementTarget) -> FloatingSpec {
    let mut spec = FloatingSpec::new(target, AnchorPlacement::BottomStart);
    spec.pipeline = PlacementPipeline::try_from_steps(&[PlacementStep::Size(
        PlacementSize::MATCH_ANCHOR_WIDTH,
    )])
    .unwrap();
    spec
}

fn matched_popup(tree: &mut UiTree, surface: NodeId) -> (NodeId, OpeningId) {
    let popup = child(tree, surface, [0.0, 0.0, 17.0, 12.0]);
    let opening = tree
        .open_presentation(floating_layer(
            surface,
            Layer::new(popup, LayerKind::Persistent),
            match_width(PlacementTarget::Rect(Rect::new(20.0, 20.0, 30.0, 10.0))),
        ))
        .unwrap();
    (popup, opening)
}

fn set_matched_reference(tree: &mut UiTree, opening: OpeningId, rect: Rect) {
    tree.update_presentation(
        opening,
        PresentationUpdate {
            floating: Some(Some(match_width(PlacementTarget::Rect(rect)))),
            ..Default::default()
        },
    )
    .unwrap();
}

fn anchored_popup(tree: &mut UiTree, surface: NodeId) -> (NodeId, NodeId) {
    let anchor = child(tree, surface, [20.0, 20.0, 30.0, 10.0]);
    let popup = child(tree, surface, [0.0, 0.0, 16.0, 12.0]);
    tree.open_presentation(floating_layer(
        surface,
        Layer::new(popup, LayerKind::Persistent),
        floating(anchor),
    ))
    .unwrap();
    (anchor, popup)
}

fn move_node(tree: &mut UiTree, node: NodeId, translate: [f32; 2]) {
    assert!(
        tree.node_mut(node)
            .unwrap()
            .set_transform(Transform2d {
                translate,
                ..Default::default()
            })
            .unwrap()
    );
}

fn receipt(tree: &mut UiTree, surface: NodeId, seat: SeatId) -> DismissAttempt {
    assert!(
        tree.dispatch(
            surface,
            InputEvent::Cancel {
                seat,
                device: ActiveInputDevice::Gamepad
            },
            Default::default()
        )
        .consumed
    );
    let attempt = tree.drain_dismiss_attempts().next().unwrap();
    assert_eq!((attempt.surface, attempt.seat), (surface, seat));
    attempt
}

fn managed(root: NodeId, kind: LayerKind) -> Layer {
    Layer::new(root, kind).with(|layer| {
        layer.managed_dismissal = true;
        layer.dismiss_on_escape = true;
        layer.dismiss_on_backdrop = true;
    })
}

fn write_on_change(path: u32) -> WriteBinding {
    WriteBinding {
        path: PathId(path),
        commit: CommitPolicy::Change,
    }
}

fn dismissed_open_paths(tree: &mut UiTree) -> Vec<PathId> {
    tree.drain_actions()
        .filter_map(|action| match action {
            UiAction::SetPath {
                path,
                mode: EditMode::Absolute(UiValue::Bool(false)),
                ..
            } => Some(path),
            _ => None,
        })
        .collect()
}

fn paint_fills(tree: &UiTree, surface: NodeId, fill: Color) -> usize {
    let mut draw = DrawList::new();
    extract_draw_list(
        tree,
        surface,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    draw.commands()
        .iter()
        .filter(|command| matches!(command, DrawCmd::SdfQuad { fill: color, .. } if *color == fill))
        .count()
}

#[test]
fn warmed_overlay_remeasures_on_a_fresh_thread() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let (popup, opening) = matched_popup(&mut tree, root);
    tree.layout(full_pass());
    assert_eq!(tree.local_bounds(popup).unwrap().width, 30.0);

    std::thread::spawn(move || {
        set_matched_reference(&mut tree, opening, Rect::new(20.0, 20.0, 60.0, 10.0));
        tree.layout(full_pass());
        assert_eq!(tree.local_bounds(popup).unwrap().width, 60.0);
    })
    .join()
    .unwrap();
}

#[test]
fn unscoped_layout_requests_remeasurement_but_translation_reuses_measurement() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let (popup, opening) = matched_popup(&mut tree, root);
    tree.layout(full_pass());
    assert!(!tree.needs_layout(&full_pass()));
    assert!(tree.has_settled_surface_layout(root));
    assert_eq!(tree.local_bounds(popup).unwrap().width, 30.0);

    tree.track_layout_solves(true);
    set_matched_reference(&mut tree, opening, Rect::new(20.0, 20.0, 60.0, 10.0));
    assert!(tree.needs_layout(&full_pass()));
    assert!(!tree.has_settled_surface_layout(root));
    tree.reconcile_pointer_hover(root);
    assert!(tree.needs_layout(&full_pass()));
    assert!(!tree.has_settled_surface_layout(root));
    assert_eq!(tree.layout_solve_count(), 0);
    tree.layout(full_pass());
    assert!(tree.layout_root_solve_count(popup) > 0);
    assert_eq!(tree.local_bounds(popup).unwrap().width, 60.0);
    assert!(tree.has_settled_surface_layout(root));

    tree.track_layout_solves(true);
    set_matched_reference(&mut tree, opening, Rect::new(26.0, 24.0, 60.0, 10.0));
    tree.reconcile_pointer_hover(root);
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(26.0, 34.0, 60.0, 12.0))
    );
    tree.layout(full_pass());
    assert_eq!(tree.layout_solve_count(), 0);
    assert!(!tree.needs_layout(&full_pass()));
}

#[test]
fn an_unscoped_pass_detects_an_anchor_width_edit_before_hover_reconciliation() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let anchor = child(&mut tree, root, [20.0, 20.0, 30.0, 10.0]);
    let popup = child(&mut tree, root, [0.0, 0.0, 17.0, 12.0]);
    tree.open_presentation(floating_layer(
        root,
        Layer::new(popup, LayerKind::Persistent),
        match_width(PlacementTarget::Anchor(anchor)),
    ))
    .unwrap();
    tree.layout(full_pass());
    assert_eq!(tree.layer_placement(popup).unwrap().bounds.width, 30.0);

    let update_anchor = |tree: &mut UiTree, x| {
        tree.node_mut(anchor)
            .unwrap()
            .set_bounds(Rect::new(x, 20.0, 60.0, 10.0))
            .unwrap();
    };
    update_anchor(&mut tree, 20.0);
    assert!(tree.needs_layout(&full_pass()));
    assert!(!tree.has_settled_surface_layout(root));
    tree.layout(full_pass());
    assert_eq!(tree.layer_placement(popup).unwrap().bounds.width, 60.0);
    assert!(tree.has_settled_surface_layout(root));

    tree.track_layout_solves(true);
    update_anchor(&mut tree, 42.0);
    tree.layout(full_pass());
    assert_eq!(tree.layout_solve_count(), 0);
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(42.0, 30.0, 60.0, 12.0))
    );
}

#[test]
fn width_only_remeasure_advances_settlement_without_publishing_new_metrics() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let (popup, opening) = matched_popup(&mut tree, root);
    tree.layout(full_pass());
    let before = tree.layer_placement(popup).unwrap();
    assert_eq!(before.bounds.width, 30.0);
    assert_eq!(before.available_size, [220.0, 150.0]);
    let settled = tree.settled_layout_revision();
    let metrics = tree.placement_metrics_revision();

    set_matched_reference(&mut tree, opening, Rect::new(20.0, 20.0, 60.0, 10.0));
    tree.layout(full_pass());
    let after = tree.layer_placement(popup).unwrap();
    assert_eq!(after.bounds.width, 60.0);
    assert_eq!(after.available_size, before.available_size);
    assert!(tree.settled_layout_revision() > settled);
    assert_eq!(tree.placement_metrics_revision(), metrics);
}

#[test]
fn placement_metrics_from_layout_feedback_do_not_rearm_feedback() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let (anchor, popup) = anchored_popup(&mut tree, root);
    tree.layout(full_pass());
    let before = tree.layer_placement(popup).unwrap().available_size;
    let settled = tree.settled_layout_revision();
    let metrics = tree.placement_metrics_revision();
    let feedback = tree.layout_feedback_revision();

    tree.with_layout_feedback(|tree| move_node(tree, anchor, [0.0, 12.0]));
    tree.layout(full_pass());
    let updated = tree.layer_placement(popup).unwrap().available_size;
    assert_eq!(updated, [before[0], before[1] - 12.0]);
    assert!(tree.settled_layout_revision() > settled);
    assert_eq!(tree.placement_metrics_revision(), metrics + 1);
    assert_eq!(tree.layout_feedback_revision(), feedback);

    move_node(&mut tree, anchor, [0.0, 20.0]);
    tree.layout(full_pass());
    assert_eq!(
        tree.layer_placement(popup).unwrap().available_size,
        [before[0], before[1] - 20.0]
    );
    assert!(tree.layout_feedback_revision() > feedback);
}

#[test]
fn feedback_triggered_detachment_hides_the_popup_without_rearming_feedback() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let anchor = child(&mut tree, root, [20.0, 20.0, 30.0, 10.0]);
    let popup = child(&mut tree, root, [0.0, 0.0, 17.0, 12.0]);
    tree.open_presentation(floating_layer(
        root,
        Layer::new(popup, LayerKind::Persistent).with(|layer| {
            layer.hide_when_detached = true;
            layer.hide_on_close = true;
        }),
        floating(anchor),
    ))
    .unwrap();
    tree.layout(full_pass());
    assert!(tree.layer_placement(popup).is_some());
    let revision = tree.layout_feedback_revision();
    let metrics = tree.placement_metrics_revision();

    tree.with_layout_feedback(|tree| move_node(tree, anchor, [300.0, 0.0]));
    tree.layout(full_pass());
    assert!(tree.opening_id(popup).is_none());
    assert_eq!(tree.style(popup).unwrap().display, Display::None);
    assert_eq!(tree.placement_metrics_revision(), metrics + 1);
    assert_eq!(tree.layout_feedback_revision(), revision);
    tree.layout(full_pass());
    assert_eq!(tree.layout_feedback_revision(), revision);
}

#[test]
fn layout_publication_and_feedback_provenance_recover_after_unwinding() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let anchor = child(&mut tree, root, [20.0, 20.0, 30.0, 10.0]);
    let popup = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_presentation(floating_layer(
        root,
        Layer::new(popup, LayerKind::Persistent),
        floating(anchor),
    ))
    .unwrap();
    let revisions = |tree: &UiTree| {
        [
            tree.settled_layout_revision(),
            tree.placement_metrics_revision(),
            tree.layout_feedback_revision(),
        ]
    };
    let before = revisions(&tree);
    let failed = catch_unwind(AssertUnwindSafe(|| {
        tree.layout(pass(root).with_measure(&mut |id, _, _, _, _| {
            assert_ne!(id, popup, "host leaf measure failed");
            Size::new(17.0, 12.0)
        }));
    }));
    assert!(failed.is_err());
    assert!(!tree.has_settled_surface_layout(root));
    tree.layout(pass(root).with_measure(&mut |_, _, _, _, _| Size::new(17.0, 12.0)));
    assert!(tree.has_settled_surface_layout(root));
    assert_eq!(
        tree.layer_placement(popup).unwrap().bounds,
        Rect::new(20.0, 30.0, 17.0, 12.0)
    );
    let after = revisions(&tree);
    assert!(
        after
            .into_iter()
            .zip(before)
            .all(|(after, before)| after > before)
    );

    let failed = catch_unwind(AssertUnwindSafe(|| {
        tree.with_layout_feedback(|tree| {
            move_node(tree, anchor, [0.0, 10.0]);
            panic!("host layout feedback failed");
        });
    }));
    assert!(failed.is_err());
    move_node(&mut tree, anchor, [0.0, 20.0]);
    tree.layout(pass(root));
    assert_eq!(tree.layer_placement(popup).unwrap().bounds.y, 50.0);
    assert!(
        revisions(&tree)
            .into_iter()
            .zip(after)
            .all(|(after, before)| after > before)
    );
}

#[test]
fn manual_anchor_bounds_refresh_placement_during_hover_reconciliation() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let (anchor, popup) = anchored_popup(&mut tree, root);
    tree.layout(full_pass());
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(20.0, 30.0, 16.0, 12.0))
    );
    tree.track_layout_solves(true);

    tree.node_mut(anchor)
        .unwrap()
        .set_bounds(Rect::new(48.0, 36.0, 30.0, 10.0))
        .unwrap();
    tree.reconcile_pointer_hover(root);
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(48.0, 46.0, 16.0, 12.0))
    );
    assert_eq!(tree.layout_solve_count(), 0);
}

#[test]
fn flip_samples_refresh_an_overlay_anchored_to_the_animated_node() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let (anchor, popup) = anchored_popup(&mut tree, root);
    tree.layout(full_pass());
    tree.set_layout_transition(
        anchor,
        Some(TransitionSpec {
            duration: 1.0,
            curve: Curve::Linear,
        }),
    );
    tree.node_mut(anchor)
        .unwrap()
        .set_style(fixed([60.0, 20.0, 30.0, 10.0]))
        .unwrap();
    tree.layout(full_pass());
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(20.0, 30.0, 16.0, 12.0))
    );
    tree.track_layout_solves(true);

    assert!(tree.tick_animations(0.5));
    assert_eq!(
        tree.visual_bounds(anchor),
        Some(Rect::new(40.0, 20.0, 30.0, 10.0))
    );
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(40.0, 30.0, 16.0, 12.0))
    );
    assert_eq!(tree.layout_solve_count(), 0);
}

#[test]
fn mount_clipped_popover_follows_its_persistent_layer_in_the_same_pass() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let anchor = child(&mut tree, root, [20.0, 20.0, 20.0, 10.0]);
    let persistent = child(&mut tree, root, [0.0, 0.0, 100.0, 80.0]);
    let mount = child(&mut tree, persistent, [10.0, 8.0, 60.0, 40.0]);
    let popup = child(&mut tree, mount, [0.0, 0.0, 20.0, 12.0]);
    let lifetime = Arc::new(());
    tree.set_mount_interaction_limits(mount, Arc::downgrade(&lifetime), 2, 0)
        .unwrap();
    tree.open_presentation(floating_layer(
        root,
        Layer::new(persistent, LayerKind::Persistent),
        floating(anchor),
    ))
    .unwrap();
    tree.layout(full_pass());
    tree.open_presentation(floating_layer(
        root,
        Layer::new(popup, LayerKind::Popover),
        FloatingSpec::new(PlacementTarget::ViewportCenter, AnchorPlacement::Bottom),
    ))
    .unwrap();
    tree.layout(full_pass());
    let paint: Vec<_> = tree
        .layers()
        .paint_order()
        .map(|layer| layer.root)
        .collect();
    assert_eq!(paint, [popup, persistent]);
    assert_eq!(tree.layer_logical_opener(popup), None);
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(50.0, 52.0, 20.0, 12.0))
    );

    move_node(&mut tree, anchor, [80.0, 30.0]);
    tree.layout(full_pass());
    assert_eq!(
        tree.visual_bounds(mount),
        Some(Rect::new(110.0, 68.0, 60.0, 40.0))
    );
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(130.0, 82.0, 20.0, 12.0))
    );
}

#[test]
fn opening_rejects_a_cycle_through_a_mount_clip() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let persistent = child(&mut tree, root, [10.0, 10.0, 100.0, 80.0]);
    let mount = child(&mut tree, persistent, [10.0, 8.0, 60.0, 40.0]);
    let popup = child(&mut tree, mount, [0.0, 0.0, 20.0, 12.0]);
    let bridge = child(&mut tree, root, [0.0, 0.0, 12.0, 8.0]);
    let lifetime = Arc::new(());
    tree.set_mount_interaction_limits(mount, Arc::downgrade(&lifetime), 2, 0)
        .unwrap();
    tree.layout(full_pass());
    tree.open_presentation(floating_layer(
        root,
        Layer::new(popup, LayerKind::Popover),
        FloatingSpec::new(PlacementTarget::ViewportCenter, AnchorPlacement::Bottom),
    ))
    .unwrap();
    tree.open_presentation(floating_layer(
        root,
        Layer::new(bridge, LayerKind::Persistent),
        floating(popup),
    ))
    .unwrap();
    tree.layout(full_pass());
    assert!(tree.layer_placement(popup).is_some());
    assert!(tree.layer_placement(bridge).is_some());

    let before = snapshot(&tree);
    assert_eq!(
        tree.open_presentation(floating_layer(
            root,
            Layer::new(persistent, LayerKind::Persistent),
            floating(bridge),
        )),
        Err(TreeError::InvalidLayer)
    );
    assert_eq!(snapshot(&tree), before);
}

#[test]
fn a_late_mount_repositions_an_open_viewport_centered_layer() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let mount = child(&mut tree, root, [0.0, 0.0, 60.0, 40.0]);
    let popup = child(&mut tree, mount, [0.0, 0.0, 20.0, 12.0]);
    let opening = tree
        .open_presentation(floating_layer(
            root,
            Layer::new(popup, LayerKind::Popover),
            FloatingSpec::new(PlacementTarget::ViewportCenter, AnchorPlacement::Bottom),
        ))
        .unwrap();
    tree.layout(pass(root));
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(110.0, 84.0, 20.0, 12.0))
    );

    let lifetime = Arc::new(());
    tree.set_mount_interaction_limits(mount, Arc::downgrade(&lifetime), 1, 0)
        .unwrap();
    tree.layout(pass(root));
    assert_eq!(tree.opening_id(popup), Some(opening));
    assert_eq!(
        tree.layer_placement(popup).unwrap().bounds,
        Rect::new(20.0, 14.0, 20.0, 12.0)
    );
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(20.0, 14.0, 20.0, 12.0))
    );
}

#[test]
fn moving_only_an_anchor_or_opener_to_a_sibling_mount_releases_the_overlay_slot() {
    for move_anchor in [true, false] {
        let mut tree = UiTree::new();
        let root = surface(&mut tree);
        let left = child(&mut tree, root, [0.0, 0.0, 100.0, 120.0]);
        let right = child(&mut tree, root, [110.0, 0.0, 100.0, 120.0]);
        let opener = child(&mut tree, left, [10.0, 10.0, 20.0, 10.0]);
        let anchor = child(&mut tree, left, [40.0, 10.0, 20.0, 10.0]);
        let popup = child(&mut tree, left, [0.0, 0.0, 17.0, 12.0]);
        let lifetime = Arc::new(());
        for mount in [left, right] {
            tree.set_mount_interaction_limits(mount, Arc::downgrade(&lifetime), 1, 0)
                .unwrap();
        }
        let mut request = floating_layer(
            root,
            Layer::new(popup, LayerKind::Popover),
            floating(anchor),
        );
        request.source = PresentationSource::Anchor(opener);
        let opening = tree.open_presentation(request).unwrap();
        tree.layout(pass(root));
        assert_eq!(tree.opening_id(popup), Some(opening));
        assert_eq!(tree.layer_logical_opener(popup), tree.occupant_id(opener));
        assert_eq!(
            tree.layer_placement(popup).unwrap().target,
            PlacementTarget::Anchor(anchor)
        );
        assert_eq!(
            tree.check_mount_interaction_limits(left, 0, 0),
            Err(TreeError::MountOverlayLimit(0))
        );

        let moved = if move_anchor { anchor } else { opener };
        tree.append_child(right, moved).unwrap();
        assert_eq!(tree.parent(moved), Some(right));
        assert_eq!(tree.parent(popup), Some(left));
        assert_eq!(tree.opening_id(popup), None, "moved {moved:?}");
        assert!(!tree.layers().contains(popup));
        assert_eq!(tree.check_mount_interaction_limits(left, 0, 0), Ok(()));
    }
}

#[test]
fn reparenting_an_anchor_between_tooltips_inheriting_different_mounts_retires_the_popup() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let left = child(&mut tree, root, [0.0, 0.0, 100.0, 120.0]);
    let right = child(&mut tree, root, [110.0, 0.0, 100.0, 120.0]);
    let left_host = child(&mut tree, left, [5.0, 5.0, 20.0, 10.0]);
    let right_host = child(&mut tree, right, [5.0, 5.0, 20.0, 10.0]);
    let opener = child(&mut tree, left, [10.0, 20.0, 20.0, 10.0]);
    let popup = child(&mut tree, left, [0.0, 0.0, 17.0, 12.0]);
    // Both tooltips sit outside lexical mounts and inherit mount A / B via their anchors.
    let tip_a = child(&mut tree, root, [0.0, 0.0, 40.0, 20.0]);
    let tip_b = child(&mut tree, root, [0.0, 0.0, 40.0, 20.0]);
    let anchor = child(&mut tree, tip_a, [4.0, 4.0, 12.0, 8.0]);
    let lifetime = Arc::new(());
    for mount in [left, right] {
        tree.set_mount_interaction_limits(mount, Arc::downgrade(&lifetime), 2, 0)
            .unwrap();
    }
    tree.open_layer(
        root,
        Layer::new(tip_a, LayerKind::Tooltip).with(|layer| layer.anchor = Some(left_host)),
    )
    .unwrap();
    tree.open_layer(
        root,
        Layer::new(tip_b, LayerKind::Tooltip).with(|layer| layer.anchor = Some(right_host)),
    )
    .unwrap();
    let mut request = floating_layer(
        root,
        Layer::new(popup, LayerKind::Popover),
        floating(anchor),
    );
    request.source = PresentationSource::Anchor(opener);
    let opening = tree.open_presentation(request).unwrap();
    tree.layout(pass(root));
    assert_eq!(tree.opening_id(popup), Some(opening));
    assert_eq!(
        tree.check_mount_interaction_limits(left, 1, 0),
        Err(TreeError::MountOverlayLimit(1))
    );

    tree.append_child(tip_b, anchor).unwrap();
    assert_eq!(tree.parent(anchor), Some(tip_b));
    assert_eq!(tree.opening_id(popup), None);
    assert!(!tree.layers().contains(popup));
    assert_eq!(tree.check_mount_interaction_limits(left, 1, 0), Ok(()));
}

#[test]
fn reparenting_a_nested_tooltip_into_its_parent_tooltips_effective_mount_closes_it() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let mount_a = child(&mut tree, root, [0.0, 0.0, 100.0, 120.0]);
    let mount_b = child(&mut tree, root, [110.0, 0.0, 100.0, 120.0]);
    let anchor_a = child(&mut tree, mount_a, [10.0, 10.0, 20.0, 10.0]);
    let anchor_b = child(&mut tree, mount_b, [10.0, 10.0, 20.0, 10.0]);
    let outer = child(&mut tree, root, [0.0, 0.0, 40.0, 20.0]);
    let inner = child(&mut tree, outer, [0.0, 0.0, 20.0, 12.0]);
    let lifetime = Arc::new(());
    for mount in [mount_a, mount_b] {
        tree.set_mount_interaction_limits(mount, Arc::downgrade(&lifetime), 1, 0)
            .unwrap();
    }
    tree.open_layer(
        root,
        Layer::new(inner, LayerKind::Tooltip).with(|layer| layer.anchor = Some(anchor_b)),
    )
    .unwrap();
    tree.open_layer(
        root,
        Layer::new(outer, LayerKind::Tooltip).with(|layer| layer.anchor = Some(anchor_a)),
    )
    .unwrap();
    assert_eq!(
        tree.check_mount_interaction_limits(mount_b, 0, 0),
        Err(TreeError::MountOverlayLimit(0))
    );

    tree.append_child(mount_a, inner).unwrap();
    assert_eq!(tree.opening_id(inner), None);
    assert!(!tree.layers().contains(inner));
    assert_eq!(tree.check_mount_interaction_limits(mount_b, 0, 0), Ok(()));
    assert!(tree.opening_id(outer).is_some());
}

#[test]
fn installing_a_mount_that_closes_a_placement_cycle_is_atomic() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let persistent = child(&mut tree, root, [10.0, 10.0, 100.0, 80.0]);
    let mount = child(&mut tree, persistent, [10.0, 8.0, 60.0, 40.0]);
    let popup = child(&mut tree, mount, [0.0, 0.0, 20.0, 12.0]);
    let bridge = child(&mut tree, root, [0.0, 0.0, 12.0, 8.0]);
    for (node, kind, spec) in [
        (
            popup,
            LayerKind::Popover,
            FloatingSpec::new(PlacementTarget::ViewportCenter, AnchorPlacement::Bottom),
        ),
        (bridge, LayerKind::Persistent, floating(popup)),
        (persistent, LayerKind::Persistent, floating(bridge)),
    ] {
        tree.open_presentation(floating_layer(root, Layer::new(node, kind), spec))
            .unwrap();
    }
    tree.layout(pass(root));
    assert!(
        [popup, bridge, persistent]
            .into_iter()
            .all(|node| tree.layer_placement(node).is_some())
    );
    let before = snapshot(&tree);
    let lifetime = Arc::new(());
    assert_eq!(
        tree.set_mount_interaction_limits(mount, Arc::downgrade(&lifetime), 2, 0),
        Err(TreeError::InvalidLayer)
    );
    assert_eq!(tree.scope_tree().scope_for(mount, ScopeKind::Mount), None);
    assert!(tree.reserve_mount_timer(mount).unwrap().is_none());
    assert_eq!(snapshot(&tree), before);
}

#[test]
fn portal_panel_uses_explicit_geometry_with_a_live_domain_invocation() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let panel = child(&mut tree, root, [40.0, 30.0, 140.0, 120.0]);
    let canvas = child(&mut tree, panel, [0.0, 0.0, 130.0, 110.0]);
    let rejected = child(&mut tree, panel, [0.0, 0.0, 18.0, 10.0]);
    tree.layout(pass(root));
    let host = host(&tree, root, panel);
    let registration = tree
        .register_domain_hit(
            host,
            canvas,
            42_i64.into(),
            1,
            Rect::new(12.0, 14.0, 8.0, 6.0),
        )
        .unwrap();
    let hit = registration.hit();
    let seat = tree.capture_presentation_seat(SeatId::PRIMARY);
    let request = |popup, target| {
        let mut request = OpenPresentation::portal_panel(
            host,
            positioned_layer(popup, LayerKind::Persistent, target),
            seat,
        );
        request.source = PresentationSource::DomainHit(&hit);
        request
    };
    for (target, bounds) in [
        (
            PlacementTarget::Point([58.0, 35.0]),
            Rect::new(58.0, 35.0, 18.0, 10.0),
        ),
        (
            PlacementTarget::Rect(Rect::new(72.0, 42.0, 9.0, 6.0)),
            Rect::new(72.0, 48.0, 18.0, 10.0),
        ),
    ] {
        let popup = child(&mut tree, panel, [0.0, 0.0, 18.0, 10.0]);
        tree.open_presentation(request(popup, target)).unwrap();
        tree.layout(pass(root));
        let placed = tree.layer_placement(popup).unwrap();
        assert_eq!(placed.target, target);
        assert_eq!(placed.bounds, bounds);
        assert_eq!(
            tree.visual_bounds(popup),
            Some(bounds.translated([40.0, 30.0]))
        );
        assert_eq!(tree.layer_logical_opener(popup), tree.occupant_id(canvas));
    }

    drop(registration);
    assert_eq!(
        tree.open_presentation(request(rejected, PlacementTarget::Point([30.0, 30.0]))),
        Err(TreeError::InvalidLayer)
    );
    assert!(tree.opening_id(rejected).is_none());
}

#[test]
fn legacy_portal_reference_update_supersedes_the_opener_or_domain_hit() {
    for domain in [false, true] {
        let mut tree = UiTree::new();
        let root = surface(&mut tree);
        let panel = child(&mut tree, root, [50.0, 35.0, 140.0, 120.0]);
        let invoker = child(&mut tree, panel, [12.0, 14.0, 50.0, 24.0]);
        let popup = child(&mut tree, panel, [0.0, 0.0, 20.0, 10.0]);
        tree.layout(pass(root));
        let host = host(&tree, root, panel);
        let registration = tree
            .register_domain_hit(
                host,
                invoker,
                42_i64.into(),
                1,
                Rect::new(36.0, 20.0, 20.0, 12.0),
            )
            .unwrap();
        let hit = registration.hit();
        tree.open_portal(
            host,
            Layer::new(popup, LayerKind::Persistent),
            (!domain).then_some(invoker),
            domain.then_some(&hit),
            SeatId::PRIMARY,
        )
        .unwrap();
        tree.layout(pass(root));
        let before = if domain {
            Rect::new(36.0, 32.0, 20.0, 10.0)
        } else {
            Rect::new(12.0, 38.0, 20.0, 10.0)
        };
        assert_eq!(tree.layer_placement(popup).unwrap().bounds, before);
        let opening = tree.opening_id(popup).unwrap();
        let target = PlacementTarget::Rect(Rect::new(72.0, 42.0, 9.0, 6.0));
        tree.update_presentation(
            opening,
            PresentationUpdate {
                placement_target: Some(Some(target)),
                ..Default::default()
            },
        )
        .unwrap();
        tree.layout(pass(root));
        let placed = tree.layer_placement(popup).unwrap();
        assert_eq!(placed.target, target);
        assert_eq!(placed.bounds, Rect::new(72.0, 48.0, 20.0, 10.0));
        assert_eq!(
            tree.visual_bounds(popup),
            Some(Rect::new(122.0, 83.0, 20.0, 10.0))
        );
        assert_eq!(tree.opening_id(popup), Some(opening));
        assert_eq!(tree.layer_logical_opener(popup), tree.occupant_id(invoker));

        let origin = PlacementTarget::Point([0.0, 0.0]);
        for (target, expected) in [
            (Some(origin), Rect::new(0.0, 0.0, 20.0, 10.0)),
            (None, before),
        ] {
            tree.update_presentation(
                opening,
                PresentationUpdate {
                    placement_target: Some(target),
                    ..Default::default()
                },
            )
            .unwrap();
            tree.layout(pass(root));
            let placed = tree.layer_placement(popup).unwrap();
            assert_eq!(placed.bounds, expected);
            if let Some(target) = target {
                assert_eq!(placed.target, target);
            }
        }
    }
}

#[test]
fn placement_cycles_isolate_their_dependents_without_blocking_another_surface() {
    let mut tree = UiTree::new();
    let first = surface(&mut tree);
    let second = surface(&mut tree);
    let anchor = child(&mut tree, first, [10.0, 10.0, 20.0, 10.0]);
    let left = child(&mut tree, first, [0.0, 0.0, 40.0, 30.0]);
    let left_child = child(&mut tree, left, [4.0, 5.0, 12.0, 8.0]);
    let right = child(&mut tree, first, [0.0, 0.0, 40.0, 30.0]);
    let dependent = child(&mut tree, first, [0.0, 0.0, 12.0, 8.0]);
    let independent = child(&mut tree, second, [0.0, 0.0, 20.0, 10.0]);
    for (popup, reference) in [(left, anchor), (right, left_child)] {
        tree.open_presentation(floating_layer(
            first,
            Layer::new(popup, LayerKind::Persistent),
            floating(reference),
        ))
        .unwrap();
    }
    tree.layout(full_pass());
    for popup in [left, right] {
        assert!(tree.layer_placement(popup).is_some());
    }
    tree.append_child(right, anchor).unwrap();
    tree.layout(full_pass());
    for popup in [left, right] {
        assert_eq!(
            tree.placement_status(popup),
            Some(PlacementStatus::Unprojectable)
        );
    }

    tree.open_layer(
        second,
        positioned_layer(
            independent,
            LayerKind::Persistent,
            PlacementTarget::ViewportCenter,
        ),
    )
    .unwrap();
    tree.layout(full_pass());
    assert_eq!(
        tree.visual_bounds(independent),
        Some(Rect::new(110.0, 85.0, 20.0, 10.0))
    );
    for popup in [left, right] {
        assert_eq!(
            tree.placement_status(popup),
            Some(PlacementStatus::Unprojectable)
        );
    }
    assert_eq!(
        tree.open_presentation(floating_layer(
            first,
            Layer::new(dependent, LayerKind::Persistent),
            floating(left_child),
        )),
        Err(TreeError::InvalidLayer)
    );
    assert!(tree.opening_id(dependent).is_none());
}

#[test]
fn a_retained_popup_keeps_its_projection_when_detached_and_remeasures_when_reattached() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let anchor = child(&mut tree, root, [20.0, 20.0, 30.0, 10.0]);
    let popup = child(&mut tree, root, [0.0, 0.0, 17.0, 12.0]);
    tree.open_layer(
        root,
        Layer::new(popup, LayerKind::Persistent).with(|layer| {
            layer.anchor = Some(anchor);
            layer.placement = Some(Placement::default());
        }),
    )
    .unwrap();
    tree.layout(full_pass());
    let before = tree.layer_placement(popup).unwrap();
    assert_eq!(before.bounds, Rect::new(20.0, 30.0, 17.0, 12.0));
    let opening = tree.opening_id(popup).unwrap();

    tree.detach_subtree(anchor).unwrap();
    tree.node_mut(popup)
        .unwrap()
        .edit_style(|style| style.w = Some(AxisSizing::Fixed(Length::Px(54.0))))
        .unwrap();
    tree.layout(full_pass());
    assert_eq!(tree.layer_placement(popup), Some(before));
    assert_eq!(tree.opening_id(popup), Some(opening));

    tree.append_child(root, anchor).unwrap();
    tree.layout(full_pass());
    assert_eq!(tree.local_bounds(popup).unwrap().width, 54.0);
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(20.0, 30.0, 54.0, 12.0))
    );
    assert_eq!(tree.opening_id(popup), Some(opening));
}

#[test]
fn legacy_pending_updates_publish_only_final_placement_metrics() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let popup = child(&mut tree, root, [0.0, 0.0, 17.0, 12.0]);
    let layer = |x, y| {
        positioned_layer(
            popup,
            LayerKind::Persistent,
            PlacementTarget::Rect(Rect::new(x, y, 30.0, 10.0)),
        )
    };
    tree.open_layer(root, layer(20.0, 20.0)).unwrap();
    tree.layout(full_pass());
    let before = tree.layer_placement(popup).unwrap();
    let revision = tree.placement_metrics_revision();

    assert!(tree.update_open_layer(root, layer(45.0, 20.0)).unwrap());
    assert_eq!(tree.placement_status(popup), Some(PlacementStatus::Pending));
    assert_eq!(tree.placement_metrics_revision(), revision);
    tree.layout(full_pass());
    let translated = tree.layer_placement(popup).unwrap();
    assert_eq!(translated.bounds, Rect::new(45.0, 30.0, 17.0, 12.0));
    assert_eq!(translated.available_size, before.available_size);
    assert_eq!(tree.placement_metrics_revision(), revision);

    assert!(tree.update_open_layer(root, layer(45.0, 40.0)).unwrap());
    assert_eq!(tree.placement_status(popup), Some(PlacementStatus::Pending));
    tree.layout(full_pass());
    let translated = tree.layer_placement(popup).unwrap();
    assert_eq!(translated.bounds, Rect::new(45.0, 50.0, 17.0, 12.0));
    assert_ne!(translated.available_size, before.available_size);
    assert_eq!(tree.placement_metrics_revision(), revision + 1);
}

#[test]
fn retiring_two_overlays_at_one_detached_anchor_publishes_metrics_once() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let anchor = child(&mut tree, root, [20.0, 20.0, 30.0, 10.0]);
    let popups = std::array::from_fn::<_, 2, _>(|_| {
        let popup = child(&mut tree, root, [0.0, 0.0, 17.0, 12.0]);
        let layer = positioned_layer(
            popup,
            LayerKind::Persistent,
            PlacementTarget::Anchor(anchor),
        )
        .with(|layer| layer.hide_when_detached = true);
        tree.open_layer(root, layer).unwrap();
        popup
    });
    tree.layout(full_pass());
    for popup in popups {
        assert!(tree.layer_placement(popup).is_some());
    }
    let revision = tree.placement_metrics_revision();

    move_node(&mut tree, anchor, [VIEW[0], 0.0]);
    tree.layout(full_pass());
    for popup in popups {
        assert!(tree.opening_id(popup).is_none());
    }
    assert_eq!(tree.placement_metrics_revision(), revision + 1);
}

#[test]
fn an_initially_offscreen_anchor_retires_its_popup_on_the_first_layout() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let anchor = child(&mut tree, root, [260.0, 20.0, 30.0, 10.0]);
    let popup = child(&mut tree, root, [0.0, 0.0, 17.0, 12.0]);
    let opening = tree
        .open_presentation(floating_layer(
            root,
            Layer::new(popup, LayerKind::Persistent).with(|layer| layer.hide_when_detached = true),
            floating(anchor),
        ))
        .unwrap();
    assert_eq!(tree.opening_id(popup), Some(opening));
    assert_eq!(tree.placement_status(popup), Some(PlacementStatus::Pending));

    tree.layout(full_pass());
    assert!(tree.opening_id(popup).is_none());
    assert!(tree.layer_placement(popup).is_none());
}

#[test]
fn detachment_checks_see_the_upstream_projection_from_the_same_pass() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let trigger = child(&mut tree, root, [20.0, 20.0, 30.0, 10.0]);
    let upstream = child(&mut tree, root, [0.0, 0.0, 35.0, 25.0]);
    let anchor = child(&mut tree, upstream, [2.0, 2.0, 8.0, 10.0]);
    let downstream = child(&mut tree, root, [0.0, 0.0, 17.0, 12.0]);
    let parent = tree
        .open_presentation(floating_layer(
            root,
            Layer::new(upstream, LayerKind::Persistent),
            floating(trigger),
        ))
        .unwrap();
    let opening = tree
        .open_presentation(floating_layer(
            root,
            Layer::new(downstream, LayerKind::Popover)
                .with(|layer| layer.hide_when_detached = true),
            floating(anchor),
        ))
        .unwrap();
    tree.layout(full_pass());
    assert_eq!(tree.opening_id(downstream), Some(opening));
    assert_eq!(tree.visual_bounds(anchor).unwrap().x, 22.0);
    assert_eq!(
        tree.layers()
            .paint_order()
            .map(|layer| layer.root)
            .collect::<Vec<_>>(),
        [downstream, upstream]
    );

    move_node(&mut tree, trigger, [250.0, 0.0]);
    tree.layout(full_pass());
    assert_eq!(tree.visual_bounds(anchor).unwrap().x, 272.0);
    assert_eq!(tree.opening_id(upstream), Some(parent));
    assert!(tree.opening_id(downstream).is_none());
}

#[test]
fn a_flow_layers_detach_check_can_read_its_positioned_dependent() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let flow = child(&mut tree, root, [10.0, 10.0, 35.0, 25.0]);
    let flow_anchor = child(&mut tree, flow, [2.0, 2.0, 8.0, 10.0]);
    let positioned = child(&mut tree, root, [0.0, 0.0, 35.0, 25.0]);
    let positioned_anchor = child(&mut tree, positioned, [2.0, 2.0, 8.0, 10.0]);
    let flow_opening = tree
        .open_presentation(OpenPresentation::surface(
            root,
            Layer::new(flow, LayerKind::Persistent)
                .with(|layer| layer.anchor = Some(positioned_anchor)),
        ))
        .unwrap();
    let positioned_opening = tree
        .open_presentation(floating_layer(
            root,
            Layer::new(positioned, LayerKind::Persistent),
            floating(flow_anchor),
        ))
        .unwrap();
    tree.layout(full_pass());
    let initial = tree.placement_status(positioned).unwrap();
    assert!(matches!(initial, PlacementStatus::Placed(_)));
    assert!(
        tree.overlay_anchor_bounds(root, positioned_anchor)
            .is_some()
    );

    tree.update_presentation(
        flow_opening,
        PresentationUpdate {
            hide_when_detached: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    tree.layout(full_pass());
    assert_eq!(tree.opening_id(positioned), Some(positioned_opening));
    assert_eq!(tree.placement_status(positioned), Some(initial));
    assert_eq!(tree.opening_id(flow), Some(flow_opening));
    assert!(matches!(
        tree.placement_status(flow),
        Some(PlacementStatus::Placed(_))
    ));
}

#[test]
fn a_virtual_popup_checks_detachment_after_its_positioned_anchor_settles() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let trigger = child(&mut tree, root, [260.0, 20.0, 30.0, 10.0]);
    let upstream = child(&mut tree, root, [0.0, 0.0, 35.0, 25.0]);
    let anchor = child(&mut tree, upstream, [2.0, 2.0, 8.0, 10.0]);
    let popup = child(&mut tree, root, [0.0, 0.0, 17.0, 12.0]);
    let upstream_opening = tree
        .open_presentation(floating_layer(
            root,
            Layer::new(upstream, LayerKind::Persistent),
            floating(trigger),
        ))
        .unwrap();
    let opening = tree
        .open_presentation(floating_layer(
            root,
            Layer::new(popup, LayerKind::Popover).with(|layer| layer.anchor = Some(anchor)),
            FloatingSpec::new(PlacementTarget::ViewportCenter, AnchorPlacement::Bottom),
        ))
        .unwrap();
    tree.layout(full_pass());
    assert_eq!(tree.visual_bounds(anchor).unwrap().x, 262.0);
    assert!(tree.overlay_anchor_bounds(root, anchor).is_none());
    assert!(tree.layer_placement(popup).is_some());
    assert_eq!(
        tree.layers()
            .paint_order()
            .map(|layer| layer.root)
            .collect::<Vec<_>>(),
        [popup, upstream]
    );

    tree.update_presentation(
        opening,
        PresentationUpdate {
            hide_when_detached: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    move_node(&mut tree, trigger, [-240.0, 0.0]);
    tree.layout(full_pass());
    assert_eq!(tree.visual_bounds(anchor).unwrap().x, 22.0);
    assert_eq!(tree.opening_id(popup), Some(opening));
    assert_eq!(
        tree.layer_placement(popup).unwrap().target,
        PlacementTarget::ViewportCenter
    );

    assert_eq!(
        tree.update_presentation(
            upstream_opening,
            PresentationUpdate {
                floating: Some(Some(floating(popup))),
                ..Default::default()
            },
        ),
        Err(TreeError::InvalidLayer)
    );
    assert_eq!(tree.opening_id(upstream), Some(upstream_opening));
}

#[test]
fn enabling_hide_when_detached_schedules_a_visibility_check() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let anchor = child(&mut tree, root, [260.0, 20.0, 30.0, 10.0]);
    let popup = child(&mut tree, root, [0.0, 0.0, 17.0, 12.0]);
    let opening = tree
        .open_presentation(floating_layer(
            root,
            Layer::new(popup, LayerKind::Persistent),
            floating(anchor),
        ))
        .unwrap();
    tree.layout(full_pass());
    assert!(tree.layer_placement(popup).is_some());
    assert!(!tree.needs_layout(&full_pass()));

    tree.update_presentation(
        opening,
        PresentationUpdate {
            hide_when_detached: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(tree.needs_layout(&full_pass()));
    tree.layout(full_pass());
    assert!(tree.opening_id(popup).is_none());
    assert!(!tree.needs_layout(&full_pass()));
}

#[test]
fn scoped_layout_leaves_other_surfaces_placement_pending_during_hover_refresh() {
    let mut tree = UiTree::new();
    let first = surface(&mut tree);
    let second = surface(&mut tree);
    let (anchor_a, popup_a) = anchored_popup(&mut tree, first);
    let (anchor_b, popup_b) = anchored_popup(&mut tree, second);
    tree.layout(pass(first));
    tree.layout(pass(second));
    let before_b = tree.layer_placement(popup_b).unwrap();
    let revision = tree.placement_metrics_revision();

    move_node(&mut tree, anchor_a, [0.0, 12.0]);
    move_node(&mut tree, anchor_b, [0.0, 20.0]);
    assert!(tree.has_pending_pointer_hover());
    tree.layout(pass(first));
    assert_eq!(
        tree.visual_bounds(popup_a),
        Some(Rect::new(20.0, 42.0, 16.0, 12.0))
    );
    assert_eq!(tree.layer_placement(popup_b), Some(before_b));
    assert_eq!(tree.placement_metrics_revision(), revision + 1);
    assert!(tree.needs_layout(&pass(second)));

    tree.layout(pass(second));
    assert_eq!(
        tree.visual_bounds(popup_b),
        Some(Rect::new(20.0, 50.0, 16.0, 12.0))
    );
    assert_eq!(tree.placement_metrics_revision(), revision + 2);
}

#[test]
fn clean_pass_with_a_hundred_positioned_surface_layers_allocates_and_solves_nothing() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let popups = std::array::from_fn::<_, 100, _>(|index| {
        let popup = child(&mut tree, root, [0.0, 0.0, 10.0, 6.0]);
        let point = [
            10.0 + (index % 10) as f32 * 16.0,
            10.0 + (index / 10) as f32 * 14.0,
        ];
        tree.open_layer(
            root,
            positioned_layer(popup, LayerKind::Persistent, PlacementTarget::Point(point)),
        )
        .unwrap();
        (popup, Rect::new(point[0], point[1], 10.0, 6.0))
    });
    tree.layout(full_pass());
    tree.layout(full_pass());
    for (popup, expected) in popups {
        assert_eq!(tree.visual_bounds(popup), Some(expected));
    }
    tree.track_layout_solves(true);
    let revisions = (
        tree.settled_layout_revision(),
        tree.placement_metrics_revision(),
    );
    let allocations = measure(|| {
        for _ in 0..16 {
            assert!(!tree.needs_layout(&full_pass()));
            tree.layout(full_pass());
        }
    });
    assert_eq!(tree.layout_solve_count(), 0);
    assert_eq!(tree.settled_layout_revision(), revisions.0);
    assert_eq!(tree.placement_metrics_revision(), revisions.1);
    assert_eq!(allocations.count_total, 0, "{allocations:?}");
    assert_eq!(allocations.bytes_total, 0, "{allocations:?}");
}

#[test]
fn warmed_overlay_remeasurement_with_ten_active_sticky_nodes_is_allocation_free() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let scroller = tree
        .spawn_child(
            root,
            NodeKind::Box,
            fixed([0.0, 0.0, 100.0, 60.0]).with(|style| style.overflow_y = Overflow::Scroll),
        )
        .unwrap();
    let section = child(&mut tree, scroller, [0.0, 0.0, 90.0, 140.0]);
    let sticky = std::array::from_fn::<_, 10, _>(|index| {
        tree.spawn_child(
            section,
            NodeKind::Box,
            fixed([index as f32 * 8.0, 20.0, 8.0, 10.0]).with(|style| {
                style.position = Position::Sticky;
                style.inset.top = Length::Px(3.0);
            }),
        )
        .unwrap()
    });
    let (popup, opening) = matched_popup(&mut tree, root);
    tree.layout(full_pass());
    assert!(tree.set_scroll_offset(scroller, [0.0, 40.0]));
    for node in sticky {
        assert_eq!(tree.local_bounds(node).unwrap().y, 20.0);
        assert_eq!(tree.visual_bounds(node).unwrap().y, 3.0);
    }
    tree.track_layout_solves(true);
    let remeasure = |tree: &mut UiTree, width| {
        set_matched_reference(tree, opening, Rect::new(20.0, 20.0, width, 10.0));
        tree.layout(full_pass());
        assert_eq!(tree.local_bounds(popup).unwrap().width, width);
        tree.clear_dirty();
    };
    for width in [60.0, 30.0, 60.0, 30.0] {
        remeasure(&mut tree, width);
    }
    tree.track_layout_solves(true);
    let allocations = measure(|| {
        for _ in 0..8 {
            remeasure(&mut tree, 60.0);
            remeasure(&mut tree, 30.0);
        }
    });
    assert!(tree.layout_root_solve_count(popup) > 0);
    assert_eq!(allocations.count_total, 0, "{allocations:?}");
    assert_eq!(allocations.bytes_total, 0, "{allocations:?}");
}

#[test]
fn declarative_portal_solves_once_and_transform_frames_publish_metrics_once() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let panel = child(&mut tree, root, [20.0, 10.0, 160.0, 145.0]);
    let anchor = child(&mut tree, panel, [20.0, 50.0, 30.0, 20.0]);
    let tall = child(&mut tree, panel, [0.0, 0.0, 45.0, 130.0]);
    let short = child(&mut tree, panel, [0.0, 0.0, 20.0, 12.0]);
    let unrelated = surface(&mut tree);
    tree.layout(pass(unrelated));
    tree.layout(pass(root));
    assert!(!tree.needs_layout(&pass(unrelated)));
    tree.track_layout_solves(true);
    let host = host(&tree, root, panel);
    let mut request = overlay(&tree, host, Layer::new(tall, LayerKind::Persistent));
    let mut spec = floating(anchor);
    spec.pipeline = PlacementPipeline::try_from_steps(&[PlacementStep::Size(
        PlacementSize::MATCH_ANCHOR_WIDTH | PlacementSize::FIT_AVAILABLE_MAIN,
    )])
    .unwrap();
    request.floating = Some(spec);
    tree.open_presentation(request).unwrap();
    tree.open_portal_overlay(
        host,
        Layer::new(short, LayerKind::Persistent),
        Some(anchor_spec(anchor, AnchorPlacement::BottomStart)),
    )
    .unwrap();
    assert_eq!(tree.placement_status(tall), Some(PlacementStatus::Pending));
    assert!(tree.needs_layout(&pass(root)));
    tree.layout(pass(root));
    assert_eq!(tree.layout_root_solve_count(tall), 1);
    assert_eq!(tree.layout_root_solve_count(short), 1);
    assert_eq!(tree.layout_root_solve_count(unrelated), 0);
    let placed = tree.layer_placement(tall).unwrap();
    assert_eq!(placed.bounds, Rect::new(40.0, 80.0, 30.0, 130.0));
    assert_eq!(placed.available_size[1], 100.0);
    assert!(placed.overflowed_viewport());
    assert_eq!(
        tree.visual_bounds(short),
        Some(Rect::new(40.0, 80.0, 20.0, 12.0))
    );

    for (node, move_by, expected) in [
        (anchor, [5.0, 7.0], [45.0, 87.0]),
        (panel, [2.0, 6.0], [47.0, 93.0]),
    ] {
        let revision = tree.placement_metrics_revision();
        let available = tree.layer_placement(tall).unwrap().available_size;
        tree.track_layout_solves(true);
        move_node(&mut tree, node, move_by);
        assert!(tree.needs_layout(&pass(root)));
        assert!(!tree.needs_layout(&pass(unrelated)));
        tree.layout(pass(root));
        assert_eq!(tree.layout_solve_count(), 0);
        assert_eq!(
            tree.visual_bounds(tall),
            Some(Rect::new(expected[0], expected[1], 30.0, 130.0))
        );
        assert_eq!(
            tree.visual_bounds(short),
            Some(Rect::new(expected[0], expected[1], 20.0, 12.0))
        );
        assert_ne!(
            tree.layer_placement(tall).unwrap().available_size,
            available
        );
        assert_eq!(tree.placement_metrics_revision(), revision + 1);
        assert!(!tree.needs_layout(&pass(root)));
    }
}

#[test]
fn explicitly_fitted_text_wraps_and_reflows_only_its_root() {
    for portal_plane in [false, true] {
        let mut tree = UiTree::new();
        let root = surface(&mut tree);
        let other = surface(&mut tree);
        let anchor = child(&mut tree, root, [20.0, 20.0, 60.0, 20.0]);
        let popup = tree
            .spawn_child(
                root,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.topology = Some(ContainerTopology::Col);
                    style.w = Some(AxisSizing::Fit);
                    style.h = Some(AxisSizing::Fit);
                }),
            )
            .unwrap();
        let label = tree
            .spawn_child(
                popup,
                NodeKind::Text("one two three four five six".into()),
                NodeStyle::default(),
            )
            .unwrap();
        let mut text = TextLayoutCache::new();
        assert_eq!(text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
        let host = host(&tree, root, root);
        let make_request = |tree: &UiTree| {
            let layer = Layer::new(popup, LayerKind::Popover);
            if portal_plane {
                overlay(tree, host, layer)
            } else {
                OpenPresentation::surface(root, layer)
            }
        };
        let mut request = make_request(&tree);
        request.floating = Some(floating(anchor));
        tree.park_layer(popup).unwrap();
        tree.layout(pass(other).with_text(&mut text, 1.0));
        tree.layout(pass(root).with_text(&mut text, 1.0));
        let opening = tree.open_presentation(request).unwrap();
        tree.layout(pass(root).with_text(&mut text, 1.0));
        let natural = tree.layer_placement(popup).unwrap().bounds;
        let line_height = tree.local_bounds(label).unwrap().height;
        assert!(natural.width > 60.0 && line_height > 0.0);
        assert!(tree.close_layer(popup));
        tree.layout(pass(root).with_text(&mut text, 1.0));
        tree.track_layout_solves(true);
        let mut spec = floating(anchor);
        spec.allow_fit_remeasure = true;
        spec.pipeline = PlacementPipeline::try_from_steps(&[PlacementStep::Size(
            PlacementSize::MATCH_ANCHOR_WIDTH | PlacementSize::FIT_AVAILABLE_MAIN,
        )])
        .unwrap();
        let mut request = make_request(&tree);
        request.floating = Some(spec);
        let fitted = tree.open_presentation(request).unwrap();
        assert_ne!(fitted, opening);
        tree.layout(pass(root).with_text(&mut text, 1.0));
        assert_eq!(tree.layout_root_solve_count(popup), 2);
        assert_eq!(tree.layout_root_solve_count(other), 0);
        let placed = tree.layer_placement(popup).unwrap();
        assert_eq!(placed.bounds.width, 60.0);
        assert!(tree.local_bounds(label).unwrap().height > line_height);
        assert!(
            placed.bounds.height > natural.height
                && placed.bounds.height <= placed.available_size[1]
        );
    }
}

#[test]
fn portal_host_and_anchor_edges_settle_in_one_frame_across_paint_ranks() {
    for nested_host in [false, true] {
        let mut tree = UiTree::new();
        let surface = surface(&mut tree);
        let trigger = child(&mut tree, surface, [25.0, 30.0, 20.0, 10.0]);
        let upstream = child(&mut tree, surface, [0.0, 0.0, 70.0, 60.0]);
        let reference = child(&mut tree, upstream, [5.0, 3.0, 15.0, 8.0]);
        let downstream = child(&mut tree, surface, [0.0, 0.0, 25.0, 10.0]);
        let native = child(&mut tree, surface, [0.0, 0.0, 12.0, 6.0]);
        let plane = host(&tree, surface, surface);
        let mut opener = overlay(&tree, plane, Layer::new(upstream, LayerKind::Persistent));
        opener.floating = Some(floating(trigger));
        let upstream_id = tree.open_presentation(opener).unwrap();
        let host = if nested_host {
            host(&tree, surface, reference)
        } else {
            plane
        };
        let mut request = overlay(&tree, host, Layer::new(downstream, LayerKind::Popover));
        request.floating = (!nested_host).then_some(floating(reference));
        tree.open_presentation(request).unwrap();
        tree.open_layer(
            surface,
            Layer::new(native, LayerKind::Popover).with(|layer| {
                layer.placement_target = Some(PlacementTarget::Anchor(downstream));
                layer.placement = Some(Placement::default());
            }),
        )
        .unwrap();
        let paint: Vec<_> = tree
            .layers()
            .paint_order()
            .map(|layer| layer.root)
            .collect();
        assert_eq!(paint, [downstream, native, upstream]);

        tree.track_layout_solves(true);
        tree.layout(pass(surface));
        let y = if nested_host { 43.0 } else { 51.0 };
        assert_eq!(
            tree.visual_bounds(upstream),
            Some(Rect::new(25.0, 40.0, 70.0, 60.0))
        );
        assert_eq!(
            tree.visual_bounds(downstream),
            Some(Rect::new(30.0, y, 25.0, 10.0))
        );
        assert_eq!(
            tree.visual_bounds(native),
            Some(Rect::new(30.0, y + 10.0, 12.0, 6.0))
        );
        for root in [upstream, downstream, native] {
            assert_eq!(tree.layout_root_solve_count(root), 1);
        }
        let before = snapshot(&tree);
        assert_eq!(
            tree.update_presentation(
                upstream_id,
                PresentationUpdate {
                    floating: Some(Some(floating(native))),
                    ..Default::default()
                }
            ),
            Err(TreeError::InvalidLayer)
        );
        assert_eq!(snapshot(&tree), before);
    }
}

#[test]
fn warmed_scoped_placement_is_allocation_free_with_many_roots_and_deep_transforms() {
    let mut tree = UiTree::new();
    let surface = surface(&mut tree);
    let mut branch = surface;
    for _ in 0..20 {
        branch = child(&mut tree, branch, [0.0, 0.0, 210.0, 170.0]);
        move_node(&mut tree, branch, [1.0, 1.0]);
    }
    let anchor = child(&mut tree, branch, [10.0, 20.0, 24.0, 10.0]);
    let portal = child(&mut tree, surface, [0.0, 0.0, 10.0, 6.0]);
    let host = host(&tree, surface, surface);
    tree.open_portal_overlay(
        host,
        Layer::new(portal, LayerKind::Persistent),
        Some(anchor_spec(anchor, AnchorPlacement::BottomStart)),
    )
    .unwrap();
    let virtual_root = child(&mut tree, surface, [0.0, 0.0, 9.0, 5.0]);
    let virtual_spec = |x| {
        FloatingSpec::new(
            PlacementTarget::Rect(Rect::new(x, 82.0, 0.0, 0.0)),
            AnchorPlacement::BottomStart,
        )
    };
    let mut request = overlay(&tree, host, Layer::new(virtual_root, LayerKind::Persistent));
    request.floating = Some(virtual_spec(30.0));
    let opening = tree.open_presentation(request).unwrap();
    let extra = std::array::from_fn::<_, 5, _>(|_| {
        let root = child(&mut tree, surface, [0.0, 0.0, 4.0, 3.0]);
        let mut request = overlay(&tree, host, Layer::new(root, LayerKind::Persistent));
        request.floating = Some(floating(portal));
        tree.open_presentation(request).unwrap();
        root
    });
    tree.layout(pass(surface));
    tree.track_layout_solves(true);
    let mut changed = |index| {
        let delta = if index % 2 == 0 { 3.0 } else { 6.0 };
        let old = tree.visual_bounds(portal);
        move_node(&mut tree, anchor, [delta, delta]);
        assert!(tree.needs_layout(&pass(surface)));
        tree.layout(pass(surface));
        assert_ne!(tree.visual_bounds(portal), old);
        assert_eq!(
            tree.world_homography(anchor).unwrap().point([0.0; 2]),
            Some([30.0 + delta, 40.0 + delta])
        );
        let portal_bounds = tree.visual_bounds(portal).unwrap();
        for root in extra {
            assert_eq!(
                tree.visual_bounds(root).unwrap().y,
                portal_bounds.y + portal_bounds.height
            );
        }

        let old = tree.visual_bounds(portal);
        let side = if index % 2 == 0 {
            AnchorPlacement::TopStart
        } else {
            AnchorPlacement::BottomStart
        };
        let spec = anchor_spec(anchor, side);
        tree.set_anchor_placement(portal, Some(spec)).unwrap();
        tree.layout(pass(surface));
        let bounds = tree.visual_bounds(portal);
        assert_ne!(bounds, old);

        let old = tree.visual_bounds(virtual_root);
        let x = 30.0 + delta;
        let update = PresentationUpdate {
            floating: Some(Some(virtual_spec(x))),
            ..Default::default()
        };
        tree.update_presentation(opening, update).unwrap();
        tree.layout(pass(surface));
        assert_ne!(tree.visual_bounds(virtual_root), old);
        assert_eq!(
            tree.visual_bounds(virtual_root),
            Some(Rect::new(x, 82.0, 9.0, 5.0))
        );

        let metrics = tree.placement_metrics_revision();
        tree.set_anchor_placement(portal, Some(spec)).unwrap();
        tree.update_presentation(opening, update).unwrap();
        assert!(!tree.needs_layout(&pass(surface)));
        assert_eq!(tree.visual_bounds(portal), bounds);
        assert_eq!(tree.placement_metrics_revision(), metrics);
        tree.clear_dirty();
    };
    for i in 0..4 {
        changed(i);
    }
    let allocations = measure(|| {
        for i in 0..16 {
            changed(i);
        }
    });
    assert_eq!(tree.layout_solve_count(), 0);
    assert_eq!(allocations.count_total, 0, "{allocations:?}");
    assert_eq!(allocations.bytes_total, 0, "{allocations:?}");
}

#[derive(Debug, PartialEq)]
struct Snapshot {
    paint: Vec<Layer>,
    scopes: Vec<ScopeRecord>,
    scope_count: usize,
    openings: Vec<(
        Option<OpeningId>,
        Option<PlacementStatus>,
        Option<PresentationDestination>,
    )>,
    child_counts: Vec<usize>,
    focus: Vec<(SeatId, NodeId, u64)>,
    dirty: Vec<(NodeId, DirtyFlags)>,
    actions: Vec<UiAction>,
    dismissal: Vec<(Option<u64>, bool)>,
    placement_revision: u64,
    layout_revision: u64,
}

fn snapshot(tree: &UiTree) -> Snapshot {
    Snapshot {
        paint: tree.layers().paint_order().collect(),
        scopes: tree
            .node_ids()
            .filter_map(|node| tree.scope_tree().presentation_scope(node))
            .collect(),
        scope_count: tree.scope_tree().len(),
        openings: tree
            .node_ids()
            .map(|root| {
                (
                    tree.opening_id(root),
                    tree.placement_status(root),
                    tree.presentation_destination(root),
                )
            })
            .collect(),
        child_counts: tree
            .node_ids()
            .map(|node| tree.layers().open_child_layers(node))
            .collect(),
        focus: tree
            .focused_seats()
            .map(|(seat, node)| (seat, node, tree.focus_revision_for_seat(seat)))
            .collect(),
        dirty: tree
            .dirty_nodes()
            .iter()
            .map(|&node| (node, tree.dirty_flags(node)))
            .collect(),
        actions: tree.pending_actions().to_vec(),
        dismissal: tree
            .node_ids()
            .map(|node| {
                (
                    tree.layer_dismissal_revision(node),
                    tree.has_pending_dismiss_attempt(node),
                )
            })
            .collect(),
        placement_revision: tree.placement_metrics_revision(),
        layout_revision: tree.settled_layout_revision(),
    }
}

#[test]
fn sibling_eviction_and_revoked_domain_hits_fail_before_mutation() {
    let mut tree = UiTree::new();
    let surface = surface(&mut tree);
    let mount = child(&mut tree, surface, [0.0, 0.0, 200.0, 150.0]);
    let parent = child(&mut tree, mount, [0.0, 0.0, 60.0, 40.0]);
    let old = child(&mut tree, mount, [65.0, 0.0, 60.0, 40.0]);
    let old_anchor = child(&mut tree, old, [0.0, 0.0, 20.0, 15.0]);
    let next = child(&mut tree, mount, [0.0, 0.0, 40.0, 30.0]);
    let managed_root = child(&mut tree, mount, [120.0, 0.0, 40.0, 30.0]);
    let canvas = child(&mut tree, mount, [0.0, 80.0, 50.0, 30.0]);
    let lifetime = Arc::new(());
    tree.set_mount_interaction_limits(mount, Arc::downgrade(&lifetime), 3, 2)
        .unwrap();
    tree.open_layer(surface, Layer::new(parent, LayerKind::Menu))
        .unwrap();
    tree.open_layer(
        surface,
        Layer::new(old, LayerKind::Menu).with(|layer| layer.parent_layer = Some(parent)),
    )
    .unwrap();
    tree.open_layer(surface, managed(managed_root, LayerKind::Popover))
        .unwrap();
    tree.layout(pass(surface));
    let attempt = receipt(&mut tree, surface, SeatId::PRIMARY);
    assert_eq!(attempt.root, managed_root);
    assert!(tree.has_pending_dismiss_attempt(managed_root));
    let host = host(&tree, surface, mount);
    let registration = tree
        .register_domain_hit(
            host,
            canvas,
            42_i64.into(),
            1,
            Rect::new(5.0, 90.0, 8.0, 9.0),
        )
        .unwrap();
    let hit = registration.hit();
    drop(registration);
    let before = snapshot(&tree);
    let menu = Layer::new(next, LayerKind::Menu).with(|layer| layer.parent_layer = Some(parent));
    assert_eq!(
        tree.open_portal_overlay(
            host,
            menu,
            Some(anchor_spec(old_anchor, AnchorPlacement::BottomStart))
        ),
        Err(TreeError::InvalidLayer)
    );
    assert_eq!(snapshot(&tree), before);
    assert_eq!(
        tree.check_mount_interaction_limits(mount, 2, 2),
        Err(TreeError::MountOverlayLimit(2))
    );
    let mut request = overlay(&tree, host, Layer::new(next, LayerKind::Popover));
    request.source = PresentationSource::DomainHit(&hit);
    assert_eq!(
        tree.open_presentation(request),
        Err(TreeError::InvalidLayer)
    );
    assert_eq!(snapshot(&tree), before);
    assert!(tree.is_current_dismiss_attempt(attempt));
    assert!(tree.resolve_dismiss_attempt(attempt, false));

    // A valid sibling can claim the reservation vacated by its predecessor.
    tree.open_portal_overlay(
        host,
        menu,
        Some(anchor_spec(canvas, AnchorPlacement::BottomStart)),
    )
    .unwrap();
    assert!(tree.opening_id(old).is_none());
    assert!(tree.opening_id(next).is_some());
    assert_eq!(tree.layers().open_child_layers(parent), 1);
    assert_eq!(tree.check_mount_interaction_limits(mount, 3, 2), Ok(()));
}

#[test]
fn portal_updates_preserve_credentials_and_replace_validates_the_new_opening_atomically() {
    let mut tree = UiTree::new();
    let surface = surface(&mut tree);
    let parent_a = child(&mut tree, surface, [0.0, 0.0, 90.0, 100.0]);
    let parent_b = child(&mut tree, surface, [100.0, 0.0, 90.0, 100.0]);
    let panel_a = child(&mut tree, parent_a, [0.0, 0.0, 80.0, 90.0]);
    let panel_b = child(&mut tree, parent_b, [0.0, 0.0, 80.0, 90.0]);
    let root = child(&mut tree, surface, [0.0, 0.0, 24.0, 18.0]);
    let a = tree
        .open_presentation(OpenPresentation::surface(
            surface,
            Layer::new(parent_a, LayerKind::Persistent),
        ))
        .unwrap();
    let b = tree
        .open_presentation(OpenPresentation::surface(
            surface,
            Layer::new(parent_b, LayerKind::Persistent),
        ))
        .unwrap();
    tree.layout(pass(surface));
    let host_a = host(&tree, surface, panel_a);
    let host_b = host(&tree, surface, panel_b);
    let seat = SeatId(7);
    let first_seat = tree.capture_presentation_seat(seat);
    let mut layer = managed(root, LayerKind::Popover);
    let mut request = OpenPresentation::portal_overlay(host_a, layer, first_seat);
    request.parent_opening = Some(a);
    let opening = tree.open_presentation(request).unwrap();
    assert_eq!(opening.root(), tree.occupant_id(root).unwrap());
    tree.layout(pass(surface));
    assert_eq!(
        tree.scope_tree()
            .presentation_scope(root)
            .unwrap()
            .opening_seat,
        Some(seat)
    );
    assert_eq!(tree.focused_for_seat(seat), None);
    assert!(tree.set_focus_for_seat(surface, seat, root));
    let attempt = receipt(&mut tree, surface, seat);
    assert_eq!(attempt.root, root);
    tree.update_presentation(
        opening,
        PresentationUpdate {
            placement_target: Some(Some(PlacementTarget::Rect(Rect::new(12.0, 20.0, 4.0, 2.0)))),
            scrim_opacity: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    layer.safe_corridor = true;
    assert!(tree.update_open_layer(surface, layer).unwrap());
    assert_eq!(tree.opening_id(root), Some(opening));
    assert_eq!(tree.portal_host(root), Some(host_a));
    assert_eq!(tree.presentation_seat(root), Some(first_seat.stamp()));
    assert_eq!(tree.layers().open_child_layers(parent_a), 1);
    assert!(tree.has_pending_dismiss_attempt(root));
    assert!(tree.is_current_dismiss_attempt(attempt));

    let second_seat = SeatId(8);
    let stale = tree.capture_presentation_seat(second_seat);
    tree.retire_input_seat(second_seat);
    assert!(tree.set_seat_default_scope(second_seat, Some(panel_b)));
    let before = snapshot(&tree);
    let mut request = OpenPresentation::portal_panel(host_b, layer, stale);
    request.parent_opening = Some(b);
    assert_eq!(
        tree.replace_presentation(opening, request.clone()),
        Err(TreeError::InvalidLayer)
    );
    assert_eq!(snapshot(&tree), before);
    request.destination = PresentationDestination::PortalPanel {
        host: host_b,
        seat: tree.capture_presentation_seat(second_seat),
    };
    let replacement = tree.replace_presentation(opening, request).unwrap();
    assert_eq!(replacement.root(), opening.root());
    assert_ne!(replacement.generation(), opening.generation());
    assert_eq!(tree.portal_host(root), Some(host_b));
    assert_eq!(
        tree.presentation_seat(root),
        Some(tree.seat_stamp(second_seat))
    );
    assert_eq!(tree.layers().open_child_layers(parent_a), 0);
    assert_eq!(tree.layers().open_child_layers(parent_b), 1);
    assert!(!tree.has_pending_dismiss_attempt(root));
    assert!(!tree.resolve_dismiss_attempt(attempt, true));
    assert_eq!(
        tree.update_presentation(opening, PresentationUpdate::default()),
        Err(TreeError::InvalidLayer)
    );
    assert_eq!(
        tree.update_presentation(
            replacement,
            PresentationUpdate {
                layer: Some(Layer::new(root, LayerKind::Menu)),
                ..Default::default()
            }
        ),
        Err(TreeError::InvalidLayer)
    );
}

#[test]
fn modal_flag_survives_a_popover_in_its_active_boundary() {
    let mut tree = UiTree::new();
    let surface = surface(&mut tree);
    let modal = child(&mut tree, surface, [0.0, 0.0, 100.0, 100.0]);
    let popup = child(&mut tree, modal, [10.0, 10.0, 30.0, 20.0]);
    tree.open_layer(surface, Layer::new(modal, LayerKind::Modal))
        .unwrap();
    assert!(tree.semantic_flags(modal).contains(SemanticsFlags::MODAL));
    tree.open_layer(
        surface,
        Layer::new(popup, LayerKind::Popover).with(|layer| layer.parent_layer = Some(modal)),
    )
    .unwrap();
    assert_eq!(tree.active_modal_for(surface, popup).unwrap().root, modal);
    assert!(tree.semantic_flags(modal).contains(SemanticsFlags::MODAL));
    assert!(!tree.semantic_flags(popup).contains(SemanticsFlags::MODAL));
}

#[test]
fn named_exit_tracks_finish_together_at_the_last_timeline() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let popup = child(&mut tree, root, [10.0, 10.0, 40.0, 30.0]);
    let animation = |property, end, duration| {
        Arc::new(Animation {
            duration,
            tracks: vec![
                KeyframeTrack::new(
                    property,
                    vec![(0.0, UiValue::F64(1.0)), (1.0, UiValue::F64(end))],
                )
                .unwrap(),
            ],
            ..Animation::default()
        })
    };
    tree.set_exit_animation(popup, Some(animation(MotionProperty::Opacity, 0.8, 0.50)));
    tree.set_named_exit_animation(
        popup,
        "fade",
        Some(animation(MotionProperty::Opacity, 0.0, 0.10)),
    );
    tree.set_named_exit_animation(
        popup,
        "slide",
        Some(animation(MotionProperty::TranslateX, 18.0, 0.18)),
    );
    tree.set_exit_animation(popup, None);
    assert!(tree.can_retain_exit(popup));
    tree.set_event_actions(
        popup,
        &[(fret_core::EventKind::AnimationEnd, ActionId(123))],
    );
    tree.open_layer(root, Layer::new(popup, LayerKind::Popover))
        .unwrap();
    tree.layout(pass(root));
    assert!(tree.retire_layer(popup));
    let _ = tree.tick_animations(0.05);
    let opacity = tree.motion_sample(popup, MotionProperty::Opacity).unwrap()[0];
    let translate = tree
        .motion_sample(popup, MotionProperty::TranslateX)
        .unwrap()[0];
    assert!((opacity - 0.5).abs() < 0.001);
    assert!((translate - 5.0).abs() < 0.001);
    let _ = tree.tick_animations(0.06);
    assert!(tree.animation_running(popup));
    assert!(tree.layers().contains(popup));
    assert_eq!(
        tree.motion_sample(popup, MotionProperty::Opacity).unwrap()[0],
        0.0
    );
    assert!(!tree.drain_actions().any(|action| matches!(
        action,
        UiAction::Trigger {
            action: ActionId(123),
            ..
        }
    )));
    let _ = tree.tick_animations(0.08);
    assert!(!tree.layers().contains(popup));
    assert!(!tree.animation_running(popup));
    assert_eq!(
        tree.drain_actions()
            .filter(|action| matches!(
                action,
                UiAction::Trigger {
                    action: ActionId(123),
                    ..
                }
            ))
            .count(),
        1
    );
    tree.clear_exit_animations(popup);
    assert!(!tree.can_retain_exit(popup));
}

#[test]
fn parent_exit_retires_a_mixed_layer_chain_and_keeps_its_exit_paint() {
    for tooltip_already_exiting in [false, true] {
        for reopen in [false, true] {
            let mut tree = UiTree::new();
            let surface = surface(&mut tree);
            let outside = child(&mut tree, surface, [180.0, 120.0, 30.0, 30.0]);
            let modal = child(&mut tree, surface, [10.0, 10.0, 100.0, 95.0]);
            let select = child(&mut tree, modal, [0.0, 0.0, 40.0, 30.0]);
            let option = child(&mut tree, select, [5.0, 5.0, 15.0, 15.0]);
            let tooltip = child(&mut tree, surface, [0.0, 0.0, 24.0, 20.0]);
            tree.node_mut(tooltip)
                .unwrap()
                .edit_style(|style| style.background = Color::WHITE)
                .unwrap();
            assert!(tree.set_focus_in(surface, outside));
            let modal_layer = managed(modal, LayerKind::Modal);
            let select_layer = managed(select, LayerKind::Popover).with(|layer| {
                layer.parent_layer = Some(modal);
                layer.anchor = Some(modal);
            });
            let tip_layer = Layer::new(tooltip, LayerKind::Tooltip).with(|layer| {
                layer.parent_layer = Some(select);
                layer.anchor = Some(option);
            });
            tree.open_layer(surface, modal_layer).unwrap();
            tree.open_layer(surface, select_layer).unwrap();
            tree.layout(pass(surface));
            let host = host(&tree, surface, surface);
            let open_tip = |tree: &mut UiTree| {
                let mut request = overlay(tree, host, tip_layer);
                request.floating = Some(floating(option));
                tree.open_presentation(request).unwrap()
            };
            let tip_opening = open_tip(&mut tree);
            tree.layout(pass(surface));
            for (id, duration) in [(modal, 0.10), (select, 0.18), (tooltip, 0.30)] {
                tree.set_exit_animation(
                    id,
                    Some(Arc::new(Animation {
                        duration,
                        ..Animation::default()
                    })),
                );
            }
            assert!(tree.set_focus_in(surface, option));
            let context = tree
                .capture_command_context(surface, SeatId::PRIMARY, Some(option))
                .unwrap();
            let attempt = receipt(&mut tree, surface, SeatId::PRIMARY);
            assert_eq!(attempt.root, select);
            if tooltip_already_exiting {
                assert!(tree.retire_presentation(tip_opening));
                let _ = tree.tick_animations(0.04);
            }
            let tooltip_epoch = tree.transition_epoch(tooltip);
            let bounds = tree.bounds(tooltip).unwrap();
            assert!(tree.retire_layer(modal));
            for id in [modal, select, tooltip] {
                assert!(tree.layers().contains(id));
                assert!(tree.pseudo_state(id).contains(PseudoState::EXITING));
                assert!(tree.opening_id(id).is_none());
                assert!(tree.semantic_flags(id).contains(SemanticsFlags::HIDDEN));
            }
            if tooltip_already_exiting {
                assert_eq!(tree.transition_epoch(tooltip), tooltip_epoch);
            }
            assert!(!context.is_valid_in(&tree));
            assert!(!tree.resolve_dismiss_attempt(attempt, true));
            assert_eq!(tree.focused(), Some(outside));
            tree.layout(pass(surface));
            assert_eq!(tree.exit_snapshot_bounds(tooltip), Some(bounds));
            assert_eq!(paint_fills(&tree, surface, Color::WHITE), 1);
            if reopen {
                tree.cancel_exit(modal);
                for id in [select, tooltip] {
                    assert!(!tree.layers().contains(id));
                    assert!(!tree.animation_running(id));
                    assert!(tree.exit_snapshot_bounds(id).is_none());
                }
                tree.open_layer(surface, select_layer).unwrap();
                let reopened_tip = open_tip(&mut tree);
                assert_ne!(reopened_tip, tip_opening);
                let _ = tree.tick_animations(0.40);
                assert_eq!(tree.opening_id(tooltip), Some(reopened_tip));
                assert!(tree.exit_snapshot_bounds(tooltip).is_none());
            } else {
                let _ = tree.tick_animations(0.11);
                assert!(!tree.layers().contains(modal));
                assert!(tree.layers().contains(select));
                assert!(tree.layers().contains(tooltip));
                let _ = tree.tick_animations(0.08);
                assert!(!tree.layers().contains(select));
                assert!(tree.layers().contains(tooltip));
                assert_eq!(paint_fills(&tree, surface, Color::WHITE), 1);
                let _ = tree.tick_animations(0.12);
                assert!(!tree.layers().contains(tooltip));
                assert!(tree.exit_snapshot_bounds(tooltip).is_none());
            }
        }
    }
}

#[test]
fn cancel_exit_restores_declarative_anchor_and_revokes_old_receipts() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let panel = child(&mut tree, root, [0.0, 0.0, 140.0, 90.0]);
    let opener = child(&mut tree, panel, [30.0, 15.0, 16.0, 20.0]);
    let popup = child(&mut tree, panel, [0.0, 0.0, 25.0, 10.0]);
    let host = host(&tree, root, panel);
    let seat = SeatId(3);
    assert!(tree.set_focus_for_seat(root, seat, opener));
    let stamp = tree.capture_presentation_seat(seat);
    let mut request =
        OpenPresentation::portal_overlay(host, managed(popup, LayerKind::Popover), stamp);
    request.floating = Some(floating(opener));
    request.source = PresentationSource::Anchor(opener);
    let first = tree.open_presentation(request).unwrap();
    tree.layout(pass(root));
    let initial = tree.layer_placement(popup).unwrap();
    assert_eq!(tree.focused_for_seat(seat), Some(opener));
    assert!(tree.set_focus_for_seat(root, seat, popup));
    let attempt = receipt(&mut tree, root, seat);
    assert_eq!(attempt.root, popup);
    tree.set_exit_animation(popup, Some(Arc::new(Animation::default())));
    assert!(tree.retire_layer(popup));
    assert!(tree.pseudo_state(popup).contains(PseudoState::EXITING));
    assert!(tree.opening_id(popup).is_none());
    assert_eq!(
        tree.update_presentation(first, PresentationUpdate::default()),
        Err(TreeError::InvalidLayer)
    );
    tree.cancel_exit(popup);
    let reopened = tree.opening_id(popup).unwrap();
    assert_ne!(reopened.generation(), first.generation());
    assert_eq!(
        tree.presentation_destination(popup),
        Some(PresentationDestination::PortalOverlayPlane { host, seat: stamp })
    );
    assert_eq!(tree.layer_logical_opener(popup), tree.occupant_id(opener));
    assert!(!tree.has_pending_dismiss_attempt(popup));
    assert!(!tree.resolve_dismiss_attempt(attempt, true));
    tree.layout(pass(root));
    assert_eq!(tree.layer_placement(popup), Some(initial));
    move_node(&mut tree, opener, [5.0, 10.0]);
    tree.layout(pass(root));
    assert_eq!(
        tree.visual_bounds(popup),
        Some(initial.bounds.translated([5.0, 10.0]))
    );
}

#[test]
fn held_outside_press_cannot_cross_dismissal_policy_revisions() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let popup = child(&mut tree, root, [25.0, 25.0, 30.0, 30.0]);
    let opening = tree
        .open_presentation(OpenPresentation::surface(
            root,
            managed(popup, LayerKind::Popover),
        ))
        .unwrap();
    tree.layout(pass(root));
    let point = [150.0, 130.0];
    let down = PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point);
    let up = PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point);
    let _ = tree.dispatch_surface_pointer(root, down.clone(), Default::default());
    assert!(tree.has_pending_outside_press(popup));
    let revision = tree.layer_dismissal_revision(popup).unwrap();
    for allowed in [false, true] {
        tree.update_presentation(
            opening,
            PresentationUpdate {
                dismiss_on_backdrop: Some(allowed),
                ..Default::default()
            },
        )
        .unwrap();
    }
    assert_ne!(tree.layer_dismissal_revision(popup), Some(revision));
    assert!(!tree.has_pending_outside_press(popup));
    let _ = tree.dispatch_surface_pointer(root, up.clone(), Default::default());
    assert!(!tree.has_pending_dismiss_attempt(popup));
    assert!(tree.drain_dismiss_attempts().next().is_none());
    for event in [down, up] {
        let _ = tree.dispatch_surface_pointer(root, event, Default::default());
    }
    assert!(tree.has_pending_dismiss_attempt(popup));
    assert_eq!(tree.drain_dismiss_attempts().next().unwrap().root, popup);
}

#[test]
fn a_live_panel_contains_an_unprojectable_modal_and_an_exiting_parent_rejects_new_children() {
    let mut tree = UiTree::new();
    let surface = surface(&mut tree);
    let outside = child(&mut tree, surface, [160.0, 0.0, 65.0, 60.0]);
    let panel = child(&mut tree, surface, [10.0, 10.0, 120.0, 100.0]);
    let anchor = child(&mut tree, panel, [20.0, 20.0, 25.0, 20.0]);
    let parent = child(&mut tree, surface, [0.0, 115.0, 80.0, 40.0]);
    let candidate = child(&mut tree, surface, [0.0, 0.0, 25.0, 20.0]);
    let modal = child(&mut tree, surface, [0.0, 0.0, 40.0, 20.0]);
    tree.node_mut(modal)
        .unwrap()
        .edit_style(|style| style.background = Color::WHITE)
        .unwrap();
    let parent_opening = tree
        .open_presentation(OpenPresentation::surface(
            surface,
            Layer::new(parent, LayerKind::Persistent),
        ))
        .unwrap();
    tree.layout(pass(surface));
    assert!(tree.reserve_exit_snapshots(1));
    let snapshot_id = tree.begin_exit_snapshot(parent, 1).unwrap();
    let mut child_request =
        OpenPresentation::surface(surface, Layer::new(candidate, LayerKind::Popover));
    child_request.parent_opening = Some(parent_opening);
    let before = snapshot(&tree);
    assert_eq!(
        tree.open_presentation(child_request),
        Err(TreeError::InvalidLayer)
    );
    assert_eq!(snapshot(&tree), before);
    assert!(tree.is_exiting_snapshot(parent));

    let host = host(&tree, surface, panel);
    assert!(tree.set_focus_in(surface, anchor));
    let scrim = Color::from_linear(0.0, 0.0, 0.0, 0.3);
    let mut request = overlay(
        &tree,
        host,
        Layer::new(modal, LayerKind::Modal).with(|layer| {
            layer.scrim_color = scrim;
            layer.initial_focus_or_root = true;
            layer.initial_focus = Some(modal);
            layer.hide_when_detached = true;
        }),
    );
    request.floating = Some(floating(anchor));
    let opening = tree.open_presentation(request).unwrap();
    tree.layout(pass(surface));
    assert!(tree.layer_placement(modal).is_some());
    tree.node_mut(anchor)
        .unwrap()
        .set_transform(Transform2d {
            translate_z: 120.0,
            perspective: 100.0,
            ..Default::default()
        })
        .unwrap();
    tree.layout(pass(surface));
    assert_eq!(
        tree.placement_status(modal),
        Some(PlacementStatus::Unprojectable)
    );
    assert_eq!(tree.opening_id(modal), Some(opening));
    assert_eq!(tree.focused(), Some(modal));
    assert_eq!(
        tree.visual_bounds(modal),
        Some(Rect::new(50.0, 50.0, 40.0, 20.0))
    );
    assert_eq!(paint_fills(&tree, surface, Color::WHITE), 1);
    assert_eq!(tree.hit_test(surface, [60.0, 60.0]), Some(modal));
    assert_eq!(
        tree.pointer_modal_shield_at(surface, [20.0, 20.0])
            .unwrap()
            .root,
        modal
    );
    assert!(
        tree.pointer_modal_shield_at(surface, [170.0, 20.0])
            .is_none()
    );
    assert!(!tree.semantic_flags(modal).contains(SemanticsFlags::HIDDEN));
    assert!(
        !tree
            .semantic_flags(outside)
            .contains(SemanticsFlags::HIDDEN)
    );
    let mut draw = DrawList::new();
    extract_draw_list(
        &tree,
        surface,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert!(draw.commands().iter().any(
        |command| matches!(command, DrawCmd::SdfQuad { bounds, fill, .. }
        if *fill == scrim && *bounds == Rect::new(10.0, 10.0, 120.0, 100.0))
    ));
    assert!(tree.cancel_exit_snapshot(snapshot_id));
    assert_ne!(tree.opening_id(parent), Some(parent_opening));
    assert!(tree.remove_subtree(panel));
    assert!(tree.opening_id(modal).is_none());
    assert_eq!(tree.placement_status(modal), None);
    assert!(
        tree.pointer_modal_shield_at(surface, [20.0, 20.0])
            .is_none()
    );
    assert_ne!(tree.focused(), Some(modal));
}

#[test]
fn same_root_replacement_keeps_modal_visible_and_old_credentials_inert() {
    for retire in [false, true] {
        let mut tree = UiTree::new();
        let root = surface(&mut tree);
        let mount = child(&mut tree, root, [0.0, 0.0, 160.0, 140.0]);
        let modal = child(&mut tree, mount, [30.0, 30.0, 80.0, 80.0]);
        let first = child(&mut tree, modal, [5.0, 5.0, 20.0, 20.0]);
        let next = child(&mut tree, modal, [40.0, 40.0, 20.0, 20.0]);
        tree.node_mut(modal)
            .unwrap()
            .edit_style(|style| style.background = Color::WHITE)
            .unwrap();
        let lifetime = Arc::new(());
        tree.set_mount_interaction_limits(mount, Arc::downgrade(&lifetime), 1, 0)
            .unwrap();
        let layer = managed(modal, LayerKind::Modal).with(|layer| {
            layer.hide_on_close = true;
            layer.initial_focus = Some(first);
        });
        let opening = tree
            .open_presentation(OpenPresentation::surface(root, layer))
            .unwrap();
        tree.layout(pass(root));
        assert_eq!(tree.focused(), Some(first));
        let old_receipt = receipt(&mut tree, root, SeatId::PRIMARY);
        let replacement = tree
            .replace_presentation(
                opening,
                OpenPresentation::surface(
                    root,
                    layer.with(|layer| layer.initial_focus = Some(next)),
                ),
            )
            .unwrap();
        assert_ne!(opening, replacement);
        assert!(tree.is_available(modal));
        assert_eq!(tree.focused(), Some(next));
        assert!(!tree.close_presentation(opening));
        assert!(!tree.retire_presentation(opening));
        assert!(!tree.resolve_dismiss_attempt(old_receipt, true));
        assert_eq!(tree.opening_id(modal), Some(replacement));
        tree.layout(pass(root));
        assert_eq!(paint_fills(&tree, root, Color::WHITE), 1);
        assert_eq!(tree.hit_test(root, [75.0, 75.0]), Some(next));
        if retire {
            tree.set_exit_transition(modal, true);
            assert!(tree.retire_presentation(replacement));
            assert!(tree.is_exiting_snapshot(modal));
        } else {
            assert!(tree.close_presentation(replacement));
            assert!(!tree.layers().contains(modal));
        }
        assert!(tree.opening_id(modal).is_none());
    }
}

#[test]
fn frozen_lexical_parent_rejects_new_openings_before_replacement_or_quota_changes() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let mount = child(&mut tree, root, [0.0, 0.0, 180.0, 160.0]);
    let frozen = child(&mut tree, mount, [0.0, 0.0, 60.0, 60.0]);
    let candidate = child(&mut tree, frozen, [0.0, 0.0, 30.0, 20.0]);
    let old = child(&mut tree, mount, [65.0, 0.0, 30.0, 20.0]);
    let lifetime = Arc::new(());
    tree.set_mount_interaction_limits(mount, Arc::downgrade(&lifetime), 2, 0)
        .unwrap();
    let opening = tree
        .open_presentation(OpenPresentation::surface(
            root,
            managed(old, LayerKind::Popover),
        ))
        .unwrap();
    tree.layout(pass(root));
    assert!(tree.reserve_exit_snapshots(1));
    let exit = tree.begin_exit_snapshot(frozen, 1).unwrap();
    let request = OpenPresentation::surface(root, Layer::new(candidate, LayerKind::Popover));
    let before = snapshot(&tree);
    assert_eq!(
        tree.open_presentation(request.clone()),
        Err(TreeError::InvalidLayer)
    );
    assert_eq!(
        tree.replace_presentation(opening, request),
        Err(TreeError::InvalidLayer)
    );
    assert_eq!(snapshot(&tree), before);
    assert_eq!(tree.opening_id(old), Some(opening));
    assert_eq!(tree.check_mount_interaction_limits(mount, 1, 0), Ok(()));
    assert!(tree.cancel_exit_snapshot(exit));
    assert_eq!(tree.opening_id(candidate), None);
    assert!(!tree.layers().is_layer_root(candidate));
    assert_eq!(tree.opening_id(old), Some(opening));
}

#[test]
fn cancelling_before_layout_revokes_exit_ticket_and_reuses_its_slot() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let branch = child(&mut tree, root, [20.0, 20.0, 40.0, 40.0]);
    assert!(tree.reserve_exit_snapshots(1));

    let first = tree.begin_exit_snapshot(branch, 1).unwrap();
    assert_eq!(tree.exit_snapshot_bounds(branch), None);
    assert!(tree.cancel_exit_snapshot(first));
    let second = tree.begin_exit_snapshot(branch, 2);
    let stale_accepted = tree.set_exit_snapshot_remaining_tracks(first, 0);
    tree.begin_frame();
    assert!(tree.kind(branch).is_some());
    assert!(!stale_accepted);

    let second = second.expect("cancellation frees the only slot before the next frame");
    assert_ne!(second, first);
    assert!(!tree.cancel_exit_snapshot(first));
    assert!(tree.set_exit_snapshot_remaining_tracks(second, 1));
    tree.begin_frame();
    assert!(tree.kind(branch).is_some());
    assert!(tree.set_exit_snapshot_remaining_tracks(second, 0));
    tree.begin_frame();
    assert!(tree.kind(branch).is_none());
}

#[test]
fn a_new_opening_can_revoke_its_own_exit_snapshot() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let popup = child(&mut tree, root, [20.0, 20.0, 40.0, 40.0]);
    tree.layout(pass(root));
    assert!(tree.reserve_exit_snapshots(1));
    let exit = tree.begin_exit_snapshot(popup, 1).unwrap();
    let opening = tree
        .open_presentation(OpenPresentation::surface(
            root,
            Layer::new(popup, LayerKind::Popover),
        ))
        .unwrap();
    assert_eq!(tree.opening_id(popup), Some(opening));
    assert!(!tree.is_exiting_snapshot(popup));
    assert!(!tree.cancel_exit_snapshot(exit));
}

#[test]
fn menu_blur_receipts_are_revoked_when_the_only_authorizing_submenu_changes() {
    #[derive(Clone, Copy, Debug)]
    enum Revoke {
        Disable,
        Close,
        Exit,
        FreezeAncestor,
        Replace,
    }

    for revoke in [
        Revoke::Disable,
        Revoke::Close,
        Revoke::Exit,
        Revoke::FreezeAncestor,
        Revoke::Replace,
    ] {
        for delivered in [false, true] {
            let mut tree = UiTree::new();
            let root = surface(&mut tree);
            let menu = child(&mut tree, root, [0.0, 0.0, 55.0, 90.0]);
            let branch = child(&mut tree, menu, [60.0, 0.0, 50.0, 60.0]);
            let submenu = child(&mut tree, branch, [0.0, 0.0, 50.0, 60.0]);
            let parent = tree
                .open_presentation(OpenPresentation::surface(
                    root,
                    managed(menu, LayerKind::Menu),
                ))
                .unwrap();
            let mut request = OpenPresentation::surface(
                root,
                Layer::new(submenu, LayerKind::Menu).with(|layer| layer.dismiss_on_blur = true),
            );
            request.parent_opening = Some(parent);
            let member = tree.open_presentation(request.clone()).unwrap();
            tree.layout(pass(root));
            assert!(
                tree.dispatch(root, InputEvent::WindowFocus(false), Default::default())
                    .consumed
            );
            assert!(tree.has_pending_dismiss_attempt(menu), "{revoke:?}");
            let attempt = delivered.then(|| {
                let attempt = tree.drain_dismiss_attempts().next().unwrap();
                assert_eq!((attempt.root, attempt.reason), (menu, DismissReason::Blur));
                attempt
            });
            let disable = PresentationUpdate {
                dismiss_on_blur: Some(false),
                ..Default::default()
            };
            let mut snapshot = None;
            let replacement = match revoke {
                Revoke::Disable => {
                    tree.update_presentation(member, disable).unwrap();
                    Some(member)
                }
                Revoke::Close => {
                    assert!(tree.close_presentation(member));
                    None
                }
                Revoke::Exit => {
                    tree.set_exit_transition(submenu, true);
                    assert!(tree.retire_presentation(member));
                    None
                }
                Revoke::FreezeAncestor => {
                    assert!(tree.reserve_exit_snapshots(1));
                    snapshot = Some(tree.begin_exit_snapshot(branch, 1).unwrap());
                    assert!(tree.layers().contains(submenu));
                    assert_eq!(tree.opening_id(submenu), None);
                    None
                }
                Revoke::Replace => {
                    let mut next = request.clone();
                    next.layer.dismiss_on_blur = false;
                    Some(tree.replace_presentation(member, next).unwrap())
                }
            };
            assert!(!tree.has_pending_dismiss_attempt(menu), "{revoke:?}");
            if let Some(replacement) = replacement {
                tree.update_presentation(
                    replacement,
                    PresentationUpdate {
                        dismiss_on_blur: Some(true),
                        ..Default::default()
                    },
                )
                .unwrap();
            } else if matches!(revoke, Revoke::Exit) {
                tree.cancel_exit(submenu);
                assert!(tree.opening_id(submenu).is_some());
            } else if let Some(snapshot) = snapshot {
                assert!(tree.cancel_exit_snapshot(snapshot));
                assert_eq!(tree.opening_id(submenu), Some(member));
            } else {
                tree.open_presentation(request).unwrap();
            }
            assert!(!tree.has_pending_dismiss_attempt(menu), "{revoke:?}");
            assert!(tree.drain_dismiss_attempts().next().is_none(), "{revoke:?}");
            if let Some(attempt) = attempt {
                assert!(!tree.is_current_dismiss_attempt(attempt));
                assert!(!tree.resolve_dismiss_attempt(attempt, true));
            }
            assert_eq!(tree.opening_id(menu), Some(parent));
            let _ = tree.dispatch(root, InputEvent::WindowFocus(true), Default::default());
            let _ = tree.dispatch(root, InputEvent::WindowFocus(false), Default::default());
            let fresh = tree.drain_dismiss_attempts().next().unwrap();
            assert_eq!((fresh.root, fresh.reason), (menu, DismissReason::Blur));
        }
    }
}

#[test]
fn dismissal_does_not_write_to_a_recycled_binding_owner() {
    for recycle in [false, true] {
        let mut tree = UiTree::new();
        let root = surface(&mut tree);
        let target = child(&mut tree, root, [0.0, 0.0, 20.0, 20.0]);
        let popup = child(&mut tree, root, [35.0, 35.0, 50.0, 50.0]);
        let bind = |tree: &mut UiTree, path| {
            tree.set_write_bindings(
                target,
                &[(
                    "open".into(),
                    WriteBinding {
                        path,
                        commit: CommitPolicy::Change,
                    },
                )],
            );
        };
        bind(&mut tree, PathId(7));
        let layer = managed(popup, LayerKind::Popover)
            .with(|layer| layer.dismiss_open_target = Some(target));
        tree.open_presentation(OpenPresentation::surface(root, layer))
            .unwrap();
        let attempt = receipt(&mut tree, root, SeatId::PRIMARY);
        if recycle {
            let owner = tree.occupant_id(target).unwrap();
            tree.retire_occupant(target).unwrap();
            assert!(!owner.is_live_in(&tree));
            bind(&mut tree, PathId(8));
        }
        assert!(tree.resolve_dismiss_attempt(attempt, true));
        let writes: Vec<_> = tree
            .drain_actions()
            .filter_map(|action| match action {
                UiAction::SetPath {
                    path,
                    mode: EditMode::Absolute(UiValue::Bool(false)),
                    ..
                } => Some(path),
                _ => None,
            })
            .collect();
        assert_eq!(
            writes.as_slice(),
            if recycle { &[][..] } else { &[PathId(7)] }
        );
    }
}

#[test]
fn dismissal_does_not_write_to_a_rebound_open_path_on_the_same_occupant() {
    for mode in ["rebind", "aba_rebind", "clear_and_rebind", "noop_same"] {
        let mut tree = UiTree::new();
        let root = surface(&mut tree);
        let target = child(&mut tree, root, [0.0, 0.0, 20.0, 20.0]);
        let popup = child(&mut tree, root, [35.0, 35.0, 50.0, 50.0]);
        let bind = |tree: &mut UiTree, path| {
            tree.set_write_bindings(
                target,
                &[(
                    "open".into(),
                    WriteBinding {
                        path,
                        commit: CommitPolicy::Change,
                    },
                )],
            );
        };
        bind(&mut tree, PathId(7));
        let owner = tree.occupant_id(target).unwrap();
        let layer = managed(popup, LayerKind::Popover)
            .with(|layer| layer.dismiss_open_target = Some(target));
        tree.open_layer(root, layer).unwrap();
        let attempt = receipt(&mut tree, root, SeatId::PRIMARY);
        match mode {
            "rebind" => bind(&mut tree, PathId(8)),
            "aba_rebind" => {
                bind(&mut tree, PathId(8));
                bind(&mut tree, PathId(7));
            }
            "clear_and_rebind" => {
                tree.set_write_bindings(target, &[]);
                bind(&mut tree, PathId(7));
            }
            "noop_same" => bind(&mut tree, PathId(7)),
            _ => unreachable!(),
        }
        assert_eq!(tree.occupant_id(target), Some(owner));
        assert!(tree.resolve_dismiss_attempt(attempt, true));
        let writes: Vec<_> = tree
            .drain_actions()
            .filter_map(|action| match action {
                UiAction::SetPath {
                    path,
                    mode: EditMode::Absolute(UiValue::Bool(false)),
                    ..
                } => Some(path),
                _ => None,
            })
            .collect();
        assert_eq!(
            writes,
            if mode == "noop_same" {
                &[PathId(7)][..]
            } else {
                &[][..]
            },
            "unexpected dismissal writes for mode={mode}"
        );
    }
}

#[test]
fn default_dismissal_writes_only_the_open_binding_captured_on_the_layer_root() {
    for (initial, replacements, expected) in [
        (Some(7), &[][..], &[PathId(7)][..]),
        (Some(7), &[Some(8)][..], &[][..]),
        (Some(7), &[Some(8), Some(7)][..], &[][..]),
        (Some(7), &[None, Some(7)][..], &[][..]),
        (None, &[Some(8)][..], &[][..]),
    ] {
        let mut tree = UiTree::new();
        let root = surface(&mut tree);
        let popup = child(&mut tree, root, [35.0, 35.0, 50.0, 50.0]);
        let bind = |tree: &mut UiTree, path: Option<u32>| {
            let binding = path.map(|path| ("open".into(), write_on_change(path)));
            tree.set_write_bindings(popup, binding.as_slice());
        };
        bind(&mut tree, initial);
        let layer = managed(popup, LayerKind::Popover);
        assert_eq!(layer.dismiss_open_target, None);
        tree.open_layer(root, layer).unwrap();
        let attempt = receipt(&mut tree, root, SeatId::PRIMARY);

        for &path in replacements {
            bind(&mut tree, path);
        }
        assert!(tree.resolve_dismiss_attempt(attempt, true));
        assert_eq!(tree.opening_id(popup), None);
        assert_eq!(
            dismissed_open_paths(&mut tree),
            expected,
            "initial={initial:?}, replacements={replacements:?}"
        );
    }
}

#[test]
fn a_fresh_receipt_can_write_to_an_open_binding_adopted_with_its_layer() {
    for (rebound, update, expected) in [
        (false, false, &[PathId(7)][..]),
        (true, false, &[][..]),
        (true, true, &[PathId(8)][..]),
    ] {
        let mut tree = UiTree::new();
        let root = surface(&mut tree);
        let mount = child(&mut tree, root, [0.0, 0.0, 150.0, 120.0]);
        let target = child(&mut tree, mount, [10.0, 10.0, 20.0, 20.0]);
        let popup = child(&mut tree, mount, [35.0, 35.0, 50.0, 50.0]);
        tree.set_write_bindings(target, &[("open".into(), write_on_change(7))]);
        let opening = tree
            .open_presentation(OpenPresentation::surface(
                root,
                managed(popup, LayerKind::Popover)
                    .with(|layer| layer.dismiss_open_target = Some(target)),
            ))
            .unwrap();
        let old = receipt(&mut tree, root, SeatId::PRIMARY);
        if rebound {
            tree.set_write_bindings(target, &[("open".into(), write_on_change(8))]);
        }

        let lifetime = Arc::new(());
        tree.set_mount_interaction_limits(mount, Arc::downgrade(&lifetime), 1, 0)
            .unwrap();
        assert_eq!(tree.opening_id(popup), Some(opening));
        assert!(!tree.is_current_dismiss_attempt(old));
        assert!(!tree.resolve_dismiss_attempt(old, true));
        if update {
            tree.update_presentation(
                opening,
                PresentationUpdate {
                    dismiss_open_target: Some(Some(target)),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        tree.layout(pass(root));
        assert!(tree.set_focus_in(root, popup));
        let fresh = receipt(&mut tree, root, SeatId::PRIMARY);
        assert!(tree.resolve_dismiss_attempt(fresh, true));
        assert_eq!(dismissed_open_paths(&mut tree), expected);
    }
}

#[test]
fn unrelated_binding_edits_and_reordering_preserve_dismissal_authority() {
    for (value_changed, reordered) in [(true, false), (false, true)] {
        let mut tree = UiTree::new();
        let root = surface(&mut tree);
        let target = child(&mut tree, root, [0.0, 0.0, 20.0, 20.0]);
        let popup = child(&mut tree, root, [35.0, 35.0, 50.0, 50.0]);
        let mut bindings = [
            ("open".into(), write_on_change(7)),
            ("value".into(), write_on_change(1)),
        ];
        tree.set_write_bindings(target, &bindings);
        tree.open_layer(
            root,
            managed(popup, LayerKind::Popover)
                .with(|layer| layer.dismiss_open_target = Some(target)),
        )
        .unwrap();
        let attempt = receipt(&mut tree, root, SeatId::PRIMARY);
        if value_changed {
            bindings[1].1 = write_on_change(2);
        }
        if reordered {
            bindings.swap(0, 1);
        }
        tree.set_write_bindings(target, &bindings);

        assert!(tree.resolve_dismiss_attempt(attempt, true));
        assert_eq!(
            dismissed_open_paths(&mut tree),
            [PathId(7)],
            "changed={value_changed}, reordered={reordered}"
        );
    }
}

#[test]
fn sibling_modal_takeover_revokes_controller_authority_without_a_receipt() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let lower = child(&mut tree, root, [20.0, 20.0, 50.0, 50.0]);
    let upper = child(&mut tree, root, [80.0, 60.0, 50.0, 50.0]);
    let opening = tree
        .open_presentation(OpenPresentation::surface(
            root,
            managed(lower, LayerKind::Popover),
        ))
        .unwrap();
    let revision = tree.layer_dismissal_revision(lower).unwrap();
    assert!(!tree.has_pending_dismiss_attempt(lower));

    tree.open_layer(root, managed(upper, LayerKind::Modal))
        .unwrap();
    assert!(tree.layer_dismissal_blocked(root, lower));
    assert!(tree.layer_dismissal_revision(lower).unwrap() > revision);
    assert!(tree.close_layer(upper));
    assert!(!tree.layer_dismissal_blocked(root, lower));
    assert_eq!(tree.opening_id(lower), Some(opening));
    assert!(tree.layer_dismissal_revision(lower).unwrap() > revision);
    assert!(tree.drain_dismiss_attempts().next().is_none());
}

#[test]
fn a_sibling_modal_permanently_revokes_delivered_and_queued_dismissal_receipts() {
    for (kind, delivered) in [
        (LayerKind::Modal, false),
        (LayerKind::Modal, true),
        (LayerKind::Popover, false),
        (LayerKind::Popover, true),
    ] {
        let mut tree = UiTree::new();
        let root = surface(&mut tree);
        let lower = child(&mut tree, root, [20.0, 20.0, 50.0, 50.0]);
        let upper = child(&mut tree, root, [60.0, 60.0, 50.0, 50.0]);
        tree.open_layer(root, managed(lower, kind)).unwrap();
        assert!(
            tree.dispatch(
                root,
                InputEvent::Cancel {
                    seat: SeatId::PRIMARY,
                    device: ActiveInputDevice::Gamepad
                },
                Default::default()
            )
            .consumed
        );
        let attempt = delivered.then(|| tree.drain_dismiss_attempts().next().unwrap());
        assert!(tree.has_pending_dismiss_attempt(lower));
        let revision = tree.layer_dismissal_revision(lower);
        tree.open_layer(root, managed(upper, LayerKind::Modal))
            .unwrap();
        assert!(!tree.has_pending_dismiss_attempt(lower));
        if let Some(attempt) = attempt {
            assert!(!tree.is_current_dismiss_attempt(attempt));
        }
        assert!(tree.close_layer(upper));
        assert_ne!(tree.layer_dismissal_revision(lower), revision);
        assert!(tree.drain_dismiss_attempts().next().is_none());
        if let Some(attempt) = attempt {
            assert!(!tree.is_current_dismiss_attempt(attempt));
            assert!(!tree.resolve_dismiss_attempt(attempt, true));
        }
        assert!(tree.opening_id(lower).is_some());
        let fresh = receipt(&mut tree, root, SeatId::PRIMARY);
        assert_eq!(fresh.root, lower);
        assert!(tree.resolve_dismiss_attempt(fresh, true));
    }
}

#[test]
fn closing_a_source_opening_revokes_commands_in_derived_openings() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let invoker = child(&mut tree, root, [0.0, 0.0, 30.0, 30.0]);
    let source = child(&mut tree, root, [35.0, 35.0, 40.0, 35.0]);
    let derived = child(&mut tree, root, [75.0, 35.0, 40.0, 35.0]);
    let leaf = child(&mut tree, root, [115.0, 35.0, 40.0, 35.0]);
    let candidate = child(&mut tree, root, [155.0, 35.0, 40.0, 35.0]);
    let action = ActionId(1);
    tree.commands_mut()
        .register(CommandDescriptor::new(action, "Select"));
    let original = Arc::new(
        tree.capture_command_context(root, SeatId::PRIMARY, Some(invoker))
            .unwrap(),
    );
    let open = |tree: &mut UiTree, node, context| {
        let mut request = OpenPresentation::surface(root, Layer::new(node, LayerKind::Popover));
        request.source = PresentationSource::CommandContext(context);
        tree.open_presentation(request)
    };
    let source_opening = open(&mut tree, source, Arc::clone(&original)).unwrap();
    let source_context = tree
        .layer_command_context(source, SeatId::PRIMARY)
        .unwrap()
        .clone();
    let derived_opening = open(&mut tree, derived, Arc::clone(&source_context)).unwrap();
    let derived_context = tree
        .layer_command_context(derived, SeatId::PRIMARY)
        .unwrap()
        .clone();
    let leaf_opening = open(&mut tree, leaf, Arc::clone(&derived_context)).unwrap();
    let leaf_context = tree
        .layer_command_context(leaf, SeatId::PRIMARY)
        .unwrap()
        .clone();
    assert!(tree.command_enabled(action, &leaf_context, None));

    assert!(tree.close_presentation(source_opening));
    assert_eq!(tree.opening_id(derived), Some(derived_opening));
    assert_eq!(tree.opening_id(leaf), Some(leaf_opening));
    assert!(original.is_valid_in(&tree));
    for stale in [source_context, derived_context, leaf_context] {
        assert!(!stale.is_valid_in(&tree));
        assert!(!tree.execute_command(action, &stale, None, ChangeSource::Programmatic));
        assert_eq!(
            open(&mut tree, candidate, stale),
            Err(TreeError::InvalidLayer)
        );
    }
    assert!(tree.pending_actions().is_empty());
    assert_eq!(tree.opening_id(candidate), None);
}

#[test]
fn a_recycled_layer_root_drops_its_queued_command_opener() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let invoker = child(&mut tree, root, [0.0, 0.0, 30.0, 30.0]);
    let parked = child(&mut tree, root, [35.0, 35.0, 40.0, 35.0]);
    tree.park_layer(parked).unwrap();
    let context = Arc::new(
        tree.capture_command_context(root, SeatId::PRIMARY, Some(invoker))
            .unwrap(),
    );
    assert!(tree.set_next_layer_command_context(parked, Arc::clone(&context)));
    let previous = tree.occupant_id(parked).unwrap();
    tree.retire_occupant(parked).unwrap();
    assert!(!previous.is_live_in(&tree));
    assert!(context.is_valid_in(&tree));
    assert!(!tree.clear_next_command_opener(parked));
    tree.open_layer(root, Layer::new(parked, LayerKind::Popover))
        .unwrap();
    assert_eq!(tree.layer_logical_opener(parked), None);
}

#[test]
fn queued_command_context_rechecks_the_fallback_revision() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let opener = child(&mut tree, root, [0.0, 0.0, 30.0, 30.0]);
    let popup = child(&mut tree, root, [40.0, 40.0, 30.0, 30.0]);
    let context = Arc::new(
        tree.capture_command_context(root, SeatId::PRIMARY, Some(opener))
            .unwrap(),
    );
    assert!(tree.set_next_layer_command_context(popup, Arc::clone(&context)));
    tree.push_context_fallback(ContextFallback::new([("document", 1_i64.into())]));
    assert!(!context.is_valid_in(&tree));
    let before = snapshot(&tree);
    let layer = Layer::new(popup, LayerKind::Popover);
    assert_eq!(tree.open_layer(root, layer), Err(TreeError::InvalidLayer));
    assert_eq!(snapshot(&tree), before);
    assert_eq!(tree.open_layer(root, layer), Err(TreeError::InvalidLayer));
    assert!(tree.clear_next_command_opener(popup));
    assert!(!tree.clear_next_command_opener(popup));
    tree.open_layer(root, layer).unwrap();
    assert_eq!(tree.layer_logical_opener(popup), None);
    assert!(tree.close_layer(popup));
    let context = Arc::new(
        tree.capture_command_context(root, SeatId::PRIMARY, Some(opener))
            .unwrap(),
    );
    assert!(tree.set_next_layer_command_context(popup, context));
    tree.open_layer(root, layer).unwrap();
    assert_eq!(tree.layer_logical_opener(popup), tree.occupant_id(opener));
}

#[test]
fn revoking_a_domain_hit_invalidates_queued_commands_and_pending_pointer_dismissals() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let panel = child(&mut tree, root, [0.0, 0.0, 125.0, 125.0]);
    let canvas = child(&mut tree, panel, [0.0, 0.0, 30.0, 30.0]);
    let popup = child(&mut tree, panel, [15.0, 15.0, 25.0, 20.0]);
    let deferred = child(&mut tree, root, [0.0, 0.0, 25.0, 20.0]);
    tree.layout(pass(root));
    let host = host(&tree, root, panel);
    let registration = tree
        .register_domain_hit(
            host,
            canvas,
            1_i64.into(),
            1,
            Rect::new(10.0, 10.0, 8.0, 9.0),
        )
        .unwrap();
    let hit = registration.hit();
    let layer = managed(popup, LayerKind::Popover)
        .with(|layer| layer.outside_press = OutsidePressPolicy::Sloppy);
    tree.open_portal(host, layer, None, Some(&hit), SeatId::PRIMARY)
        .unwrap();
    tree.layout(pass(root));
    let context = Arc::clone(tree.layer_command_context(popup, SeatId::PRIMARY).unwrap());
    assert_eq!(context.target(), canvas);
    assert!(tree.set_next_layer_command_context(deferred, Arc::clone(&context)));
    let point = [100.0, 100.0];
    let down = PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point);
    let _ = tree.dispatch_surface_pointer(root, down, Default::default());
    assert!(tree.has_pending_outside_press(popup));
    assert!(tree.has_pending_dismiss_attempt(popup));
    let occupant = tree.occupant_id(canvas).unwrap();
    drop(registration);
    assert!(occupant.is_live_in(&tree));
    assert!(!context.is_valid_in(&tree));
    assert_eq!(tree.opening_id(popup), None);
    assert!(!tree.has_pending_outside_press(popup));
    assert!(!tree.has_pending_dismiss_attempt(popup));
    assert_eq!(
        tree.open_layer(root, Layer::new(deferred, LayerKind::Popover)),
        Err(TreeError::InvalidLayer)
    );
    assert_eq!(tree.opening_id(deferred), None);
    assert!(tree.drain_dismiss_attempts().next().is_none());
    let up = PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point);
    let _ = tree.dispatch_surface_pointer(root, up, Default::default());
    assert!(!tree.layers().contains(popup));
}

#[test]
fn a_queued_command_cannot_open_a_portal_for_a_different_seat() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let panel = child(&mut tree, root, [0.0, 0.0, 150.0, 130.0]);
    let opener = child(&mut tree, panel, [0.0, 0.0, 30.0, 30.0]);
    let popup = child(&mut tree, panel, [50.0, 50.0, 25.0, 20.0]);
    let host = host(&tree, root, panel);
    let seat = SeatId(7);
    let context = Arc::new(
        tree.capture_command_context(root, seat, Some(opener))
            .unwrap(),
    );
    assert!(tree.set_next_layer_command_context(popup, context));
    let before = snapshot(&tree);
    let layer = Layer::new(popup, LayerKind::Popover);
    assert_eq!(
        tree.open_portal_overlay_for_seat(host, layer, None, SeatId(8)),
        Err(TreeError::InvalidLayer)
    );
    assert_eq!(snapshot(&tree), before);
    tree.open_portal_overlay_for_seat(host, layer, None, seat)
        .unwrap();
    assert_eq!(tree.presentation_seat(popup), Some(tree.seat_stamp(seat)));
    assert_eq!(
        tree.layer_command_context(popup, seat).unwrap().seat(),
        seat
    );
}

#[test]
fn a_parked_portal_cannot_hide_its_own_lexical_command_owner() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let panel = child(&mut tree, root, [0.0, 0.0, 150.0, 130.0]);
    let parent = child(&mut tree, root, [0.0, 0.0, 120.0, 120.0]);
    let popup = child(&mut tree, parent, [0.0, 0.0, 25.0, 20.0]);
    let shared = Arc::new(());
    let independent = Arc::new(());
    tree.set_command_scope_owner(root, Arc::downgrade(&shared));
    tree.set_command_scope_owner(popup, Arc::downgrade(&independent));
    tree.park_layer(popup).unwrap();
    let host = host(&tree, root, panel);
    let request = overlay(&tree, host, Layer::new(popup, LayerKind::Popover));
    let before = snapshot(&tree);
    assert_eq!(
        tree.open_presentation(request),
        Err(TreeError::InvalidLayer)
    );
    assert_eq!(snapshot(&tree), before);
    assert_eq!(tree.layer_surface(popup), None);
    assert_eq!(tree.portal_host(popup), None);
}

#[test]
fn retiring_the_owner_seat_leaves_a_surface_global_opening_reopenable() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let opener = child(&mut tree, root, [0.0, 0.0, 30.0, 30.0]);
    let popup = child(&mut tree, root, [40.0, 40.0, 60.0, 55.0]);
    let seat = SeatId(10);
    let stamp = tree.seat_stamp(seat);
    let context = tree
        .capture_command_context(root, seat, Some(opener))
        .unwrap();
    let mut request = OpenPresentation::surface(root, managed(popup, LayerKind::Popover));
    request.seat = Some(tree.capture_presentation_seat(seat));
    request.source = PresentationSource::CommandContext(Arc::new(context));
    let opening = tree.open_presentation(request).unwrap();
    tree.layout(pass(root));
    assert_eq!(tree.presentation_seat(popup), Some(stamp));
    assert!(tree.layer_command_context(popup, seat).is_some());
    tree.retire_input_seat(seat);
    assert!(!tree.is_seat_stamp_live(stamp));
    assert_eq!(tree.opening_id(popup), Some(opening));
    assert_eq!(tree.presentation_seat(popup), None);
    assert_eq!(
        tree.scope_tree()
            .presentation_scope(popup)
            .unwrap()
            .opening_seat,
        None
    );
    assert!(tree.layer_command_context(popup, seat).is_none());
    tree.update_presentation(opening, PresentationUpdate::default())
        .unwrap();
    tree.set_exit_transition(popup, true);
    assert!(tree.retire_presentation(opening));
    tree.cancel_exit(popup);
    let reopened = tree.opening_id(popup).unwrap();
    assert_ne!(reopened, opening);
    assert_eq!(tree.presentation_seat(popup), None);
    assert_eq!(tree.layer_logical_opener(popup), tree.occupant_id(opener));
}

#[test]
fn menu_close_checks_the_updated_invoker_focus_preference() {
    for prefer_invoker in [false, true] {
        let mut tree = UiTree::new();
        let root = surface(&mut tree);
        let previous = child(&mut tree, root, [0.0, 0.0, 15.0, 15.0]);
        let invoker = child(&mut tree, root, [20.0, 0.0, 15.0, 15.0]);
        let popup = child(&mut tree, root, [20.0, 20.0, 50.0, 35.0]);
        assert!(tree.set_focus_in(root, previous));
        let layer = Layer::new(popup, LayerKind::Menu).with(|layer| {
            layer.anchor = Some(invoker);
            layer.initial_focus = Some(popup);
            layer.prefer_anchor_focus_on_close = !prefer_invoker;
        });
        let opening = tree
            .open_presentation(OpenPresentation::surface(root, layer))
            .unwrap();
        assert_eq!(tree.focused(), Some(popup));
        tree.update_presentation(
            opening,
            PresentationUpdate {
                prefer_anchor_focus_on_close: Some(prefer_invoker),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(tree.close_presentation(opening));
        assert_eq!(
            tree.focused(),
            Some(if prefer_invoker { invoker } else { previous })
        );
    }
}

#[test]
fn closing_a_cross_surface_modal_restores_an_idle_seats_route() {
    let mut tree = UiTree::new();
    let prior = surface(&mut tree);
    let destination = surface(&mut tree);
    let previous = child(&mut tree, prior, [0.0, 0.0, 30.0, 30.0]);
    let modal = child(&mut tree, destination, [40.0, 40.0, 60.0, 55.0]);
    let seat = SeatId(11);
    assert!(tree.set_focus_for_seat(prior, seat, previous));
    tree.clear_focus_for_seat(seat);
    assert_eq!(tree.focused_for_seat(seat), None);
    assert_eq!(tree.focus_surface(seat), Some(prior));
    let layer = Layer::new(modal, LayerKind::Modal).with(|layer| layer.initial_focus = Some(modal));
    let mut request = OpenPresentation::surface(destination, layer);
    request.seat = Some(tree.capture_presentation_seat(seat));
    let opening = tree.open_presentation(request).unwrap();
    assert_eq!(tree.focus_surface(seat), Some(destination));
    assert_eq!(tree.focused_for_seat(seat), Some(modal));
    assert!(tree.close_presentation(opening));
    assert_eq!(tree.focused_for_seat(seat), None);
    assert_eq!(tree.focus_surface(seat), Some(prior));
}

#[test]
fn closing_a_local_popover_restores_the_idle_seat_to_its_prior_surface() {
    for (exit, default_pane) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut tree = UiTree::new();
        let prior = surface(&mut tree);
        let destination = surface(&mut tree);
        let previous = child(&mut tree, prior, [0.0, 0.0, 30.0, 30.0]);
        let mount = child(&mut tree, destination, [0.0, 0.0, 120.0, 100.0]);
        let popup = child(&mut tree, mount, [40.0, 40.0, 60.0, 55.0]);
        let lifetime = Arc::new(());
        tree.set_mount_interaction_limits(mount, Arc::downgrade(&lifetime), 1, 0)
            .unwrap();
        let seat = SeatId(11);
        if default_pane {
            let pane = child(&mut tree, destination, [140.0, 0.0, 100.0, 100.0]);
            assert!(tree.set_seat_default_scope(seat, Some(pane)));
        }
        assert!(tree.set_focus_for_seat(prior, seat, previous));
        tree.clear_focus_for_seat(seat);
        assert_eq!(tree.focus_surface(seat), Some(prior));
        let mut request =
            OpenPresentation::surface(destination, Layer::new(popup, LayerKind::Popover));
        request.seat = Some(tree.capture_presentation_seat(seat));
        let opening = tree.open_presentation(request).unwrap();
        assert_eq!(
            tree.scope_tree()
                .presentation_scope(popup)
                .unwrap()
                .scope_extent,
            ScopeExtent::LocalPanel
        );
        assert_eq!(tree.focused_for_seat(seat), None);
        assert_eq!(tree.focus_surface(seat), Some(destination));
        if exit {
            tree.set_exit_transition(popup, true);
            assert!(tree.retire_presentation(opening));
            assert!(tree.is_exiting_snapshot(popup));
        } else {
            assert!(tree.close_presentation(opening));
        }
        assert_eq!(tree.focused_for_seat(seat), None);
        assert_eq!(tree.focus_surface(seat), Some(prior));
    }
}

#[test]
fn typed_openings_reject_a_retired_seat_from_another_tree() {
    let mut issuer = UiTree::new();
    let seat = SeatId(15);
    let stale = issuer.capture_presentation_seat(seat);
    assert!(issuer.is_presentation_seat_live(stale));
    assert_eq!(stale.tree(), issuer.id());
    assert_eq!(stale.seat(), seat);
    issuer.retire_input_seat(seat);
    assert!(!issuer.is_presentation_seat_live(stale));

    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let panel = child(&mut tree, root, [0.0, 0.0, 90.0, 90.0]);
    let popup = child(&mut tree, panel, [0.0, 0.0, 30.0, 20.0]);
    let host = host(&tree, root, panel);
    let layer = Layer::new(popup, LayerKind::Popover);
    let local = tree.capture_presentation_seat(seat);
    assert_eq!(local.stamp(), stale.stamp());
    assert!(!tree.is_presentation_seat_live(stale));
    let mut surface_request = OpenPresentation::surface(root, layer);
    surface_request.seat = Some(stale);
    let before = snapshot(&tree);
    for request in [
        surface_request,
        OpenPresentation::portal_panel(host, layer, stale),
        OpenPresentation::portal_overlay(host, layer, stale),
    ] {
        assert_eq!(
            tree.open_presentation(request),
            Err(TreeError::InvalidLayer)
        );
        assert_eq!(snapshot(&tree), before);
    }
    assert!(
        tree.open_presentation(OpenPresentation::portal_panel(host, layer, local))
            .is_ok()
    );
}

#[test]
fn a_modal_with_a_virtual_floating_reference_survives_opener_retirement() {
    for (target, recycle) in [
        (PlacementTarget::ViewportCenter, false),
        (
            PlacementTarget::Rect(Rect::new(55.0, 65.0, 10.0, 8.0)),
            true,
        ),
    ] {
        let mut tree = UiTree::new();
        let root = surface(&mut tree);
        let invoker = child(&mut tree, root, [0.0, 0.0, 30.0, 30.0]);
        let modal = child(&mut tree, root, [0.0, 0.0, 30.0, 25.0]);
        let mut request = OpenPresentation::surface(root, Layer::new(modal, LayerKind::Modal));
        request.source = PresentationSource::Anchor(invoker);
        request.floating = Some(FloatingSpec::new(target, AnchorPlacement::BottomStart));
        let opening = tree.open_presentation(request).unwrap();
        tree.layout(pass(root));
        let placed = tree.layer_placement(modal).unwrap();
        let prior_invoker = tree.occupant_id(invoker).unwrap();
        if recycle {
            tree.retire_occupant(invoker).unwrap();
        } else {
            assert!(tree.remove_subtree(invoker));
        }
        assert!(!prior_invoker.is_live_in(&tree));
        assert_eq!(tree.layer_logical_opener(modal), None);
        assert_eq!(tree.opening_id(modal), Some(opening));
        tree.layout(pass(root));
        assert_eq!(tree.layer_placement(modal), Some(placed));
    }
}

#[test]
fn submenu_corridor_uses_the_floating_reference_not_the_invoker() {
    for explicit_invoker in [false, true] {
        let mut tree = UiTree::new();
        let root = surface(&mut tree);
        let menu = child(&mut tree, root, [0.0, 0.0, 110.0, 100.0]);
        let invoker = child(&mut tree, menu, [10.0, 40.0, 20.0, 20.0]);
        let anchor = child(&mut tree, menu, [45.0, 40.0, 25.0, 20.0]);
        let submenu = child(&mut tree, menu, [0.0, 0.0, 40.0, 35.0]);
        let parent = tree
            .open_presentation(OpenPresentation::surface(
                root,
                Layer::new(menu, LayerKind::Menu),
            ))
            .unwrap();
        let mut request = OpenPresentation::surface(
            root,
            Layer::new(submenu, LayerKind::Menu).with(|layer| layer.safe_corridor = true),
        );
        request.parent_opening = Some(parent);
        if explicit_invoker {
            request.source = PresentationSource::Anchor(invoker);
        }
        let mut spec =
            FloatingSpec::new(PlacementTarget::Anchor(anchor), AnchorPlacement::EndStart);
        spec.pipeline = spec
            .pipeline
            .try_with_reference_offset([30.0, 0.0])
            .unwrap();
        request.floating = Some(spec);
        tree.open_presentation(request).unwrap();
        tree.layout(pass(root));
        assert_eq!(
            tree.layer_logical_opener(submenu),
            tree.occupant_id(if explicit_invoker { invoker } else { menu })
        );
        let from_invoker = [25.0, 50.0];
        let from_anchor = [68.0, 50.0];
        let gap = [82.0, 50.0];
        assert_ne!(tree.hit_test(root, gap), Some(anchor));
        let pointer = |tree: &mut UiTree, point, delta| {
            tree.dispatch_surface_pointer(
                root,
                PointerPhase::Move(delta).at(PointerId::Mouse, point),
                Default::default(),
            )
            .target
        };
        let _ = pointer(&mut tree, from_invoker, [0.0; 2]);
        let picked = pointer(&mut tree, gap, [57.0, 0.0]);
        assert_ne!(picked, Some(invoker));
        assert_ne!(picked, Some(anchor));
        let _ = pointer(&mut tree, from_anchor, [-14.0, 0.0]);
        assert_eq!(pointer(&mut tree, gap, [14.0, 0.0]), Some(anchor));
        assert!(tree.pseudo_state(anchor).contains(PseudoState::HOVERED));
        assert!(!tree.pseudo_state(invoker).contains(PseudoState::HOVERED));
    }
}

#[test]
fn an_unprojectable_surface_popup_neither_paints_nor_hits_but_a_frozen_popup_still_paints() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let anchor = child(&mut tree, root, [60.0, 40.0, 25.0, 20.0]);
    let popup = child(&mut tree, root, [0.0, 0.0, 30.0, 20.0]);
    let frozen = child(&mut tree, root, [0.0, 0.0, 25.0, 15.0]);
    let frozen_color = Color::from_linear(0.4, 0.1, 0.8, 1.0);
    for (node, color) in [(popup, Color::WHITE), (frozen, frozen_color)] {
        tree.node_mut(node)
            .unwrap()
            .edit_style(|style| style.background = color)
            .unwrap();
        let mut request = OpenPresentation::surface(root, Layer::new(node, LayerKind::Popover));
        request.floating = Some(floating(anchor));
        tree.open_presentation(request).unwrap();
    }
    tree.layout(pass(root));
    assert!(tree.layer_placement(popup).is_some());
    assert_eq!(paint_fills(&tree, root, Color::WHITE), 1);
    assert_eq!(paint_fills(&tree, root, frozen_color), 1);
    assert!(tree.reserve_exit_snapshots(1));
    assert!(tree.begin_exit_snapshot(frozen, 1).is_some());
    tree.node_mut(anchor)
        .unwrap()
        .set_transform(Transform2d {
            translate_z: 120.0,
            perspective: 100.0,
            ..Default::default()
        })
        .unwrap();
    tree.layout(pass(root));
    assert_eq!(
        tree.placement_status(popup),
        Some(PlacementStatus::Unprojectable)
    );
    assert_eq!(paint_fills(&tree, root, Color::WHITE), 0);
    assert_eq!(paint_fills(&tree, root, frozen_color), 1);
    let bounds = tree.bounds(popup).unwrap();
    let unshifted = [bounds.x + 5.0, bounds.y + 5.0];
    assert_eq!(tree.hit_test(root, unshifted), Some(root));
    assert_eq!(tree.inspect_hit_test(root, unshifted), Some(root));
}

#[test]
fn an_unprojectable_menu_releases_pointer_and_tab_routing_without_closing() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let first = child(&mut tree, root, [10.0, 10.0, 24.0, 24.0]);
    let second = child(&mut tree, root, [40.0, 10.0, 24.0, 24.0]);
    let anchor = child(&mut tree, root, [100.0, 60.0, 20.0, 20.0]);
    let menu = child(&mut tree, root, [0.0, 0.0, 40.0, 32.0]);
    let item = child(&mut tree, menu, [0.0, 0.0, 30.0, 24.0]);
    let action = ActionId(1);
    tree.set_click_action(first, Some(action));
    tree.layout(pass(root));
    assert!(tree.set_focus_in(root, first));
    let opening = tree
        .open_presentation(floating_layer(
            root,
            Layer::new(menu, LayerKind::Menu).with(|layer| {
                layer.initial_focus = Some(item);
                layer.managed_dismissal = true;
                layer.dismiss_on_escape = true;
            }),
            floating(anchor),
        ))
        .unwrap();
    tree.layout(pass(root));
    let point = [15.0, 15.0];
    assert_eq!(tree.hit_test(root, point), None);
    assert_eq!(tree.focused(), Some(item));
    let context = tree
        .capture_command_context(root, SeatId::PRIMARY, Some(item))
        .unwrap();
    assert!(context.is_valid_in(&tree));

    tree.node_mut(anchor)
        .unwrap()
        .set_transform(Transform2d {
            translate_z: 120.0,
            perspective: 100.0,
            ..Default::default()
        })
        .unwrap();
    tree.layout(pass(root));
    assert_eq!(
        tree.placement_status(menu),
        Some(PlacementStatus::Unprojectable)
    );
    assert_eq!(tree.opening_id(menu), Some(opening));
    assert_eq!(tree.focused(), Some(first));
    assert!(!context.is_valid_in(&tree));
    assert!(!tree.set_focus_in(root, item));
    let _ = tree.dispatch(
        root,
        InputEvent::Cancel {
            seat: SeatId::PRIMARY,
            device: ActiveInputDevice::Gamepad,
        },
        Default::default(),
    );
    assert!(tree.drain_dismiss_attempts().next().is_none());
    let tab = tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Tab, Default::default()),
            repeat: false,
        },
        Default::default(),
    );
    assert!(tab.consumed);
    assert_eq!(tree.focused(), Some(second));
    assert_eq!(tree.hit_test(root, point), Some(first));
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        let response = tree.dispatch_surface_pointer(
            root,
            phase.at(PointerId::Mouse, point),
            Default::default(),
        );
        assert_eq!(response.target, Some(first));
    }
    assert!(tree.drain_actions().any(|event| matches!(event, UiAction::Trigger { source, action: activated, .. } if source == first && activated == action)));
    assert_eq!(tree.opening_id(menu), Some(opening));

    let modal = child(&mut tree, root, [0.0, 0.0, 40.0, 32.0]);
    tree.open_presentation(floating_layer(
        root,
        Layer::new(modal, LayerKind::Modal),
        floating(anchor),
    ))
    .unwrap();
    tree.layout(pass(root));
    assert_eq!(
        tree.placement_status(modal),
        Some(PlacementStatus::Unprojectable)
    );
    assert_eq!(tree.active_modal_for(root, first).unwrap().root, modal);
    assert_ne!(tree.hit_test(root, point), Some(first));
    assert!(!tree.set_focus_in(root, first));
}

#[test]
fn an_escape_receipt_stays_revoked_when_a_menu_recovers_its_projection() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let anchor = child(&mut tree, root, [100.0, 60.0, 20.0, 20.0]);
    let menu = child(&mut tree, root, [0.0, 0.0, 40.0, 32.0]);
    let opening = tree
        .open_presentation(floating_layer(
            root,
            managed(menu, LayerKind::Menu),
            floating(anchor),
        ))
        .unwrap();
    tree.layout(pass(root));
    assert!(tree.layer_placement(menu).is_some());
    let escape = KeyStroke::logical(KeyCode::Escape, Default::default());
    let press = |tree: &mut UiTree| {
        assert!(
            tree.dispatch(
                root,
                InputEvent::KeyDown {
                    stroke: escape.clone(),
                    repeat: false
                },
                Default::default(),
            )
            .consumed
        );
        let attempt = tree.drain_dismiss_attempts().next().unwrap();
        assert_eq!(
            (attempt.root, attempt.reason),
            (menu, DismissReason::Escape)
        );
        attempt
    };
    let old = press(&mut tree);
    assert!(tree.is_current_dismiss_attempt(old));
    let _ = tree.dispatch(
        root,
        InputEvent::KeyUp {
            stroke: escape.clone(),
        },
        Default::default(),
    );

    tree.node_mut(anchor)
        .unwrap()
        .set_transform(Transform2d {
            translate_z: 120.0,
            perspective: 100.0,
            ..Default::default()
        })
        .unwrap();
    tree.layout(pass(root));
    assert_eq!(
        tree.placement_status(menu),
        Some(PlacementStatus::Unprojectable)
    );
    assert_eq!(tree.opening_id(menu), Some(opening));
    assert!(!tree.is_current_dismiss_attempt(old));

    move_node(&mut tree, anchor, [0.0; 2]);
    tree.layout(pass(root));
    assert!(tree.layer_placement(menu).is_some());
    assert!(!tree.is_current_dismiss_attempt(old));
    assert!(!tree.resolve_dismiss_attempt(old, true));
    assert_eq!(tree.opening_id(menu), Some(opening));
    let fresh = press(&mut tree);
    assert!(tree.is_current_dismiss_attempt(fresh));
    assert!(tree.resolve_dismiss_attempt(fresh, true));
}

#[derive(Clone, Copy, Debug)]
enum ModelOpening {
    Closed,
    Live { id: OpeningId, parent: bool },
    Exiting { old: OpeningId, parent: bool },
}

#[test]
fn seeded_lifecycle_keeps_openings_scopes_and_placement_consistent() {
    let mut tree = UiTree::new();
    let surface = surface(&mut tree);
    let mount = child(&mut tree, surface, [0.0, 0.0, 150.0, 140.0]);
    let anchor = child(&mut tree, mount, [15.0, 20.0, 25.0, 15.0]);
    let parent = child(&mut tree, mount, [0.0, 90.0, 120.0, 30.0]);
    let lifetime = Arc::new(());
    tree.set_mount_interaction_limits(mount, Arc::downgrade(&lifetime), 5, 2)
        .unwrap();
    let parent_id = tree
        .open_presentation(OpenPresentation::surface(
            surface,
            Layer::new(parent, LayerKind::Persistent),
        ))
        .unwrap();
    let host = host(&tree, surface, mount);
    let spawn = |tree: &mut UiTree| {
        let node = child(tree, mount, [0.0, 0.0, 12.0, 8.0]);
        tree.set_exit_animation(node, Some(Arc::new(Animation::default())));
        tree.park_layer(node).unwrap();
        node
    };
    let mut nodes = std::array::from_fn::<_, 4, _>(|_| spawn(&mut tree));
    let mut model = [ModelOpening::Closed; 4];
    let mut last = [None; 4];
    let mut saw = [false; 8];
    let mut seed = 0x3ab7_0fb3_u32;
    for step in 0..384 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let i = (seed as usize >> 8) % nodes.len();
        let operation = seed as usize % saw.len();
        let root = nodes[i];
        let parented = seed & 0x8000 != 0;
        let mut request = overlay(&tree, host, Layer::new(root, LayerKind::Popover));
        request.floating = Some(floating(anchor));
        request.parent_opening = parented.then_some(parent_id);
        match (operation, model[i]) {
            (0, ModelOpening::Closed) => {
                let id = tree.open_presentation(request).unwrap();
                assert_ne!(Some(id), last[i]);
                model[i] = ModelOpening::Live {
                    id,
                    parent: parented,
                };
                last[i] = Some(id);
            }
            (1, ModelOpening::Live { id, .. }) => tree
                .update_presentation(
                    id,
                    PresentationUpdate {
                        placement_size: Some(PlacementSize::empty()),
                        scrim_opacity: Some(if parented { 0.4 } else { 0.9 }),
                        ..Default::default()
                    },
                )
                .unwrap(),
            (2, ModelOpening::Live { id, .. }) => {
                let next = tree.replace_presentation(id, request).unwrap();
                assert_ne!(next, id);
                model[i] = ModelOpening::Live {
                    id: next,
                    parent: parented,
                };
                last[i] = Some(next);
            }
            (3, ModelOpening::Live { id, parent }) => {
                assert!(tree.retire_layer(root));
                model[i] = ModelOpening::Exiting { old: id, parent };
            }
            (4, ModelOpening::Exiting { old, parent }) => {
                tree.cancel_exit(root);
                let id = tree.opening_id(root).unwrap();
                assert_ne!(id, old);
                model[i] = ModelOpening::Live { id, parent };
                last[i] = Some(id);
            }
            (5, ModelOpening::Live { .. }) => {
                let side = if parented {
                    AnchorPlacement::TopEnd
                } else {
                    AnchorPlacement::BottomStart
                };
                tree.set_anchor_placement(root, Some(anchor_spec(anchor, side)))
                    .unwrap();
            }
            (6, _) => {
                assert!(tree.remove_subtree(root));
                assert!(tree.opening_id(root).is_none());
                nodes[i] = spawn(&mut tree);
                model[i] = ModelOpening::Closed;
            }
            (7, _) => tree.layout(pass(surface)),
            _ => {
                if let Some(stale) =
                    last[i].filter(|_| !matches!(model[i], ModelOpening::Live { .. }))
                {
                    let before = snapshot(&tree);
                    assert_eq!(
                        tree.update_presentation(stale, PresentationUpdate::default()),
                        Err(TreeError::InvalidLayer)
                    );
                    assert_eq!(snapshot(&tree), before);
                }
            }
        }
        saw[operation] = true;
        let mut expected_children = 0;
        let mut expected_reservations = 1;
        for (i, &node) in nodes.iter().enumerate() {
            let record = tree.scope_tree().presentation_scope(node).unwrap();
            let state = model[i];
            let stale = match state {
                ModelOpening::Live { id, parent } => {
                    expected_children += usize::from(parent);
                    expected_reservations += 1;
                    assert_eq!(tree.opening_id(node), Some(id), "step {step}");
                    assert_eq!(record.opening_generation, id.generation());
                    assert_eq!(record.scope_extent, ScopeExtent::LocalPanel);
                    assert_eq!(record.mount_scope, Some(mount));
                    assert_eq!(tree.portal_host(node), Some(host));
                    assert_eq!(
                        tree.layers()
                            .paint_order()
                            .find(|layer| layer.root == node)
                            .unwrap()
                            .parent_layer,
                        parent.then_some(parent_id.root().node)
                    );
                    assert!(record.active);
                    let status = tree.placement_status(node).unwrap();
                    if operation == 7 {
                        assert!(
                            matches!(status, PlacementStatus::Placed(_)),
                            "step {step}: {status:?}"
                        );
                    } else {
                        assert_ne!(status, PlacementStatus::Unprojectable);
                    }
                    None
                }
                ModelOpening::Closed | ModelOpening::Exiting { .. } => {
                    expected_reservations +=
                        usize::from(matches!(state, ModelOpening::Exiting { .. }));
                    assert!(!record.active);
                    assert_eq!(tree.opening_id(node), None);
                    assert_eq!(tree.placement_status(node), None);
                    last[i]
                }
            };
            if let Some(stale) = stale {
                assert_eq!(
                    tree.update_presentation(stale, PresentationUpdate::default()),
                    Err(TreeError::InvalidLayer)
                );
            }
        }
        assert_eq!(
            tree.layers().open_child_layers(parent),
            expected_children,
            "step {step}"
        );
        assert_eq!(
            tree.check_mount_interaction_limits(mount, expected_reservations, 2),
            Ok(())
        );
        assert_eq!(
            tree.check_mount_interaction_limits(mount, expected_reservations - 1, 2),
            Err(TreeError::MountOverlayLimit(expected_reservations - 1))
        );
    }
    assert_eq!(saw, [true; 8]);
}
