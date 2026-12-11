#![forbid(unsafe_code)]

use std::sync::Arc;

use fret_core::behaviors::{
    DismissReason, FloatingSpec, Layer, LayerKind, OpenPresentation, OutsidePressPolicy,
    PlacementTarget, PortalClip, PortalModal, PresentationDestination, PresentationSource,
    PresentationUpdate,
};
use fret_core::input::PointerPhase;
use fret_core::layout::AnchorPlacement;
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{
    ActionId, CommandDescriptor, CommitPolicy, FocusMode, InputEvent, InputResponse, KeyBinding,
    KeyChord, KeyCode, KeyStroke, NodeId, NodeKind, NodeStyle, PathId, PointerButton,
    PointerFilter, PointerId, ScopeExtent, ScopeKind, SeatId, TreeError, UiAction, UiTree,
    WriteBinding,
};
use fret_render::{Color, DrawCmd, DrawList, Rect};

const VIEWPORT: Rect = Rect::new(0.0, 0.0, 240.0, 140.0);
const LEFT: Rect = Rect::new(0.0, 0.0, 120.0, 140.0);
const RIGHT: Rect = Rect::new(120.0, 0.0, 120.0, 140.0);
const LEFT_BACKDROP: [f32; 2] = [12.0, 12.0];
const RIGHT_PRESS: [f32; 2] = [142.0, 12.0];

fn box_at(tree: &mut UiTree, parent: Option<NodeId>, rect: Rect, focusable: bool) -> NodeId {
    let node = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.focus_mode = FocusMode::from(focusable)),
    );
    if let Some(parent) = parent {
        tree.append_child(parent, node).unwrap();
    }
    tree.node_mut(node).unwrap().set_bounds(rect).unwrap();
    node
}

fn restrict(tree: &mut UiTree, root: NodeId, lifetime: &Arc<()>) {
    tree.set_mount_interaction_limits(root, Arc::downgrade(lifetime), 4, 4)
        .unwrap();
}

fn modal(root: NodeId) -> Layer {
    Layer::new(root, LayerKind::Modal).with(|layer| {
        layer.scrim_color = Color::from_linear(0.0, 0.0, 0.0, 0.5);
        layer.dismiss_on_escape = true;
        layer.dismiss_on_backdrop = true;
    })
}

fn key(tree: &mut UiTree, surface: NodeId, code: KeyCode) -> InputResponse {
    tree.dispatch(
        surface,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(code, Default::default()),
            repeat: false,
        },
        Default::default(),
    )
}

fn click(tree: &mut UiTree, surface: NodeId, point: [f32; 2]) {
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        let _ = tree.dispatch(
            surface,
            phase.at(PointerId::Mouse, point),
            Default::default(),
        );
    }
}

