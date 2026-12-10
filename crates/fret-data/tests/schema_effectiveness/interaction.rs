use fret_core::{
    ActiveInputDevice, DragEffect, FocusMode, InputEvent, NavDirection, PointerButton, PointerId,
    SeatId, UiAction,
    behaviors::{
        FocusScope, Layer, LayerKind, NavNeighbors, NavTarget, NavTrap, Placement, PlacementSize,
        PlacementTarget,
    },
    input::{
        DragKindId, DragPayload, DragPreview, DragPreviewContent, DropTarget, DropZone, DropZones,
        PointerPhase,
    },
    text::TextEditConfig,
};
use fret_render::Color;

use super::super::Fixture;

fn navigate(direction: NavDirection) -> InputEvent {
    InputEvent::Navigate {
        direction,
        device: ActiveInputDevice::Gamepad,
        seat: SeatId::PRIMARY,
    }
}

#[test]
fn focus_scope_routes_to_editor_traps_pointer_and_restores_opener() {
    let mut scene = Fixture::new(
        r#"@fret(1)
export component Main() {
    col {
        text &opener("Open", w: 50px, h: 20px, hit: .opaque)
        row &scope(w: 160px, h: 30px) {
            text &clear("Clear", w: 60px, h: 20px, hit: .opaque)
            text &field("Draft", w: 70px, h: 20px, hit: .opaque)
        }
    }
}
"#,
    );
    let root = scene.root();
    let opener = scene.node("opener");
    let scope = scene.node("scope");
    let clear = scene.node("clear");
    let field = scene.node("field");
    for node in [opener, scope, clear, field] {
        scene
            .tree
            .node_mut(node)
            .unwrap()
            .edit_style(|style| style.focus_mode = FocusMode::All)
            .unwrap();
    }
    scene
        .tree
        .set_text_input(field, Some(TextEditConfig::default()));
    scene.tree.set_text_clear_target(clear, Some(field));
    scene.tree.set_focus_scope(
        scope,
        Some(FocusScope {
            trap: true,
            trap_pointer: true,
            remember_last: true,
            return_focus: Some(opener),
            ..Default::default()
        }),
    );
    scene
        .tree
        .set_forward_focus(scope, Some(NavTarget::Node(field)));
    scene.layout();
    assert_eq!(scene.tree.navigation_scope(field), scope);
    assert_eq!(scene.tree.hit_test(root, [5.0, 5.0]), Some(opener));
    assert!(scene.tree.set_focus_in(root, scope));
    assert_eq!(scene.tree.focused(), Some(field));
    assert_ne!(scene.tree.hit_test(root, [5.0, 5.0]), Some(opener));
    assert_eq!(scene.tree.text_edit(field).unwrap().draft(), "Draft");
    assert!(scene.tree.set_focus_in(root, clear));
    assert!(
        scene
            .dispatch(InputEvent::Confirm {
                device: ActiveInputDevice::Gamepad,
                seat: SeatId::PRIMARY
            })
            .consumed
    );
    assert_eq!(scene.tree.focused(), Some(field));
    assert_eq!(scene.tree.text_edit(field).unwrap().draft(), "");
    scene.tree.set_focus_scope(scope, None);
    assert_eq!(scene.tree.focused(), Some(opener));
}

#[test]
fn retained_navigation_respects_explicit_neighbors_and_axis_trap() {
    let mut scene = Fixture::new(
        r#"@fret(1)
export component Main() {
    col(gap: 20px) {
        row(gap: 20px) {
            frame &scope { frame &origin(size: 20px) }
            frame &right(size: 20px)
        }
        row(gap: 20px) {
            frame &below(size: 20px)
            frame &peer(size: 20px)
        }
    }
}
"#,
    );
    let root = scene.root();
    let origin = scene.node("origin");
    let scope = scene.node("scope");
    let below = scene.node("below");
    let peer = scene.node("peer");
    for node in [origin, below, peer, scene.node("right")] {
        scene
            .tree
            .node_mut(node)
            .unwrap()
            .edit_style(|style| style.focus_mode = FocusMode::All)
            .unwrap();
    }
    scene
        .tree
        .set_focus_scope(scope, Some(FocusScope::default()));
    scene.tree.set_nav_trap(scope, NavTrap::HORIZONTAL);
    scene.layout();
    assert!(scene.tree.set_focus_in(root, origin));
    assert!(scene.dispatch(navigate(NavDirection::Right)).consumed);
    assert_eq!(scene.tree.focused(), Some(origin));
    assert!(scene.dispatch(navigate(NavDirection::Down)).consumed);
    assert_eq!(scene.tree.focused(), Some(below));

    scene.tree.set_nav_neighbors(
        below,
        Some(NavNeighbors {
            down_right: NavTarget::Node(peer),
            ..Default::default()
        }),
    );
    assert!(scene.dispatch(navigate(NavDirection::DownRight)).consumed);
    assert_eq!(scene.tree.focused(), Some(peer));
}

#[test]
fn portal_keeps_lexical_parent_and_uses_anchor_geometry() {
    let mut scene = Fixture::new(
        r#"@fret(1)
export component Main() {
    stack &surface(w: 180px, h: 110px) @portal_host(space: .local, clip: .panel, modal: .local) {
        col &owner(w: 100px, gap: 5px) {
            frame &anchor(w: 50px, h: 20px)
            frame &popup(w: 30px, h: 10px) @portal(to: &surface) @anchor_to(&anchor, placement: .bottom_end, collision: .flip_shift)
            frame &after(w: 30px, h: 10px)
        }
    }
}
"#,
    );
    scene.layout();
    let popup = scene.node("popup");
    assert_eq!(scene.tree.parent(popup), Some(scene.node("owner")));
    assert_eq!(
        scene.tree.portal_host(popup).unwrap().panel(),
        scene.node("surface")
    );
    let anchor = scene.tree.bounds(scene.node("anchor")).unwrap();
    let placed = scene.tree.layer_placement(popup).unwrap().bounds;
    let after = scene.tree.bounds(scene.node("after")).unwrap();
    assert_eq!(placed.y, anchor.y + anchor.height);
    assert_eq!(placed.x + placed.width, anchor.x + anchor.width);
    assert_eq!(after.y - placed.y, 5.0);
}

