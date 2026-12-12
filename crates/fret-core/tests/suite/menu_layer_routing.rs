use fret_core::behaviors::{DismissReason, Interaction, Layer, LayerKind, Tooltip};
use fret_core::input::PointerPhase;
use fret_core::{
    ActionId, EventKind, FocusMode, InputEvent, InputResponse, KeyCode, KeyStroke, NodeId,
    NodeKind, NodeStyle, PointerButton, PointerId, TreeError, UiAction, UiTree,
};
use fret_render::Rect;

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

fn key(tree: &mut UiTree, surface: NodeId, key: KeyCode) -> InputResponse {
    tree.dispatch(
        surface,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, Default::default()),
            repeat: false,
        },
        Default::default(),
    )
}

#[test]
fn reanchoring_a_menu_preserves_its_logical_opener_and_parent() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0), false);
    let parent = box_at(&mut tree, None, Rect::new(0.0, 0.0, 80.0, 80.0), false);
    let opener = box_at(
        &mut tree,
        Some(parent),
        Rect::new(10.0, 10.0, 30.0, 20.0),
        true,
    );
    let anchor = box_at(
        &mut tree,
        Some(surface),
        Rect::new(150.0, 10.0, 30.0, 20.0),
        true,
    );
    let menu = box_at(&mut tree, None, Rect::new(90.0, 45.0, 80.0, 70.0), true);
    tree.set_click_action(opener, Some(ActionId(1)));
    tree.set_click_action(anchor, Some(ActionId(2)));
    tree.open_layer(surface, Layer::new(parent, LayerKind::Popover))
        .unwrap();
    let mut layer = Layer::new(menu, LayerKind::Menu).with(|layer| {
        layer.anchor = Some(opener);
        layer.toggle_opener = true;
    });
    tree.open_layer(surface, layer).unwrap();
    let generation = tree.layer_open_generation(menu).unwrap();
    let scope = tree.nearest_scope(menu).unwrap();
    let logical_parent = tree.scope_record(scope).unwrap().logical_parent;

    layer.anchor = Some(anchor);
    assert!(tree.update_open_layer(surface, layer).unwrap());
    let layer = tree
        .layers()
        .paint_order()
        .find(|layer| layer.root == menu)
        .unwrap();
    assert_eq!(layer.anchor, Some(anchor));
    assert_eq!(layer.parent_layer, Some(parent));
    assert_eq!(tree.layer_open_generation(menu), Some(generation));
    assert_eq!(
        tree.scope_record(scope).unwrap().logical_parent,
        logical_parent
    );
    assert_eq!(tree.layer_logical_opener(menu), tree.occupant_id(opener));
    assert!(tree.can_interact_in(surface, opener, Interaction::Activate));
    assert!(!tree.can_interact_in(surface, anchor, Interaction::Activate));

    for x in [160.0, 15.0] {
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            let _ = tree.dispatch(
                surface,
                phase.at(PointerId::Mouse, [x, 15.0]),
                Default::default(),
            );
        }
    }
    assert!(
        matches!(tree.pending_actions(), [UiAction::Trigger { source, action: ActionId(1), .. }] if *source == opener)
    );
}

#[test]
fn menu_close_prefers_the_live_invoker_only_when_opted_in() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0), false);
    let before = box_at(
        &mut tree,
        Some(surface),
        Rect::new(0.0, 0.0, 40.0, 20.0),
        true,
    );
    let anchor = box_at(
        &mut tree,
        Some(surface),
        Rect::new(50.0, 0.0, 40.0, 20.0),
        true,
    );
    let menu = box_at(&mut tree, None, Rect::new(50.0, 22.0, 80.0, 60.0), true);

    for (prefer_anchor, anchor_focusable, expected) in [
        (false, true, before),
        (true, true, anchor),
        (true, false, before),
    ] {
        assert!(tree.set_focus_in(surface, before));
        let menu_layer = Layer::new(menu, LayerKind::Menu).with(|layer| {
            layer.anchor = Some(anchor);
            layer.dismiss_on_escape = true;
            layer.prefer_anchor_focus_on_close = prefer_anchor;
        });
        tree.open_layer(surface, menu_layer).unwrap();
        assert_eq!(tree.focused(), Some(menu));
        if !anchor_focusable {
            tree.set_control_focus_mode(anchor, Some(FocusMode::None));
        }

        assert!(key(&mut tree, surface, KeyCode::Escape).consumed);
        let _ = tree.dispatch(
            surface,
            InputEvent::KeyUp {
                stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
            },
            Default::default(),
        );
        assert!(!tree.layers().contains(menu));
        assert_eq!(tree.focused(), Some(expected));
    }
}