fn scrim_alphas(tree: &UiTree, surface: NodeId) -> [f32; 2] {
    let mut draw = DrawList::new();
    extract_draw_list(
        tree,
        surface,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    [LEFT_BACKDROP, RIGHT_PRESS].map(|[x, y]| {
        1.0 - draw
            .commands()
            .iter()
            .filter_map(|command| match command {
                DrawCmd::SdfQuad {
                    bounds,
                    fill,
                    opacity,
                    ..
                } if bounds.contains(x, y) => Some(1.0 - fill.a * opacity),
                _ => None,
            })
            .product::<f32>()
    })
}

fn active_modal(tree: &UiTree, surface: NodeId, target: NodeId) -> Option<NodeId> {
    tree.active_modal_for(surface, target)
        .map(|layer| layer.root)
}

#[test]
fn mount_installation_commutes_with_opening_nested_modals() {
    for restrict_first in [true, false] {
        let mut tree = UiTree::new();
        let surface = box_at(&mut tree, None, VIEWPORT, false);
        let left = box_at(&mut tree, Some(surface), LEFT, false);
        let right = box_at(&mut tree, Some(surface), RIGHT, false);
        let first = box_at(
            &mut tree,
            Some(right),
            Rect::new(130.0, 5.0, 25.0, 25.0),
            true,
        );
        let second = box_at(
            &mut tree,
            Some(right),
            Rect::new(170.0, 5.0, 25.0, 25.0),
            true,
        );
        let outer = box_at(
            &mut tree,
            Some(left),
            Rect::new(28.0, 35.0, 68.0, 75.0),
            true,
        );
        let inner = box_at(
            &mut tree,
            Some(outer),
            Rect::new(40.0, 45.0, 30.0, 30.0),
            true,
        );
        let lifetime = Arc::new(());
        restrict(&mut tree, right, &lifetime);
        if restrict_first {
            restrict(&mut tree, left, &lifetime);
        }

        tree.open_layer(surface, modal(outer)).unwrap();
        tree.open_layer(surface, modal(inner)).unwrap();
        let openings = [outer, inner].map(|root| tree.layer_open_generation(root).unwrap());
        if !restrict_first {
            assert_eq!(active_modal(&tree, surface, first), Some(inner));
            assert_eq!(scrim_alphas(&tree, surface), [0.5, 0.5]);
            restrict(&mut tree, left, &lifetime);
        }

        let [outer_scope, inner_scope] = [outer, inner].map(|root| {
            let scope = tree.scope_tree().presentation_scope(root).unwrap();
            assert_eq!(scope.mount_scope, Some(left));
            assert_eq!(scope.scope_extent, ScopeExtent::LocalPanel);
            scope
        });
        assert_eq!(
            [
                outer_scope.opening_generation,
                inner_scope.opening_generation
            ],
            openings
        );
        assert_eq!(
            outer_scope.logical_parent,
            tree.scope_tree().scope_for(left, ScopeKind::Mount)
        );
        assert_eq!(inner_scope.logical_parent, Some(outer_scope.id));
        assert_eq!(active_modal(&tree, surface, left), Some(inner));
        assert_eq!(active_modal(&tree, surface, first), None);
        assert_eq!(scrim_alphas(&tree, surface), [0.5, 0.0]);

        let command = ActionId(1);
        tree.commands_mut()
            .register(CommandDescriptor::new(command, "Sibling command"));
        assert!(tree.install_keymap(
            surface,
            vec![KeyBinding::new(
                KeyChord::single(KeyStroke::logical(KeyCode::Function(5), Default::default())),
                command,
            )],
        ));
        assert!(tree.set_focus_in(surface, first));
        assert!(key(&mut tree, surface, KeyCode::Tab).consumed);
        assert_eq!(tree.focused(), Some(second));
        assert!(key(&mut tree, surface, KeyCode::Function(5)).consumed);
        assert!(matches!(
            tree.drain_actions().next(),
            Some(UiAction::Trigger { action, command_context: Some(context), .. })
                if action == command && context.target() == second
        ));
        assert!(!key(&mut tree, surface, KeyCode::Escape).consumed);
        assert_eq!(tree.focused(), Some(second));
        assert!(tree.drain_dismiss_attempts().next().is_none());

        let pointer_action = ActionId(2);
        tree.set_click_action(first, Some(pointer_action));
        assert_eq!(tree.hit_test(surface, RIGHT_PRESS), Some(first));
        click(&mut tree, surface, RIGHT_PRESS);
        assert!(matches!(
            tree.drain_actions().next(),
            Some(UiAction::Trigger { action, .. }) if action == pointer_action
        ));
        assert!(tree.drain_dismiss_attempts().next().is_none());

        click(&mut tree, surface, LEFT_BACKDROP);
        let attempt = tree.drain_dismiss_attempts().next().unwrap();
        assert_eq!(
            (attempt.root, attempt.reason),
            (inner, DismissReason::Backdrop)
        );
        assert!(tree.resolve_dismiss_attempt(attempt, false));
        assert!(tree.set_focus_in(surface, inner));
        assert!(key(&mut tree, surface, KeyCode::Escape).consumed);
        let attempt = tree.drain_dismiss_attempts().next().unwrap();
        assert_eq!(
            (attempt.root, attempt.reason),
            (inner, DismissReason::Escape)
        );
        assert!(tree.resolve_dismiss_attempt(attempt, true));
        assert_eq!(active_modal(&tree, surface, left), Some(outer));
        assert_eq!(active_modal(&tree, surface, first), None);
    }
}

fn assert_rejected_without_mutation(tree: &mut UiTree, surface: NodeId, layer: Layer) {
    let paint_order: Vec<_> = tree.layers().paint_order().collect();
    let child_scope = tree.scope_tree().presentation_scope(layer.root);
    let parent_children = layer
        .parent_layer
        .map(|parent| tree.layers().open_child_layers(parent));
    let counts = (tree.len(), tree.scope_tree().len());
    let focus = (
        tree.focused(),
        tree.focus_revision_for_seat(SeatId::PRIMARY),
    );
    let scrims = scrim_alphas(tree, surface);
    tree.clear_dirty();

    assert_eq!(
        tree.open_layer(surface, layer),
        Err(TreeError::InvalidLayer),
        "{:?}",
        layer.parent_layer
    );

    assert!(tree.layers().paint_order().eq(paint_order));
    assert_eq!(
        tree.scope_tree().presentation_scope(layer.root),
        child_scope
    );
    assert_eq!(
        layer
            .parent_layer
            .map(|parent| tree.layers().open_child_layers(parent)),
        parent_children
    );
    assert_eq!((tree.len(), tree.scope_tree().len()), counts);
    assert_eq!(
        (
            tree.focused(),
            tree.focus_revision_for_seat(SeatId::PRIMARY)
        ),
        focus
    );
    assert_eq!(scrim_alphas(tree, surface), scrims);
    assert!(tree.dirty_nodes().is_empty());
    assert!(tree.pending_actions().is_empty());
    assert!(tree.drain_dismiss_attempts().next().is_none());
}

#[test]
fn sibling_mount_cannot_supply_a_parent_or_opener() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, VIEWPORT, false);
    let left = box_at(&mut tree, Some(surface), LEFT, false);
    let right = box_at(&mut tree, Some(surface), RIGHT, false);
    let child = box_at(&mut tree, Some(left), LEFT, true);
    let parent = box_at(&mut tree, Some(right), RIGHT, true);
    let lifetime = Arc::new(());
    restrict(&mut tree, left, &lifetime);
    restrict(&mut tree, right, &lifetime);
    tree.open_layer(surface, modal(parent)).unwrap();
    assert!(tree.set_focus_in(surface, parent));
    assert_eq!(scrim_alphas(&tree, surface), [0.0, 0.5]);

    for (parent_layer, anchor) in [
        (Some(parent), None),
        (Some(parent), Some(parent)),
        (None, Some(parent)),
    ] {
        assert_rejected_without_mutation(
            &mut tree,
            surface,
            modal(child).with(|layer| {
                layer.parent_layer = parent_layer;
                layer.anchor = anchor;
            }),
        );
    }
}

#[test]
fn explicit_parent_must_be_an_active_same_surface_presentation_outside_the_child() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, VIEWPORT, false);
    let other_surface = box_at(&mut tree, None, VIEWPORT, false);
    let candidate = box_at(&mut tree, Some(surface), LEFT, false);
    let parked = box_at(&mut tree, Some(surface), LEFT, false);
    let exiting = box_at(&mut tree, Some(surface), LEFT, false);
    let descendant = box_at(&mut tree, Some(candidate), LEFT, false);
    let foreign = box_at(&mut tree, Some(other_surface), LEFT, false);
    let missing = box_at(&mut tree, Some(surface), LEFT, false);
    assert!(tree.remove_subtree(missing));
    for (owner, root) in [
        (surface, parked),
        (surface, exiting),
        (surface, descendant),
        (other_surface, foreign),
    ] {
        tree.open_layer(owner, Layer::new(root, LayerKind::Popover))
            .unwrap();
    }
    tree.park_layer(parked).unwrap();
    tree.set_exit_transition(exiting, true);
    assert!(tree.retire_layer(exiting));
    assert!(tree.layers().contains(exiting));
    assert_eq!(tree.layer_open_generation(exiting), None);

    for parent in [parked, exiting, descendant, foreign, missing, candidate] {
        assert_rejected_without_mutation(
            &mut tree,
            surface,
            modal(candidate).with(|layer| {
                layer.parent_layer = Some(parent);
            }),
        );
    }
}

