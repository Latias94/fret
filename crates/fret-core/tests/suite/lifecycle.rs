use fret_core::behaviors::{Animation, KeyframeTrack, Layer, LayerKind, MotionProperty, Tooltip};
use fret_core::input::{PointerCapture, PointerPhase};
use fret_core::layout::{Display, FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics};
use fret_core::text::TextEditConfig;
use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, InputEvent, NodeId, NodeKind, NodeStyle,
    PathId, PointerButton, PointerId, PseudoState, SeatId, UiAction, UiTree, UiValue, WriteBinding,
};
use fret_render::Rect;

fn editing_layer(tree: &mut UiTree, policy: CommitPolicy) -> (NodeId, NodeId, NodeId, NodeId) {
    editing_overlay(tree, policy, LayerKind::Modal)
}

fn editing_overlay(
    tree: &mut UiTree,
    policy: CommitPolicy,
    kind: LayerKind,
) -> (NodeId, NodeId, NodeId, NodeId) {
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let anchor = tree
        .spawn_child(
            surface,
            NodeKind::Box,
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = tree
        .spawn_child(
            modal,
            NodeKind::Text("a".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    tree.set_text_input(editor, Some(TextEditConfig::default()));
    tree.set_write_bindings(
        editor,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(7),
                commit: policy,
            },
        )],
    );
    assert!(tree.set_focus_in(surface, anchor));
    tree.open_layer(
        surface,
        Layer::new(modal, kind).with(|layer| {
            layer.anchor = Some(anchor);
            layer.initial_focus = Some(editor);
            layer.dismiss_on_blur = true;
            layer.hide_on_close = true;
        }),
    )
    .unwrap();
    if kind == LayerKind::Popover {
        assert!(tree.set_focus_in(surface, editor));
    }
    assert_eq!(tree.focused(), Some(editor));
    assert!(tree.paste_text(surface, "b", ChangeSource::Keyboard));
    assert_eq!(tree.kind(editor), Some(&NodeKind::Text("ab".into())));
    assert!(tree.pending_actions().is_empty());
    (surface, anchor, modal, editor)
}

#[test]
fn semantic_id_rotation_preserves_the_opening_focus_and_uncommitted_edit() {
    use fret_core::semantics::A11yChange;

    let mut tree = UiTree::new();
    let (surface, anchor, modal, editor) = editing_layer(&mut tree, CommitPolicy::Blur);
    let nodes = [anchor, modal, editor];
    let occupants = nodes.map(|node| tree.occupant_id(node).unwrap());
    let semantic_ids = nodes.map(|node| tree.semantics_id(node));
    let opening = tree.layer_open_generation(modal).unwrap();
    let command = tree
        .capture_command_context(surface, SeatId::PRIMARY, Some(editor))
        .unwrap();
    let revision = tree.text_edit(editor).unwrap().doc_revision();
    let mut cursor = tree.subscribe_a11y();
    tree.clear_dirty();

    tree.rotate_semantic_ids(anchor);
    tree.rotate_semantic_ids(modal);

    for (occupant, previous_id) in occupants.into_iter().zip(semantic_ids) {
        assert!(occupant.is_live_in(&tree));
        assert_eq!(tree.node_for_semantics_id(previous_id), None);
        assert_eq!(
            tree.node_for_semantics_id(tree.semantics_id(occupant.node)),
            Some(occupant.node)
        );
    }
    let changes: Vec<_> = cursor.pull(&tree).unwrap().collect();
    for node in nodes {
        assert!(changes.contains(&(node, A11yChange::Full)));
    }
    assert_eq!(tree.layer_open_generation(modal), Some(opening));
    assert_eq!(tree.layer_logical_opener(modal), Some(occupants[0]));
    assert!(command.is_valid_in(&tree));
    assert_eq!(tree.focused(), Some(editor));
    assert!(tree.is_text_editing(editor));
    let edit = tree.text_edit(editor).unwrap();
    assert_eq!(edit.doc_revision(), revision);
    assert_eq!(edit.draft(), "ab");
    assert!(tree.pending_actions().is_empty());
    assert!(!tree.has_dirty_visuals());
}