#[test]
fn escape_closes_a_hover_tooltip_then_the_deepest_menu_inside_a_modal() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0), false);
    let modal = box_at(&mut tree, None, Rect::new(0.0, 0.0, 200.0, 150.0), false);
    let menu = box_at(&mut tree, None, Rect::new(20.0, 20.0, 80.0, 80.0), false);
    let before = box_at(
        &mut tree,
        Some(menu),
        Rect::new(24.0, 24.0, 60.0, 20.0),
        true,
    );
    let trigger = box_at(
        &mut tree,
        Some(menu),
        Rect::new(24.0, 48.0, 60.0, 20.0),
        true,
    );
    let submenu = box_at(&mut tree, None, Rect::new(100.0, 48.0, 80.0, 70.0), false);
    let item = box_at(
        &mut tree,
        Some(submenu),
        Rect::new(104.0, 52.0, 60.0, 20.0),
        true,
    );
    let tooltip = box_at(&mut tree, None, Rect::new(0.0, 0.0, 40.0, 16.0), false);
    tree.set_tooltip(item, Some(Tooltip::new(tooltip))).unwrap();

    tree.open_layer(
        surface,
        Layer::new(modal, LayerKind::Modal).with(|layer| layer.dismiss_on_escape = true),
    )
    .unwrap();
    tree.open_layer(
        surface,
        Layer::new(menu, LayerKind::Menu).with(|layer| {
            layer.parent_layer = Some(modal);
            layer.initial_focus = Some(before);
            layer.dismiss_on_escape = true;
        }),
    )
    .unwrap();
    assert_eq!(tree.focused(), Some(before));
    tree.open_layer(
        surface,
        Layer::new(submenu, LayerKind::Menu).with(|layer| {
            layer.anchor = Some(trigger);
            layer.parent_layer = Some(menu);
            layer.initial_focus = Some(item);
            layer.dismiss_on_escape = true;
            layer.prefer_anchor_focus_on_close = true;
        }),
    )
    .unwrap();
    assert_eq!(tree.focused(), Some(item));
    let hover = tree.dispatch(
        surface,
        PointerPhase::Move([2.0, 0.0]).at(PointerId::Mouse, [110.0, 60.0]),
        Default::default(),
    );
    assert_eq!(hover.target, Some(item));
    assert!(tree.tick_tooltips(surface, 0.46));
    assert!(tree.layers().contains(tooltip));

    assert!(key(&mut tree, surface, KeyCode::Escape).consumed);
    assert!(!tree.layers().contains(tooltip));
    assert!(tree.layers().contains(submenu));
    assert_eq!(tree.focused(), Some(item));
    assert!(key(&mut tree, surface, KeyCode::Escape).consumed);
    assert!(!tree.layers().contains(submenu));
    assert!(tree.layers().contains(menu));
    assert!(tree.layers().contains(modal));
    assert_eq!(tree.focused(), Some(trigger));
}

#[test]
fn escape_requests_only_the_managed_menu_branch_when_a_tooltip_is_open() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0), false);
    let menu = box_at(&mut tree, None, Rect::new(20.0, 20.0, 80.0, 80.0), true);
    let tooltip = box_at(&mut tree, None, Rect::new(20.0, 102.0, 50.0, 20.0), false);
    for (root, kind, anchor) in [
        (menu, LayerKind::Menu, None),
        (tooltip, LayerKind::Tooltip, Some(menu)),
    ] {
        tree.open_layer(
            surface,
            Layer::new(root, kind).with(|layer| {
                layer.anchor = anchor;
                layer.managed_dismissal = true;
                layer.dismiss_on_escape = true;
            }),
        )
        .unwrap();
    }

    assert!(key(&mut tree, surface, KeyCode::Escape).consumed);
    let attempts: Vec<_> = tree.drain_dismiss_attempts().collect();
    let [attempt] = attempts.as_slice() else {
        panic!("expected one menu dismissal, got {attempts:?}");
    };
    assert_eq!(attempt.root, menu);
    assert_eq!(attempt.reason, DismissReason::Escape);
    assert!(tree.resolve_dismiss_attempt(*attempt, false));
    assert!(tree.layers().contains(tooltip));
    assert!(tree.layers().contains(menu));
    assert_eq!(tree.focused(), Some(menu));

    assert!(key(&mut tree, surface, KeyCode::Escape).consumed);
    let attempts: Vec<_> = tree.drain_dismiss_attempts().collect();
    let [attempt] = attempts.as_slice() else {
        panic!("expected one menu dismissal, got {attempts:?}");
    };
    assert_eq!(attempt.root, menu);
    assert_eq!(attempt.reason, DismissReason::Escape);
    assert!(tree.resolve_dismiss_attempt(*attempt, true));
    assert!(!tree.layers().contains(tooltip));
    assert!(!tree.layers().contains(menu));
}