#[test]
fn a_frozen_exiting_presentation_rejects_lexical_children_until_they_move_out() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, VIEWPORT, false);
    let parent = box_at(&mut tree, Some(surface), LEFT, false);
    let child = box_at(&mut tree, Some(parent), LEFT, false);
    tree.open_layer(surface, Layer::new(parent, LayerKind::Popover))
        .unwrap();
    tree.set_exit_transition(parent, true);
    assert!(tree.retire_layer(parent));
    assert!(tree.layers().contains(parent));

    let layer = Layer::new(child, LayerKind::Popover);
    assert!(tree.is_exiting_snapshot(child));
    assert_rejected_without_mutation(&mut tree, surface, layer);
    tree.append_child(surface, child).unwrap();
    assert!(!tree.is_exiting_snapshot(child));
    tree.open_layer(surface, layer).unwrap();
    assert!(
        tree.layers()
            .paint_order()
            .any(|opened| opened.root == child && opened.parent_layer.is_none())
    );
    assert_eq!(tree.layer_logical_opener(child), None);
}

#[test]
fn a_host_modal_can_parent_a_restricted_modal_through_its_in_mount_opener() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, VIEWPORT, false);
    let host = box_at(&mut tree, Some(surface), VIEWPORT, false);
    let outside = box_at(&mut tree, Some(host), RIGHT, true);
    let mount = box_at(&mut tree, Some(host), LEFT, false);
    let opener = box_at(&mut tree, Some(mount), LEFT, true);
    let child = box_at(
        &mut tree,
        Some(mount),
        Rect::new(30.0, 35.0, 60.0, 70.0),
        true,
    );
    let lifetime = Arc::new(());
    restrict(&mut tree, mount, &lifetime);
    tree.open_layer(surface, modal(host)).unwrap();

    let nested = modal(child).with(|layer| layer.parent_layer = Some(host));
    assert_rejected_without_mutation(&mut tree, surface, nested);
    assert_rejected_without_mutation(
        &mut tree,
        surface,
        nested.with(|layer| layer.anchor = Some(outside)),
    );
    tree.open_layer(surface, modal(child)).unwrap();
    assert_eq!(tree.layer_logical_opener(child), None);
    assert_eq!(tree.layers().open_child_layers(host), 0);
    assert!(tree.close_layer(child));
    assert!(tree.set_focus_in(surface, opener));

    let command = tree
        .capture_command_context(surface, SeatId::PRIMARY, Some(opener))
        .unwrap();
    tree.open_layer_with_command_context(surface, nested, Arc::new(command))
        .unwrap();
    assert_eq!(tree.layer_logical_opener(child), tree.occupant_id(opener));
    assert_eq!(tree.layers().open_child_layers(host), 1);
    assert_eq!(active_modal(&tree, surface, opener), Some(child));
    assert_eq!(active_modal(&tree, surface, outside), Some(host));

    assert!(tree.set_focus_in(surface, child));
    assert!(key(&mut tree, surface, KeyCode::Escape).consumed);
    let attempt = tree.drain_dismiss_attempts().next().unwrap();
    assert_eq!(attempt.root, child);
    assert!(tree.resolve_dismiss_attempt(attempt, true));
    assert_eq!(tree.focused(), Some(opener));
    assert_eq!(active_modal(&tree, surface, outside), Some(host));
}