#[test]
fn closing_a_layer_blurs_its_editor_before_restoring_focus() {
    for window_blur in [false, true] {
        for policy in [CommitPolicy::Blur, CommitPolicy::Enter] {
            let mut tree = UiTree::new();
            let kind = if window_blur {
                LayerKind::Popover
            } else {
                LayerKind::Modal
            };
            let (surface, anchor, modal, editor) = editing_overlay(&mut tree, policy, kind);
            if window_blur {
                assert!(
                    tree.dispatch(surface, InputEvent::WindowFocus(false), Default::default())
                        .consumed
                );
                assert!(!tree.window_has_focus(surface));
            } else {
                assert!(tree.close_layer(modal));
            }
            assert_eq!(tree.focused(), Some(anchor));
            assert!(!tree.layers().contains(modal));
            assert!(!tree.is_text_editing(editor));
            assert!(!tree.pseudo_state(modal).contains(PseudoState::FOCUS_WITHIN));
            if policy == CommitPolicy::Blur {
                assert_eq!(tree.kind(editor), Some(&NodeKind::Text("ab".into())));
                assert!(matches!(
                    tree.pending_actions(),
                    [UiAction::SetPath {
                        source, path: PathId(7), mode: EditMode::Absolute(value),
                        phase: EditPhase::Commit, ..
                    }] if *source == editor && value.as_str() == Some("ab")
                ));
            } else {
                assert_eq!(tree.kind(editor), Some(&NodeKind::Text("a".into())));
                assert!(tree.pending_actions().is_empty());
            }
        }
    }
}

#[test]
fn hiding_a_closed_outer_layer_does_not_cancel_the_nested_layers_blur_commit() {
    let mut tree = UiTree::new();
    let (inner_surface, _, inner_layer, editor) = editing_layer(&mut tree, CommitPolicy::Blur);
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(
        surface,
        Layer::new(inner_surface, LayerKind::Persistent).with(|layer| layer.hide_on_close = true),
    )
    .unwrap();
    assert!(tree.is_text_editing(editor));
    assert_eq!(tree.layer_surface(inner_layer), Some(inner_surface));
    assert!(tree.close_layer(inner_surface));
    assert!(!tree.layers().contains(inner_layer));
    assert!(!tree.is_text_editing(editor));
    assert_eq!(tree.kind(editor), Some(&NodeKind::Text("ab".into())));
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::SetPath {
            source, path: PathId(7), phase: EditPhase::Commit, ..
        }] if *source == editor
    ));
}

#[test]
fn retiring_a_layer_anchor_cancels_even_a_blur_bound_draft() {
    use fret_core::semantics::{SemanticsFlags, SemanticsNode};

    for retire in 0..5 {
        let mut tree = UiTree::new();
        let (_, anchor, modal, editor) = editing_layer(&mut tree, CommitPolicy::Blur);
        match retire {
            0 => tree
                .node_mut(anchor)
                .and_then(|mut node| node.edit_style(|style| style.display = Display::None))
                .unwrap(),
            1 => tree
                .node_mut(anchor)
                .and_then(|mut node| {
                    node.set_semantics(Some(
                        SemanticsNode::default()
                            .with(|semantics| semantics.flags = SemanticsFlags::HIDDEN),
                    ))
                })
                .unwrap(),
            2 => tree.set_pseudo_state(anchor, PseudoState::DISABLED, true),
            3 => assert!(tree.remove_subtree(anchor)),
            _ => assert!(tree.retire_occupant(anchor).is_some()),
        }
        assert!(!tree.layers().contains(modal));
        assert!(!tree.is_text_editing(editor));
        assert!(tree.focused().is_none());
        assert_eq!(tree.kind(editor), Some(&NodeKind::Text("a".into())));
        assert!(tree.pending_actions().is_empty());
    }
}