#[test]
fn retained_popover_placement_and_modal_scrim_use_layer_policy() {
    let mut scene = Fixture::new(
        r#"@fret(1)
export component Main() {
    col {
        frame &anchor(w: 50px, h: 20px)
        frame &popover(w: 30px, h: 14px)
        frame &modal(w: 60px, h: 24px)
    }
}
"#,
    );
    let root = scene.root();
    let anchor = scene.node("anchor");
    let popover = scene.node("popover");
    let modal = scene.node("modal");
    scene
        .tree
        .open_layer(
            root,
            Layer::new(popover, LayerKind::Popover).with(|layer| {
                layer.anchor = Some(anchor);
                layer.placement = Some(Placement::default());
                layer.placement_size = PlacementSize::MATCH_ANCHOR_WIDTH;
                layer.hide_when_detached = true;
                layer.dismiss_on_wheel = true;
            }),
        )
        .unwrap();
    scene
        .tree
        .open_layer(
            root,
            Layer::new(modal, LayerKind::Modal).with(|layer| {
                layer.placement = Some(Placement::default());
                layer.placement_target = Some(PlacementTarget::ViewportTop(7.0));
                layer.scrim_color = Color::from_srgb8(128, 64, 32, 255);
                layer.block_shortcuts = true;
            }),
        )
        .unwrap();
    scene.layout();
    let [below, top]: [_; 2] = scene
        .tree
        .surface_layers(root)
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert_eq!(
        (below.kind, below.anchor, below.dismiss_on_wheel),
        (LayerKind::Popover, Some(anchor), true)
    );
    assert_eq!(scene.tree.bounds(popover).unwrap().width, 50.0);
    assert_eq!(
        (top.kind, top.placement_target, top.block_shortcuts),
        (
            LayerKind::Modal,
            Some(PlacementTarget::ViewportTop(7.0)),
            true
        )
    );
    assert!(scene.draw().commands().iter().any(
        |cmd| matches!(cmd, fret_render::DrawCmd::SdfQuad { fill, .. } if *fill == top.scrim_color)
    ));
    assert!(scene.tree.close_layer(modal));
    assert_eq!(
        scene.tree.surface_layers(root).next().unwrap().root,
        popover
    );
}

#[test]
fn retained_drag_routes_accepted_drop_and_cancels_a_rejected_session() {
    let mut scene = Fixture::new(
        r#"@fret(1)
export component Main() {
    col &source(w: 160px, h: 80px, hit: .opaque) {
        row {
            frame &ghost(w: 22px, h: 16px)
            frame(w: 38px, h: 16px)
            frame &target(w: 100px, h: 80px, hit: .opaque)
        }
    }
}
"#,
    );
    let source = scene.node("source");
    let target = scene.node("target");
    let ghost = scene.node("ghost");
    let kind = DragKindId(17);
    scene.tree.set_drag_source(
        source,
        Some(DragPayload {
            kind,
            handles: [51].into_iter().collect(),
            effect: DragEffect::Copy,
            text: None,
        }),
    );
    assert!(scene.tree.set_drag_preview(
        source,
        Some(DragPreview {
            content: DragPreviewContent::Subtree(ghost),
            offset: [8.0, 8.0],
        })
    ));
    let target_for = |kind| DropTarget {
        accepts: [kind].into_iter().collect(),
        zones: DropZones::VerticalInset,
        allow_ui_descendant: true,
    };
    scene.tree.set_drop_target(target, Some(target_for(kind)));
    scene.layout();
    let start = |scene: &mut Fixture| {
        let _ = scene
            .dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, [5.0, 5.0]));
        let _ = scene.dispatch(PointerPhase::Move([65.0, 35.0]).at(PointerId::Mouse, [70.0, 40.0]));
    };
    start(&mut scene);
    let payload = scene.tree.drag_session().unwrap().payload();
    assert_eq!(
        (payload.kind, payload.handles.as_slice(), payload.effect),
        (kind, &[51][..], DragEffect::Copy)
    );
    assert_eq!(scene.tree.drag_over(), Some((target, DropZone::Inside)));
    assert_eq!(
        scene.tree.surface_layers(scene.root()).next().unwrap().kind,
        LayerKind::Persistent
    );
    let _ =
        scene.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, [70.0, 70.0]));
    let actions: Vec<_> = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect();
    assert!(actions.iter().any(|action| matches!(action, UiAction::DragDrop { target: to, zone: DropZone::After, .. } if *to == target)), "{actions:?}");
    assert!(
        actions.iter().any(
            |action| matches!(action, UiAction::DragEnd { source: from, .. } if *from == source)
        )
    );

    scene
        .tree
        .set_drop_target(target, Some(target_for(DragKindId(99))));
    start(&mut scene);
    assert!(scene.tree.drag_session().is_some());
    assert!(scene.tree.drag_over().is_none());
    let _ = scene.dispatch(InputEvent::WindowFocus(false));
    assert!(scene.tree.drag_session().is_none());
    let actions: Vec<_> = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect();
    assert!(actions.iter().any(
        |action| matches!(action, UiAction::DragCancel { source: from, .. } if *from == source)
    ));
    assert!(
        !actions
            .iter()
            .any(|action| matches!(action, UiAction::DragDrop { .. }))
    );
}