#[test]
fn mount_tightening_preserves_local_portal_panels_and_bounds_surface_portals() {
    for (policy, restrict_first) in [
        (PortalModal::Local, true),
        (PortalModal::Local, false),
        (PortalModal::Surface, true),
        (PortalModal::Surface, false),
    ] {
        let mut tree = UiTree::new();
        let surface = box_at(&mut tree, None, VIEWPORT, false);
        let mount = box_at(&mut tree, Some(surface), LEFT, false);
        let right = box_at(&mut tree, Some(surface), RIGHT, false);
        let panel = box_at(
            &mut tree,
            Some(mount),
            Rect::new(0.0, 0.0, 90.0, 100.0),
            false,
        );
        let peer = box_at(
            &mut tree,
            Some(mount),
            Rect::new(0.0, 110.0, 90.0, 30.0),
            true,
        );
        let nested_mount = box_at(
            &mut tree,
            Some(panel),
            Rect::new(0.0, 0.0, 30.0, 30.0),
            true,
        );
        let nested_button = box_at(
            &mut tree,
            Some(nested_mount),
            Rect::new(3.0, 3.0, 15.0, 15.0),
            true,
        );
        let panel_button = box_at(
            &mut tree,
            Some(panel),
            Rect::new(55.0, 5.0, 23.0, 23.0),
            true,
        );
        for backdrop in [surface, mount, panel] {
            tree.node_mut(backdrop)
                .unwrap()
                .edit_style(|style| style.pointer_filter = PointerFilter::IgnoreSelf)
                .unwrap();
        }
        let blank = [80.0, 85.0];
        assert_eq!(tree.hit_test(surface, blank), None);
        let child = box_at(
            &mut tree,
            Some(panel),
            Rect::new(35.0, 35.0, 30.0, 30.0),
            true,
        );
        let lifetime = Arc::new(());
        restrict(&mut tree, nested_mount, &lifetime);
        restrict(&mut tree, right, &lifetime);
        if restrict_first {
            restrict(&mut tree, mount, &lifetime);
        }

        let host = tree
            .capture_portal_host(surface, panel, PortalClip::Panel, policy)
            .unwrap();
        let result = tree.open_portal(host, modal(child), None, None, SeatId::PRIMARY);
        if policy == PortalModal::Surface && restrict_first {
            assert_eq!(result, Err(TreeError::InvalidLayer));
            assert_eq!(active_modal(&tree, surface, right), None);
            continue;
        }
        result.unwrap();
        let generation = tree.layer_open_generation(child);
        assert_eq!(
            active_modal(&tree, surface, right),
            (policy == PortalModal::Surface).then_some(child)
        );
        if !restrict_first {
            restrict(&mut tree, mount, &lifetime);
        }

        let scope = tree.scope_tree().presentation_scope(child).unwrap();
        assert_eq!(scope.scope_extent, ScopeExtent::LocalPanel);
        assert_eq!(scope.mount_scope, Some(mount));
        assert_eq!(tree.layer_open_generation(child), generation);
        assert_eq!(active_modal(&tree, surface, panel), Some(child));
        assert_eq!(active_modal(&tree, surface, right), None);
        assert_eq!(active_modal(&tree, surface, nested_mount), None);
        assert_eq!(
            active_modal(&tree, surface, peer),
            (policy == PortalModal::Surface).then_some(child)
        );
        let nested_action = ActionId(20);
        tree.set_click_action(nested_button, Some(nested_action));
        tree.set_click_action(panel_button, Some(ActionId(21)));
        let nested_point = [8.0, 8.0];
        assert_eq!(tree.hit_test(surface, nested_point), Some(nested_button));
        click(&mut tree, surface, nested_point);
        assert!(matches!(
            tree.drain_actions().next(),
            Some(UiAction::Trigger { action, .. }) if action == nested_action
        ));
        assert!(tree.drain_dismiss_attempts().next().is_none());
        assert_eq!(tree.layer_open_generation(child), generation);

        for (point, underlay) in [([60.0, 12.0], Some(panel_button)), (blank, Some(panel))] {
            assert_eq!(tree.inspect_hit_test(surface, point), underlay);
            assert_eq!(tree.hit_test(surface, point), None);
            click(&mut tree, surface, point);
            assert!(tree.drain_actions().next().is_none());
            let attempt = tree.drain_dismiss_attempts().next().unwrap();
            assert_eq!(
                (attempt.root, attempt.reason),
                (child, DismissReason::Backdrop)
            );
            assert!(tree.resolve_dismiss_attempt(attempt, false));
        }

        let inner_modal = box_at(
            &mut tree,
            Some(nested_mount),
            Rect::new(18.0, 18.0, 10.0, 10.0),
            true,
        );
        tree.open_layer(surface, modal(inner_modal)).unwrap();
        assert_eq!(tree.hit_test(surface, nested_point), None);
        click(&mut tree, surface, nested_point);
        assert!(tree.drain_actions().next().is_none());
        let attempt = tree.drain_dismiss_attempts().next().unwrap();
        assert_eq!(
            (attempt.root, attempt.reason),
            (inner_modal, DismissReason::Backdrop)
        );
        assert!(tree.resolve_dismiss_attempt(attempt, false));
        assert_eq!(tree.layer_open_generation(child), generation);
    }
}

#[test]
fn reparenting_a_layer_across_mount_boundaries_releases_its_reservation() {
    for (restricted_source, exiting) in [(false, false), (true, false), (true, true)] {
        let mut tree = UiTree::new();
        let surface = box_at(&mut tree, None, VIEWPORT, false);
        let left = box_at(&mut tree, Some(surface), LEFT, false);
        let right = box_at(&mut tree, Some(surface), RIGHT, false);
        let underlying = box_at(
            &mut tree,
            Some(left),
            Rect::new(10.0, 10.0, 30.0, 20.0),
            true,
        );
        let dialog = box_at(
            &mut tree,
            Some(left),
            Rect::new(42.0, 40.0, 30.0, 40.0),
            true,
        );
        let lifetime = Arc::new(());
        if restricted_source {
            tree.set_mount_interaction_limits(left, Arc::downgrade(&lifetime), 1, 0)
                .unwrap();
        }
        tree.set_mount_interaction_limits(right, Arc::downgrade(&lifetime), 0, 0)
            .unwrap();
        let opening = tree
            .open_presentation(OpenPresentation::surface(surface, modal(dialog)))
            .unwrap();
        let scope = tree.scope_tree().presentation_scope(dialog).unwrap();
        assert_eq!(scope.mount_scope, restricted_source.then_some(left));
        assert_eq!(
            tree.active_modal_for(surface, underlying).unwrap().root,
            dialog
        );
        if exiting {
            tree.set_exit_transition(dialog, true);
            assert!(tree.retire_presentation(opening));
            assert!(tree.is_exiting_snapshot(dialog));
        }

        tree.append_child(right, dialog).unwrap();
        assert_eq!(tree.parent(dialog), Some(right));
        assert_eq!(tree.opening_id(dialog), None);
        assert!(!tree.layers().contains(dialog));
        assert!(!tree.is_exiting_snapshot(dialog));
        assert_eq!(tree.active_modal_for(surface, underlying), None);
        assert_eq!(tree.check_mount_interaction_limits(left, 0, 0), Ok(()));
        assert_eq!(tree.check_mount_interaction_limits(right, 0, 0), Ok(()));
        assert_eq!(
            tree.open_layer(surface, modal(dialog)),
            Err(TreeError::MountOverlayLimit(0))
        );

        tree.set_mount_interaction_limits(right, Arc::downgrade(&lifetime), 1, 0)
            .unwrap();
        tree.open_layer(surface, modal(dialog)).unwrap();
        let moved = tree.scope_tree().presentation_scope(dialog).unwrap();
        assert_eq!(
            (moved.mount_scope, moved.scope_extent),
            (Some(right), ScopeExtent::LocalPanel)
        );
        assert_eq!(tree.active_modal_for(surface, underlying), None);
    }
}