#[test]
fn window_blur_retires_preedit_but_keeps_the_focused_editor_session() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = tree
        .spawn_child(
            root,
            NodeKind::Text("base".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    tree.set_text_input(editor, Some(TextEditConfig::default()));
    let other = SeatId(1);
    assert!(tree.set_focus_for_seat(root, other, editor));
    assert!(tree.set_focus_in(root, editor));
    assert!(tree.paste_text(root, " draft", ChangeSource::Keyboard));
    assert!(
        tree.dispatch(
            root,
            InputEvent::ImePreedit {
                text: "仮".into(),
                selection_utf16: None
            },
            Default::default()
        )
        .consumed
    );
    assert!(tree.marked_range_utf16(editor).is_some());

    assert!(
        tree.dispatch(root, InputEvent::WindowFocus(false), Default::default())
            .consumed
    );
    assert!(!tree.window_has_focus(root));
    assert_eq!(tree.focused(), Some(editor));
    assert_eq!(tree.focused_for_seat(other), Some(editor));
    assert!(tree.is_text_editing(editor));
    assert_eq!(tree.marked_range_utf16(editor), None);
    assert_eq!(
        tree.kind(editor),
        Some(&NodeKind::Text("base draft".into()))
    );
}

#[test]
fn opening_a_modal_retires_blocked_captures_without_touching_another_surface() {
    let mut tree = UiTree::new();
    let [first, second] = [(); 2].map(|()| tree.spawn(NodeKind::Box, NodeStyle::default()));
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let first_capture = PointerCapture {
        id: PointerId::Mouse,
        target: first,
        button: PointerButton::Primary,
        pointer_lock: true,
        cancel_on_escape: true,
    };
    let second_capture = PointerCapture {
        id: PointerId::Ray(1),
        target: second,
        pointer_lock: false,
        ..first_capture
    };
    assert!(tree.capture_pointer(first_capture));
    assert!(tree.capture_pointer(second_capture));
    assert_eq!(tree.take_pointer_lock_request(), Some(true));

    tree.open_layer(first, Layer::new(modal, LayerKind::Modal))
        .unwrap();
    assert_eq!(tree.focused(), Some(modal));
    assert_eq!(tree.pointer_capture(first_capture.id), None);
    assert_eq!(tree.take_pointer_lock_request(), Some(false));
    assert_eq!(
        tree.pointer_capture(second_capture.id),
        Some(second_capture)
    );
}

#[test]
fn reparent_into_read_only_cancels_an_edit_capture_but_preserves_focus_and_selection() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let readonly = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    tree.set_pseudo_state(readonly, PseudoState::READ_ONLY, true);
    let editor = tree
        .spawn_child(
            surface,
            NodeKind::Text("original".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    tree.set_text_input(editor, Some(TextEditConfig::default()));
    tree.set_text_selectable(editor, true);
    assert!(tree.set_focus_in(surface, editor));
    assert!(tree.paste_text(surface, " draft", ChangeSource::Keyboard));
    let capture = PointerCapture {
        id: PointerId::Mouse,
        target: editor,
        button: PointerButton::Primary,
        pointer_lock: true,
        cancel_on_escape: true,
    };
    let view_capture = PointerCapture {
        id: PointerId::Ray(1),
        pointer_lock: false,
        ..capture
    };
    assert!(tree.capture_edit_pointer(capture));
    assert!(tree.capture_pointer(view_capture));
    assert_eq!(tree.take_pointer_lock_request(), Some(true));
    tree.append_child(readonly, editor).unwrap();
    assert_eq!(tree.pointer_capture(capture.id), None);
    assert_eq!(tree.take_pointer_lock_request(), Some(false));
    assert_eq!(tree.pointer_capture(view_capture.id), Some(view_capture));
    assert_eq!(tree.focused(), Some(editor));
    assert!(!tree.is_text_editing(editor));
    assert!(tree.set_text_selection_utf16(editor, [0, 8]));
    assert_eq!(tree.copy_selection(surface), Some("original"));
    assert!(!tree.paste_text(surface, "ignored", ChangeSource::Keyboard));
}

#[test]
fn reparent_stops_inertia_but_preserves_an_in_progress_touch_scroll() {
    for released in [false, true] {
        check_interrupted_scroll(released, false);
    }
}

#[test]
fn opening_a_modal_stops_held_and_coasting_background_scroll() {
    for released in [false, true] {
        check_interrupted_scroll(released, true);
    }
}

fn check_interrupted_scroll(released: bool, modal: bool) {
    let mut tree = UiTree::new();
    let sized = |height| {
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(height);
            style.flex_shrink = 0.0;
            style.flex_direction = FlexDirection::Column;
        })
    };
    let root = tree.spawn(NodeKind::Box, sized(180.0));
    let scroller = tree
        .spawn_child(
            root,
            NodeKind::Box,
            sized(60.0).with(|style| style.overflow_y = Overflow::Scroll),
        )
        .unwrap();
    let other = tree.spawn_child(root, NodeKind::Box, sized(80.0)).unwrap();
    tree.spawn_child(scroller, NodeKind::Box, sized(240.0))
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 180.0])));

    let touch = PointerId::Touch(1);
    let button = PointerButton::Primary;
    let _ = tree.dispatch(
        root,
        PointerPhase::Down(button).at(touch, [8.0, 50.0]),
        Default::default(),
    );
    for y in [35.0, 20.0] {
        let _ = tree.tick_caret(0.016);
        let _ = tree.dispatch(
            root,
            PointerPhase::Move([0.0, -15.0]).at(touch, [8.0, y]),
            Default::default(),
        );
    }
    if released {
        let _ = tree.dispatch(
            root,
            PointerPhase::Up(button).at(touch, [8.0, 20.0]),
            Default::default(),
        );
    }
    let offset = tree.scroll_offset(scroller);
    assert_eq!(offset, [0.0, 30.0]);
    assert_eq!(tree.has_active_animations(), released);

    if modal {
        let dialog = tree.spawn(NodeKind::Box, sized(100.0));
        tree.open_layer(root, Layer::new(dialog, LayerKind::Modal))
            .unwrap();
        assert!(tree.pointer_capture(touch).is_none());
    } else {
        tree.append_child(other, scroller).unwrap();
    }
    assert!(!tree.has_active_animations());
    assert!(!tree.tick_animations(0.04));
    assert_eq!(tree.scroll_offset(scroller), offset);
    if !released && !modal {
        assert_eq!(tree.pointer_capture(touch).unwrap().target, scroller);
        let _ = tree.dispatch(
            root,
            PointerPhase::Move([0.0, -10.0]).at(touch, [8.0, 10.0]),
            Default::default(),
        );
        assert_eq!(tree.scroll_offset(scroller), [0.0, 40.0]);
    }
}

