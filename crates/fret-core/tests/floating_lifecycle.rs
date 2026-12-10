#![forbid(unsafe_code)]

use std::sync::Arc;

use allocation_counter::measure;
use fret_core::behaviors::scope::ScopeRecord;
use fret_core::behaviors::{
    Animation, DismissAttempt, FloatingSpec, Layer, LayerKind, OpenPresentation, OpeningId,
    Placement, PlacementPipeline, PlacementSize, PlacementStatus, PlacementStep, PlacementTarget,
    PortalClip, PortalHost, PortalModal, PresentationDestination, PresentationSource,
    PresentationUpdate,
};
use fret_core::input::PointerPhase;
use fret_core::layout::{
    AnchorPlacement, AnchorPlacementSpec, AxisSizing, ContainerTopology, LayoutPass, Length,
    RootSizing, ViewportMetrics,
};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::semantics::SemanticsFlags;
use fret_core::text::TextLayoutCache;
use fret_core::{
    ActiveInputDevice, DirtyFlags, FocusMode, InputEvent, NodeId, NodeKind, NodeStyle,
    PointerButton, PointerId, PseudoState, ScopeExtent, SeatId, Transform2d, TreeError, UiAction,
    UiTree,
};
use fret_render::{Color, DrawCmd, DrawList, Rect};

const VIEW: [f32; 2] = [240.0, 180.0];

fn pass<'a>(surface: NodeId) -> LayoutPass<'a> {
    LayoutPass::new(ViewportMetrics::new(VIEW)).for_root(surface, RootSizing::Surface)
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
    OpenPresentation::portal_overlay(host, layer, tree.seat_stamp(SeatId::PRIMARY))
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
    let first_seat = tree.seat_stamp(seat);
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
    assert_eq!(tree.presentation_seat(root), Some(first_seat));
    assert_eq!(tree.layers().open_child_layers(parent_a), 1);
    assert!(tree.has_pending_dismiss_attempt(root));
    assert!(tree.is_current_dismiss_attempt(attempt));

    let second_seat = SeatId(8);
    let stale = tree.seat_stamp(second_seat);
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
        seat: tree.seat_stamp(second_seat),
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
fn cancel_exit_restores_declarative_anchor_and_revokes_old_receipts() {
    let mut tree = UiTree::new();
    let root = surface(&mut tree);
    let panel = child(&mut tree, root, [0.0, 0.0, 140.0, 90.0]);
    let opener = child(&mut tree, panel, [30.0, 15.0, 16.0, 20.0]);
    let popup = child(&mut tree, panel, [0.0, 0.0, 25.0, 10.0]);
    let host = host(&tree, root, panel);
    let seat = SeatId(3);
    assert!(tree.set_focus_for_seat(root, seat, opener));
    let stamp = tree.seat_stamp(seat);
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