#[test]
fn a_late_inner_mount_retires_an_independent_cross_mount_geometric_anchor() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, VIEWPORT, false);
    let outer = box_at(&mut tree, Some(surface), LEFT, false);
    let inner = box_at(
        &mut tree,
        Some(outer),
        Rect::new(0.0, 0.0, 55.0, 60.0),
        false,
    );
    let anchor = box_at(
        &mut tree,
        Some(inner),
        Rect::new(10.0, 10.0, 20.0, 20.0),
        true,
    );
    let opener = box_at(
        &mut tree,
        Some(outer),
        Rect::new(60.0, 10.0, 20.0, 20.0),
        true,
    );
    let popup = box_at(
        &mut tree,
        Some(outer),
        Rect::new(65.0, 45.0, 40.0, 20.0),
        true,
    );
    let lifetime = Arc::new(());
    tree.set_mount_interaction_limits(outer, Arc::downgrade(&lifetime), 1, 0)
        .unwrap();
    let mut request = OpenPresentation::surface(surface, Layer::new(popup, LayerKind::Popover));
    request.source = PresentationSource::Anchor(opener);
    request.floating = Some(FloatingSpec::new(
        PlacementTarget::Anchor(anchor),
        AnchorPlacement::BottomStart,
    ));
    let opening = tree.open_presentation(request.clone()).unwrap();
    assert_eq!(tree.layer_logical_opener(popup), tree.occupant_id(opener));
    assert_eq!(tree.opening_id(popup), Some(opening));

    restrict(&mut tree, inner, &lifetime);
    assert_eq!(tree.opening_id(popup), None);
    assert!(!tree.layers().contains(popup));
    assert_eq!(tree.check_mount_interaction_limits(outer, 0, 0), Ok(()));
    assert_eq!(
        tree.open_presentation(request),
        Err(TreeError::InvalidLayer)
    );
    tree.open_layer(surface, Layer::new(popup, LayerKind::Popover))
        .unwrap();
}

#[test]
fn explicit_portal_command_requires_the_host_owner_even_when_targeting_the_parent() {
    for owner_changes_after_open in [false, true] {
        let mut tree = UiTree::new();
        let surface = box_at(&mut tree, None, VIEWPORT, false);
        let panel = box_at(&mut tree, Some(surface), LEFT, false);
        let parent = box_at(&mut tree, Some(surface), RIGHT, true);
        let popup = box_at(
            &mut tree,
            Some(panel),
            Rect::new(35.0, 40.0, 40.0, 20.0),
            true,
        );
        let shared = Arc::new(());
        let independent = Arc::new(());
        tree.set_command_scope_owner(surface, Arc::downgrade(&shared));
        if !owner_changes_after_open {
            tree.set_command_scope_owner(parent, Arc::downgrade(&independent));
        }
        let parent_opening = tree
            .open_presentation(OpenPresentation::surface(
                surface,
                Layer::new(parent, LayerKind::Persistent),
            ))
            .unwrap();
        let host = tree
            .capture_portal_host(surface, panel, PortalClip::Panel, PortalModal::Local)
            .unwrap();
        let seat = tree.capture_presentation_seat(SeatId::PRIMARY);
        let mut request =
            OpenPresentation::portal_overlay(host, Layer::new(popup, LayerKind::Popover), seat);
        request.parent_opening = Some(parent_opening);
        let implicit = request.clone();
        let opener = tree
            .capture_command_context(surface, seat.seat(), Some(parent))
            .unwrap();
        assert!(opener.is_valid_in(&tree));
        assert_eq!(opener.target(), parent);
        request.source = PresentationSource::CommandContext(Arc::new(opener));

        if owner_changes_after_open {
            let opening = tree.open_presentation(request).unwrap();
            assert_eq!(tree.opening_id(popup), Some(opening));
            tree.set_command_scope_owner(parent, Arc::downgrade(&independent));
            assert_eq!(tree.opening_id(popup), None);
            assert!(tree.close_layer(popup));
        } else {
            assert_eq!(
                tree.open_presentation(request),
                Err(TreeError::InvalidLayer)
            );
            assert!(!tree.layers().contains(popup));
        }
        let opening = tree.open_presentation(implicit).unwrap();
        assert_eq!(tree.opening_id(popup), Some(opening));
        assert_eq!(tree.layer_logical_opener(popup), tree.occupant_id(parent));
    }
}

#[test]
fn a_late_mount_revokes_backdrop_authority_from_the_wider_scope() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, VIEWPORT, false);
    let mount = box_at(&mut tree, Some(surface), LEFT, false);
    let dialog = box_at(
        &mut tree,
        Some(mount),
        Rect::new(30.0, 30.0, 45.0, 45.0),
        true,
    );
    let layer = modal(dialog).with(|layer| layer.outside_press = OutsidePressPolicy::Sloppy);
    let opening = tree
        .open_presentation(OpenPresentation::surface(surface, layer))
        .unwrap();
    let down = PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, RIGHT_PRESS);
    assert!(tree.dispatch(surface, down, Default::default()).consumed);
    let attempt = tree.drain_dismiss_attempts().next().unwrap();
    assert_eq!(
        (attempt.root, attempt.reason),
        (dialog, DismissReason::Backdrop)
    );
    assert!(tree.is_current_dismiss_attempt(attempt));
    assert!(tree.has_pending_outside_press(dialog));
    let revision = tree.layer_dismissal_revision(dialog);

    let lifetime = Arc::new(());
    restrict(&mut tree, mount, &lifetime);
    assert_eq!(tree.opening_id(dialog), Some(opening));
    assert_eq!(
        tree.scope_tree()
            .presentation_scope(dialog)
            .unwrap()
            .scope_extent,
        ScopeExtent::LocalPanel
    );
    assert_ne!(tree.layer_dismissal_revision(dialog), revision);
    assert!(!tree.is_current_dismiss_attempt(attempt));
    assert!(!tree.has_pending_outside_press(dialog));
    assert!(!tree.resolve_dismiss_attempt(attempt, true));
    let up = PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, RIGHT_PRESS);
    let _ = tree.dispatch(surface, up, Default::default());
    assert!(tree.drain_dismiss_attempts().next().is_none());
    assert_eq!(tree.opening_id(dialog), Some(opening));
    click(&mut tree, surface, LEFT_BACKDROP);
    let fresh = tree.drain_dismiss_attempts().next().unwrap();
    assert_eq!(fresh.root, dialog);
    assert!(tree.resolve_dismiss_attempt(fresh, true));
}