#[test]
fn hiding_and_restoring_a_target_breaks_its_prior_click_sequence() {
    use fret_core::{ActionId, EventKind};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    tree.node_mut(target)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0))
        .unwrap();
    tree.set_event_actions(
        target,
        &[
            (EventKind::Click, ActionId(1)),
            (EventKind::DoubleClick, ActionId(2)),
        ],
    );
    let click = |tree: &mut UiTree| {
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            let _ = tree.dispatch(
                root,
                phase.at(PointerId::Mouse, [5.0, 5.0]),
                Default::default(),
            );
        }
        tree.drain_actions()
            .filter_map(|action| match action {
                UiAction::Trigger { action, .. } => Some(action),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(click(&mut tree), [ActionId(1)]);
    for display in [Display::None, Display::Flex] {
        tree.node_mut(target)
            .unwrap()
            .edit_style(|style| style.display = display)
            .unwrap();
    }
    assert_eq!(click(&mut tree), [ActionId(1)]);
    assert!(click(&mut tree).contains(&ActionId(2)));
}

#[test]
fn tooltip_dwell_and_blur_are_independent_across_surfaces() {
    let mut tree = UiTree::new();
    let surfaces = [PointerId::Ray(1), PointerId::Ray(2)].map(|pointer| {
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let anchor = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let content = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.node_mut(root)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0)))
            .unwrap();
        tree.node_mut(anchor)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 40.0, 20.0)))
            .unwrap();
        tree.node_mut(content)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 40.0, 20.0)))
            .unwrap();
        tree.set_tooltip(anchor, Some(Tooltip::new(content)))
            .unwrap();
        (root, content, pointer)
    });
    let [
        (first, first_tip, first_ray),
        (second, second_tip, second_ray),
    ] = surfaces;
    let hover = |tree: &mut UiTree, surface, ray| {
        let _ = tree.dispatch(
            surface,
            PointerPhase::Move([0.0; 2]).at(ray, [5.0, 5.0]),
            Default::default(),
        );
    };
    hover(&mut tree, first, first_ray);
    assert!(!tree.has_active_animations());
    assert!(
        tree.surface_wake_demand(first, tree.frame_monotonic_ns())
            .demand
            .deadline_ns()
            .is_some()
    );
    let _ = tree.tick_animations(0.3);
    assert!(!tree.layers().contains(first_tip));

    hover(&mut tree, second, second_ray);
    let _ = tree.tick_animations(0.2);
    assert_eq!(tree.layer_surface(first_tip), Some(first));
    assert!(!tree.layers().contains(second_tip));
    let _ = tree.tick_animations(0.3);
    assert_eq!(tree.layer_surface(first_tip), Some(first));
    assert_eq!(tree.layer_surface(second_tip), Some(second));
    assert!(!tree.has_active_animations());

    let _ = tree.dispatch(second, InputEvent::WindowFocus(false), Default::default());
    assert!(!tree.layers().contains(second_tip));
    assert_eq!(tree.layer_surface(first_tip), Some(first));

    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        let _ = tree.dispatch(first, phase.at(first_ray, [5.0, 5.0]), Default::default());
    }
    assert!(!tree.tick_tooltips(first, 1.0));
    assert!(!tree.layers().contains(first_tip));
    let _ = tree.dispatch(
        first,
        InputEvent::PointerLeave { id: first_ray },
        Default::default(),
    );
    hover(&mut tree, first, first_ray);
    assert!(tree.tick_tooltips(first, 0.5));
    assert_eq!(tree.layer_surface(first_tip), Some(first));

    let _ = tree.dispatch(
        first,
        InputEvent::PointerLeave { id: first_ray },
        Default::default(),
    );
    assert!(!tree.layers().contains(first_tip));
}

#[test]
fn completing_a_one_shot_releases_its_player_without_resetting_the_final_sample() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    let animation = Animation {
        fill: fret_core::behaviors::AnimationFill::Forwards,
        tracks: vec![
            KeyframeTrack::new(
                MotionProperty::Opacity,
                vec![(0.0, UiValue::F64(0.0)), (1.0, UiValue::F64(1.0))],
            )
            .unwrap(),
        ],
        ..Animation::default()
    };
    tree.set_animation(node, Some(animation.clone()));
    assert!(tree.tick_animations(0.5));
    tree.set_animation(node, Some(animation.clone()));
    assert_eq!(tree.style(node).unwrap().opacity, 0.5);
    assert!(tree.tick_animations(0.5));
    assert!(!tree.has_active_animations());
    assert_eq!(tree.style(node).unwrap().opacity, 1.0);
    assert!(!tree.tick_animations(1.0));
    tree.set_animation(node, Some(animation));
    assert_eq!(tree.style(node).unwrap().opacity, 0.0);
    assert!(tree.has_active_animations());
}