#[test]
fn window_blur_requests_the_managed_menu_chain_once_and_keeps_its_modal() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0), false);
    let modal = box_at(&mut tree, None, Rect::new(0.0, 0.0, 200.0, 150.0), true);
    let menu = box_at(&mut tree, None, Rect::new(20.0, 20.0, 80.0, 80.0), true);
    let submenu = box_at(&mut tree, None, Rect::new(100.0, 20.0, 80.0, 80.0), true);
    for (root, kind, parent) in [
        (modal, LayerKind::Modal, None),
        (menu, LayerKind::Menu, Some(modal)),
        (submenu, LayerKind::Menu, Some(menu)),
    ] {
        tree.open_layer(
            surface,
            Layer::new(root, kind).with(|layer| {
                layer.parent_layer = parent;
                layer.dismiss_on_blur = true;
                layer.managed_dismissal = true;
            }),
        )
        .unwrap();
    }

    assert!(
        tree.dispatch(surface, InputEvent::WindowFocus(false), Default::default())
            .consumed
    );
    let attempts: Vec<_> = tree.drain_dismiss_attempts().collect();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].root, menu);
    assert_eq!(attempts[0].reason, DismissReason::Blur);
    assert!(tree.layers().contains(submenu));
    assert!(tree.resolve_dismiss_attempt(attempts[0], true));
    assert!(!tree.layers().contains(submenu));
    assert!(!tree.layers().contains(menu));
    assert!(tree.layers().contains(modal));
}

#[test]
fn passive_menu_chain_leaves_tab_escape_and_primary_press_on_the_surface() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0), false);
    let first = box_at(
        &mut tree,
        Some(surface),
        Rect::new(0.0, 0.0, 40.0, 20.0),
        true,
    );
    let second = box_at(
        &mut tree,
        Some(surface),
        Rect::new(50.0, 0.0, 40.0, 20.0),
        true,
    );
    let menu = box_at(&mut tree, None, Rect::new(20.0, 30.0, 80.0, 80.0), true);
    let submenu = box_at(&mut tree, None, Rect::new(100.0, 30.0, 80.0, 80.0), true);
    tree.set_event_actions(second, &[(EventKind::Cancel, ActionId(1))]);
    assert!(tree.set_focus_in(surface, first));

    for (root, parent) in [(menu, None), (submenu, Some(menu))] {
        tree.open_layer(
            surface,
            Layer::new(root, LayerKind::Menu).with(|layer| {
                layer.parent_layer = parent;
                layer.occlude = false;
                layer.managed_dismissal = true;
                layer.dismiss_on_escape = true;
                layer.dismiss_on_backdrop = true;
                layer.block_shortcuts = true;
            }),
        )
        .unwrap();
    }

    assert_eq!(tree.focused(), Some(first));
    assert!(key(&mut tree, surface, KeyCode::Tab).consumed);
    assert_eq!(tree.focused(), Some(second));
    assert!(key(&mut tree, surface, KeyCode::Escape).consumed);
    assert!(
        matches!(tree.pending_actions(), [UiAction::Trigger { action, .. }] if *action == ActionId(1))
    );
    let press = tree.dispatch(
        surface,
        PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, [20.0, 10.0]),
        Default::default(),
    );
    assert_eq!(press.target, Some(first));
    assert_eq!(tree.drain_dismiss_attempts().count(), 0);
    assert!(tree.layers().contains(menu));
    assert!(tree.layers().contains(submenu));
}

#[test]
fn opening_a_sibling_menu_cannot_retire_a_managed_branch() {
    let mut tree = UiTree::new();
    let surface = box_at(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0), false);
    let parent = box_at(&mut tree, None, Rect::new(20.0, 20.0, 80.0, 80.0), true);
    let first = box_at(&mut tree, None, Rect::new(100.0, 20.0, 80.0, 80.0), true);
    let second = box_at(&mut tree, None, Rect::new(100.0, 40.0, 80.0, 80.0), true);
    tree.open_layer(surface, Layer::new(parent, LayerKind::Menu))
        .unwrap();
    tree.open_layer(
        surface,
        Layer::new(first, LayerKind::Menu).with(|layer| {
            layer.parent_layer = Some(parent);
            layer.managed_dismissal = true;
            layer.dismiss_on_escape = true;
        }),
    )
    .unwrap();
    let candidate = Layer::new(second, LayerKind::Menu).with(|layer| {
        layer.parent_layer = Some(parent);
        layer.managed_dismissal = true;
    });

    assert!(key(&mut tree, surface, KeyCode::Escape).consumed);
    let attempt = tree.drain_dismiss_attempts().next().unwrap();
    assert_eq!(attempt.root, first);
    assert!(tree.resolve_dismiss_attempt(attempt, false));
    assert_eq!(
        tree.open_layer(surface, candidate),
        Err(TreeError::InvalidLayer)
    );
    assert!(tree.layers().contains(first));
    assert!(!tree.layers().contains(second));
    assert_eq!(tree.focused(), Some(first));

    assert!(tree.close_layer(first));
    tree.open_layer(surface, candidate).unwrap();
    assert!(tree.layers().contains(second));
}