#[test]
fn late_inner_mount_preflights_and_adopts_outer_open_and_exiting_reservations() {
    for exiting in [false, true] {
        let mut tree = UiTree::new();
        let surface = box_at(&mut tree, None, VIEWPORT, false);
        let outer = box_at(&mut tree, Some(surface), LEFT, false);
        let inner = box_at(
            &mut tree,
            Some(outer),
            Rect::new(5.0, 5.0, 80.0, 80.0),
            false,
        );
        let dialog = box_at(
            &mut tree,
            Some(inner),
            Rect::new(10.0, 15.0, 35.0, 40.0),
            true,
        );
        let extra = box_at(
            &mut tree,
            Some(inner),
            Rect::new(46.0, 15.0, 25.0, 25.0),
            true,
        );
        let outer_popup = box_at(
            &mut tree,
            Some(outer),
            Rect::new(0.0, 105.0, 35.0, 25.0),
            true,
        );
        let lifetime = Arc::new(());
        let lease = Arc::downgrade(&lifetime);
        tree.set_mount_interaction_limits(outer, lease.clone(), 1, 0)
            .unwrap();
        tree.open_layer(surface, modal(dialog)).unwrap();
        if exiting {
            tree.set_exit_transition(dialog, true);
            assert!(tree.retire_layer(dialog));
            assert!(tree.is_exiting_snapshot(dialog));
        }
        let opening = tree.opening_id(dialog);
        let scope = tree.scope_tree().presentation_scope(dialog).unwrap();
        assert_eq!(scope.mount_scope, Some(outer));
        assert_eq!(
            tree.set_mount_interaction_limits(inner, lease.clone(), 0, 0),
            Err(TreeError::MountOverlayLimit(0))
        );
        assert_eq!(tree.scope_tree().scope_for(inner, ScopeKind::Mount), None);
        assert_eq!(tree.scope_tree().presentation_scope(dialog), Some(scope));
        assert_eq!(tree.opening_id(dialog), opening);
        assert_eq!(
            tree.check_mount_interaction_limits(outer, 0, 0),
            Err(TreeError::MountOverlayLimit(0))
        );
        assert_eq!(tree.is_exiting_snapshot(dialog), exiting);

        tree.set_mount_interaction_limits(inner, lease, 1, 0)
            .unwrap();
        let adopted = tree.scope_tree().presentation_scope(dialog).unwrap();
        assert_eq!(adopted.mount_scope, Some(inner));
        assert_eq!(
            adopted.logical_parent,
            tree.scope_tree().scope_for(inner, ScopeKind::Mount)
        );
        assert_eq!(adopted.opening_generation, scope.opening_generation);
        assert_eq!(tree.opening_id(dialog), opening);
        assert_eq!(tree.is_exiting_snapshot(dialog), exiting);
        assert_eq!(tree.check_mount_interaction_limits(outer, 0, 0), Ok(()));
        assert_eq!(
            tree.check_mount_interaction_limits(inner, 0, 0),
            Err(TreeError::MountOverlayLimit(0))
        );
        tree.open_layer(surface, Layer::new(outer_popup, LayerKind::Popover))
            .unwrap();
        assert_eq!(
            tree.open_layer(surface, Layer::new(extra, LayerKind::Popover)),
            Err(TreeError::MountOverlayLimit(1))
        );
        assert!(tree.close_layer(dialog));
        tree.open_layer(surface, Layer::new(extra, LayerKind::Popover))
            .unwrap();
        assert_eq!(
            tree.scope_tree()
                .presentation_scope(extra)
                .unwrap()
                .mount_scope,
            Some(inner)
        );
    }
}

#[test]
fn late_mount_adopts_frozen_parent_and_child_without_retiring_their_paint() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, VIEWPORT, false);
    let outer = box_at(&mut tree, Some(surface), LEFT, false);
    let inner = box_at(&mut tree, Some(outer), LEFT, false);
    let parent = box_at(
        &mut tree,
        Some(inner),
        Rect::new(10.0, 10.0, 70.0, 80.0),
        true,
    );
    let child = box_at(
        &mut tree,
        Some(parent),
        Rect::new(30.0, 30.0, 20.0, 20.0),
        true,
    );
    let lifetime = Arc::new(());
    restrict(&mut tree, outer, &lifetime);
    tree.open_layer(surface, Layer::new(parent, LayerKind::Persistent))
        .unwrap();
    tree.open_layer(
        surface,
        Layer::new(child, LayerKind::Persistent).with(|layer| layer.parent_layer = Some(parent)),
    )
    .unwrap();
    assert!(tree.reserve_exit_snapshots(1));
    let exit = tree.begin_exit_snapshot(parent, 1).unwrap();
    assert_eq!(
        tree.set_mount_interaction_limits(inner, Arc::downgrade(&lifetime), 1, 4),
        Err(TreeError::MountOverlayLimit(1))
    );
    tree.set_mount_interaction_limits(inner, Arc::downgrade(&lifetime), 2, 4)
        .unwrap();
    for layer in [parent, child] {
        assert!(tree.layers().contains(layer));
        assert!(tree.is_exiting_snapshot(layer));
        assert_eq!(
            tree.scope_tree()
                .presentation_scope(layer)
                .unwrap()
                .mount_scope,
            Some(inner)
        );
    }
    assert_eq!(tree.check_mount_interaction_limits(outer, 0, 4), Ok(()));
    assert!(tree.cancel_exit_snapshot(exit));
    assert!(tree.opening_id(parent).is_some());
}

