#![forbid(unsafe_code)]

use std::sync::Arc;

use fret_core::behaviors::{DismissReason, Layer, LayerKind, PortalClip, PortalModal};
use fret_core::input::PointerPhase;
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{
    ActionId, CommandDescriptor, FocusMode, InputEvent, InputResponse, KeyBinding, KeyChord,
    KeyCode, KeyStroke, NodeId, NodeKind, NodeStyle, PointerButton, PointerId, ScopeExtent,
    ScopeKind, SeatId, TreeError, UiAction, UiTree,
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
fn inferred_parent_skips_an_exiting_presentation() {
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
    }
}