#[test]
fn late_mount_follows_mount_ownership_through_detached_tooltip_anchors() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, VIEWPORT, false);
    let outer = box_at(&mut tree, Some(surface), LEFT, false);
    let inner = box_at(&mut tree, Some(outer), LEFT, false);
    let opener = box_at(
        &mut tree,
        Some(inner),
        Rect::new(5.0, 5.0, 20.0, 20.0),
        true,
    );
    let tip = box_at(&mut tree, None, Rect::new(20.0, 20.0, 60.0, 60.0), false);
    let tip_opener = box_at(
        &mut tree,
        Some(tip),
        Rect::new(30.0, 30.0, 20.0, 20.0),
        true,
    );
    let nested = box_at(&mut tree, None, Rect::new(55.0, 55.0, 50.0, 50.0), false);
    let lifetime = Arc::new(());
    restrict(&mut tree, outer, &lifetime);
    for (tip, opener) in [(tip, opener), (nested, tip_opener)] {
        tree.open_layer(
            surface,
            Layer::new(tip, LayerKind::Tooltip).with(|layer| {
                layer.anchor = Some(opener);
                layer.occlude = true;
            }),
        )
        .unwrap();
        assert_eq!(
            tree.scope_tree()
                .presentation_scope(tip)
                .unwrap()
                .mount_scope,
            Some(outer)
        );
    }
    assert_eq!(
        tree.set_mount_interaction_limits(inner, Arc::downgrade(&lifetime), 1, 4),
        Err(TreeError::MountOverlayLimit(1))
    );
    tree.set_mount_interaction_limits(inner, Arc::downgrade(&lifetime), 2, 4)
        .unwrap();
    assert_eq!(tree.check_mount_interaction_limits(outer, 0, 4), Ok(()));
    for tip in [tip, nested] {
        assert!(tree.opening_id(tip).is_some());
        assert_eq!(
            tree.scope_tree()
                .presentation_scope(tip)
                .unwrap()
                .mount_scope,
            Some(inner)
        );
    }
    assert_eq!(
        tree.scope_tree()
            .presentation_scope(tip)
            .unwrap()
            .logical_parent,
        tree.scope_tree().scope_for(inner, ScopeKind::Mount)
    );
}

#[test]
fn late_sibling_mounts_retire_cross_mount_parent_and_opener_links() {
    for child_first in [false, true] {
        let mut tree = UiTree::new();
        let surface = box_at(&mut tree, None, VIEWPORT, false);
        let left = box_at(&mut tree, Some(surface), LEFT, false);
        let right = box_at(&mut tree, Some(surface), RIGHT, false);
        let parent = box_at(
            &mut tree,
            Some(left),
            Rect::new(15.0, 10.0, 75.0, 75.0),
            true,
        );
        let opener = box_at(
            &mut tree,
            Some(parent),
            Rect::new(20.0, 20.0, 25.0, 25.0),
            true,
        );
        let child = box_at(
            &mut tree,
            Some(right),
            Rect::new(130.0, 20.0, 60.0, 65.0),
            true,
        );
        let opener_only = box_at(
            &mut tree,
            Some(right),
            Rect::new(130.0, 90.0, 60.0, 35.0),
            true,
        );
        let parent_layer =
            Layer::new(parent, LayerKind::Menu).with(|layer| layer.managed_dismissal = true);
        let first = tree
            .open_presentation(OpenPresentation::surface(surface, parent_layer))
            .unwrap();
        assert!(tree.set_focus_in(surface, opener));
        let mut request = OpenPresentation::surface(
            surface,
            Layer::new(child, LayerKind::Menu).with(|layer| {
                layer.dismiss_on_blur = true;
                layer.initial_focus = Some(child);
            }),
        );
        request.parent_opening = Some(first);
        request.source = PresentationSource::Anchor(opener);
        let second = tree.open_presentation(request).unwrap();
        let linked = Layer::new(opener_only, LayerKind::Persistent)
            .with(|layer| layer.anchor = Some(opener));
        tree.open_layer(surface, linked).unwrap();
        assert_eq!(tree.layers().open_child_layers(parent), 1);
        assert_eq!(tree.state_attr(parent, "data-nested-open"), Some("true"));
        assert_eq!(tree.focused(), Some(child));
        let _ = tree.dispatch(surface, InputEvent::WindowFocus(false), Default::default());
        assert!(tree.has_pending_dismiss_attempt(parent));

        let lease = Arc::new(());
        for mount in if child_first {
            [right, left]
        } else {
            [left, right]
        } {
            restrict(&mut tree, mount, &lease);
        }
        assert_eq!(tree.opening_id(parent), Some(first));
        assert_eq!(tree.opening_id(child), None);
        assert_eq!(tree.opening_id(opener_only), None);
        assert_eq!(tree.layers().open_child_layers(parent), 0);
        assert_eq!(tree.state_attr(parent, "data-nested-open"), None);
        assert!(!tree.layers().active_descendant_lock(parent));
        assert!(!tree.has_pending_dismiss_attempt(parent));
        assert!(tree.drain_dismiss_attempts().next().is_none());
        let child_scope = tree.scope_tree().presentation_scope(child).unwrap();
        assert!(!child_scope.active);
        assert_eq!(child_scope.logical_opener, None);
        assert_eq!(child_scope.logical_parent, None);
        assert_eq!(tree.focused(), Some(opener));

        let independent = tree
            .open_presentation(OpenPresentation::surface(
                surface,
                Layer::new(child, LayerKind::Menu),
            ))
            .unwrap();
        assert_ne!(independent, second);
        assert_eq!(tree.layer_logical_opener(child), None);
        assert!(tree.close_presentation(first));
        assert_eq!(tree.opening_id(child), Some(independent));
    }
}

#[test]
fn restricted_dismiss_binding_targets_are_validated_on_open_and_update() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, VIEWPORT, false);
    let left = box_at(&mut tree, Some(surface), LEFT, false);
    let right = box_at(&mut tree, Some(surface), RIGHT, false);
    let local = box_at(&mut tree, Some(left), Rect::new(0.0, 0.0, 25.0, 25.0), true);
    let foreign = box_at(
        &mut tree,
        Some(right),
        Rect::new(130.0, 0.0, 25.0, 25.0),
        true,
    );
    let popup = box_at(
        &mut tree,
        Some(left),
        Rect::new(25.0, 25.0, 45.0, 45.0),
        true,
    );
    let lifetime = Arc::new(());
    restrict(&mut tree, left, &lifetime);
    restrict(&mut tree, right, &lifetime);
    let layer = Layer::new(popup, LayerKind::Popover);
    assert_rejected_without_mutation(
        &mut tree,
        surface,
        layer.with(|layer| layer.dismiss_open_target = Some(local)),
    );
    for (owner, path) in [(local, PathId(1)), (foreign, PathId(2))] {
        tree.set_write_bindings(
            owner,
            &[(
                "open".into(),
                WriteBinding {
                    path,
                    commit: CommitPolicy::Change,
                },
            )],
        );
    }
    assert_rejected_without_mutation(
        &mut tree,
        surface,
        layer.with(|layer| layer.dismiss_open_target = Some(foreign)),
    );
    let opening = tree
        .open_presentation(OpenPresentation::surface(
            surface,
            layer.with(|layer| layer.dismiss_open_target = Some(local)),
        ))
        .unwrap();
    assert_eq!(
        tree.update_presentation(
            opening,
            PresentationUpdate {
                dismiss_open_target: Some(Some(foreign)),
                ..Default::default()
            }
        ),
        Err(TreeError::InvalidLayer)
    );
    assert_eq!(tree.opening_id(popup), Some(opening));
    assert_eq!(
        tree.layers()
            .paint_order()
            .find(|layer| layer.root == popup)
            .unwrap()
            .dismiss_open_target,
        Some(local)
    );
}

#[test]
fn an_intermediate_presentation_can_link_an_in_mount_opener_to_its_host_modal() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, VIEWPORT, false);
    let host = box_at(&mut tree, Some(surface), VIEWPORT, true);
    let middle = box_at(&mut tree, Some(host), LEFT, true);
    let mount = box_at(
        &mut tree,
        Some(middle),
        Rect::new(5.0, 5.0, 85.0, 110.0),
        false,
    );
    let opener = box_at(
        &mut tree,
        Some(mount),
        Rect::new(10.0, 10.0, 25.0, 25.0),
        true,
    );
    let nested = box_at(
        &mut tree,
        Some(mount),
        Rect::new(30.0, 40.0, 35.0, 40.0),
        true,
    );
    let lifetime = Arc::new(());
    restrict(&mut tree, mount, &lifetime);
    let host_opening = tree
        .open_presentation(OpenPresentation::surface(surface, modal(host)))
        .unwrap();
    let mut branch = OpenPresentation::surface(surface, Layer::new(middle, LayerKind::Persistent));
    branch.parent_opening = Some(host_opening);
    let middle_opening = tree.open_presentation(branch).unwrap();
    assert!(tree.set_focus_in(surface, opener));
    let mut request = OpenPresentation::surface(surface, modal(nested));
    request.parent_opening = Some(host_opening);
    request.source = PresentationSource::Anchor(opener);
    let opening = tree.open_presentation(request).unwrap();
    assert_eq!(tree.layer_logical_opener(nested), tree.occupant_id(opener));
    assert_eq!(tree.layers().open_child_layers(host), 2);
    assert_eq!(tree.layers().open_child_layers(middle), 0);
    assert_eq!(active_modal(&tree, surface, opener), Some(nested));
    assert!(tree.close_presentation(opening));
    assert_eq!(tree.opening_id(middle), Some(middle_opening));
    assert_eq!(tree.focused(), Some(opener));
}

#[test]
fn a_restricted_surface_opening_cannot_present_on_another_surface() {
    let mut tree = UiTree::new();
    let home = box_at(&mut tree, None, VIEWPORT, false);
    let foreign = box_at(&mut tree, None, VIEWPORT, false);
    let mount = box_at(&mut tree, Some(home), LEFT, false);
    let restricted = box_at(
        &mut tree,
        Some(mount),
        Rect::new(0.0, 0.0, 30.0, 20.0),
        true,
    );
    let trusted = box_at(&mut tree, Some(home), RIGHT, true);
    let lifetime = Arc::new(());
    restrict(&mut tree, mount, &lifetime);
    for (node, allowed) in [(restricted, false), (trusted, true)] {
        let mut request = OpenPresentation::surface(foreign, Layer::new(node, LayerKind::Popover));
        request.floating = Some(FloatingSpec::new(
            PlacementTarget::Point([20.0, 20.0]),
            AnchorPlacement::BottomStart,
        ));
        let result = tree.open_presentation(request);
        if allowed {
            assert_eq!(tree.opening_id(node), Some(result.unwrap()));
            assert_eq!(
                tree.presentation_destination(node),
                Some(PresentationDestination::Surface(foreign))
            );
        } else {
            assert_eq!(result, Err(TreeError::InvalidLayer));
            assert_eq!(tree.opening_id(node), None);
            assert_eq!(tree.check_mount_interaction_limits(mount, 0, 4), Ok(()));
        }
    }
}
