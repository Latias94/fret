use fret_core::behaviors::{FocusScope, Layer, LayerKind};
use fret_core::input::{ControlKeys, KeyBinding, KeyChord};
use fret_core::layout::{FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics};
use fret_core::semantics::{SemanticsActions, SemanticsFlags};
use fret_core::{
    ActionId, ActiveInputDevice, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, NodeId,
    NodeKind, NodeStyle, PointerButton, PointerId, SeatId, UiAction, UiTree,
};
use fret_render::Rect;

fn node(tree: &mut UiTree, parent: Option<NodeId>, focusable: bool) -> NodeId {
    let id = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::from(focusable)),
    );
    if let Some(parent) = parent {
        tree.append_child(parent, id).unwrap();
    }
    id
}

fn key(tree: &mut UiTree, root: NodeId, key: KeyCode, modifiers: Modifiers) -> bool {
    tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, modifiers),
            repeat: false,
        },
        Default::default(),
    )
    .consumed
}

#[test]
fn control_ctrl_vertical_claim_is_opt_in_and_does_not_interrupt_ime() {
    let mut tree = UiTree::new();
    let root = node(&mut tree, None, false);
    let editor = tree
        .spawn_child(
            root,
            NodeKind::Text("editor".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    tree.set_text_input(editor, Some(Default::default()));
    assert!(tree.set_focus_in(root, editor));
    tree.set_text_editing(editor, true);
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    let arrow = KeyCode::Arrow(NavDirection::Up);
    tree.set_control_keys(editor, ControlKeys::VERTICAL | ControlKeys::EDITING);
    key(&mut tree, root, arrow.clone(), ctrl);
    assert_eq!(tree.input_control_key(), None);

    tree.set_control_keys(
        editor,
        ControlKeys::VERTICAL | ControlKeys::EDITING | ControlKeys::CTRL_VERTICAL,
    );
    for direction in [NavDirection::Up, NavDirection::Down] {
        assert!(key(&mut tree, root, KeyCode::Arrow(direction), ctrl));
        assert_eq!(tree.input_control_key(), Some(editor));
    }
    for (code, modifiers) in [
        (KeyCode::Arrow(NavDirection::Left), ctrl),
        (KeyCode::PageUp, ctrl),
        (
            arrow.clone(),
            Modifiers {
                shift: true,
                ..ctrl
            },
        ),
        (arrow.clone(), Modifiers { alt: true, ..ctrl }),
        (arrow.clone(), Modifiers { meta: true, ..ctrl }),
        (
            arrow.clone(),
            Modifiers {
                meta: true,
                ..Default::default()
            },
        ),
    ] {
        key(&mut tree, root, code, modifiers);
        assert_eq!(tree.input_control_key(), None);
    }
    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "編".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    let marked = tree.marked_range_utf16(editor);
    assert!(marked.is_some());
    assert!(key(&mut tree, root, arrow, ctrl));
    assert_eq!(tree.input_control_key(), None);
    assert_eq!(tree.marked_range_utf16(editor), marked);
}

#[test]
fn retired_focus_scope_is_not_reinstalled_by_a_nav_trap_on_the_same_slot() {
    use fret_core::{ScopeKind, behaviors::NavTrap};

    let mut tree = UiTree::new();
    let surface = node(&mut tree, None, false);
    let row = node(&mut tree, Some(surface), false);
    let item = node(&mut tree, Some(row), true);
    tree.set_focus_scope(
        row,
        Some(FocusScope {
            trap: true,
            trap_pointer: true,
            roving: true,
            tab_order: vec![item],
            ..Default::default()
        }),
    );
    assert!(tree.set_focus_in(surface, item));
    let scope_id = |tree: &UiTree| tree.scope_tree().scope_for(row, ScopeKind::FocusScope);
    let old_scope = scope_id(&tree).unwrap();
    assert!(tree.scope_record(old_scope).unwrap().policy.wheel);

    let next_epoch = tree.retire_occupant(row).unwrap();
    assert!(tree.scope_record(old_scope).is_none());
    assert_eq!(tree.navigation_scope(item), surface);
    tree.set_nav_trap(row, NavTrap::VERTICAL);
    let nav_scope = scope_id(&tree).unwrap();
    let record = tree.scope_record(nav_scope).unwrap();
    assert_ne!(nav_scope, old_scope);
    assert_eq!(record.occupant, next_epoch);
    assert_eq!(record.policy.dir_nav, NavTrap::VERTICAL);
    assert!(!record.policy.traps_tab);
    assert!(!record.policy.pointer);
    assert!(!record.policy.wheel);
    assert_eq!(tree.navigation_scope(item), surface);

    tree.set_focus_scope(
        row,
        Some(FocusScope {
            trap: true,
            ..Default::default()
        }),
    );
    assert_eq!(scope_id(&tree), Some(nav_scope));
    assert_eq!(tree.navigation_scope(item), row);
    assert!(tree.scope_record(nav_scope).unwrap().policy.traps_tab);
}

#[test]
fn pointer_focus_is_visible_on_text_editors_but_not_buttons() {
    use fret_core::{PseudoState, input::PointerPhase, text::TextEditConfig};

    let mut tree = UiTree::new();
    let root = node(&mut tree, None, false);
    let button = node(&mut tree, Some(root), true);
    let editors = [false, true].map(|multiline| {
        let editor = tree.spawn(
            NodeKind::Text("edit me".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        );
        tree.append_child(root, editor).unwrap();
        let mut config = TextEditConfig::default();
        config.multiline = multiline;
        tree.set_text_input(editor, Some(config));
        editor
    });
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 150.0, 50.0))
        .unwrap();
    for (index, id) in [editors[0], editors[1], button].into_iter().enumerate() {
        let x = 50.0 * index as f32;
        tree.node_mut(id)
            .unwrap()
            .set_bounds(Rect::new(x, 0.0, 45.0, 40.0))
            .unwrap();
        let point = [x + 10.0, 10.0];
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            let _ = tree.dispatch(root, phase.at(PointerId::Mouse, point), Default::default());
        }
        assert_eq!(tree.focused(), Some(id));
        assert_eq!(tree.focus_visible(), id != button);
        assert_eq!(
            tree.pseudo_state(id).contains(PseudoState::FOCUS_VISIBLE),
            id != button
        );
    }
}

#[test]
fn programmatic_focus_uses_seat_modality_and_passive_mouse_motion_keeps_the_ring() {
    use fret_core::{PseudoState, input::PointerPhase};

    let mut tree = UiTree::new();
    let root = node(&mut tree, None, false);
    let editor = tree
        .spawn_child(
            root,
            NodeKind::Text("editor".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    let button = node(&mut tree, Some(root), true);
    tree.set_text_input(editor, Some(Default::default()));
    for (id, bounds) in [
        (root, Rect::new(0.0, 0.0, 100.0, 40.0)),
        (editor, Rect::new(0.0, 0.0, 50.0, 40.0)),
        (button, Rect::new(50.0, 0.0, 50.0, 40.0)),
    ] {
        tree.node_mut(id).unwrap().set_bounds(bounds).unwrap();
    }
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        let _ = tree.dispatch(
            root,
            phase.at(PointerId::Mouse, [10.0, 10.0]),
            Default::default(),
        );
    }
    assert_eq!(tree.focused(), Some(editor));
    assert!(tree.focus_visible());
    assert!(tree.set_focus_in(root, button));
    assert!(!tree.focus_visible());
    assert!(
        !tree
            .pseudo_state(button)
            .contains(PseudoState::FOCUS_VISIBLE)
    );
    assert!(key(
        &mut tree,
        root,
        KeyCode::Tab,
        Modifiers {
            shift: true,
            ..Default::default()
        }
    ));
    assert_eq!(tree.focused(), Some(editor));
    assert!(tree.set_focus_in(root, button));
    assert!(tree.focus_visible());
    let _ = tree.dispatch(
        root,
        PointerPhase::Move([15.0, 0.0]).at(PointerId::Mouse, [25.0, 10.0]),
        Default::default(),
    );
    assert_eq!(tree.active_input_device(), ActiveInputDevice::Mouse);
    assert_eq!(tree.focused(), Some(button));
    assert!(
        tree.pseudo_state(button)
            .contains(PseudoState::FOCUS_VISIBLE)
    );
}

#[test]
fn contents_cannot_take_native_focus_but_its_child_remains_focusable() {
    use fret_core::{FocusMode, layout::Display};

    let mut tree = UiTree::new();
    let root = node(&mut tree, None, false);
    let wrapper = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.display = Display::Contents;
            }),
        )
        .unwrap();
    let child = node(&mut tree, Some(wrapper), true);
    tree.set_control_focus_mode(wrapper, Some(FocusMode::All));
    assert!(!tree.eligibility(wrapper).is_focus_eligible());
    assert!(!tree.set_focus_in(root, wrapper));
    assert!(!tree.set_accessibility_focus(root, wrapper));
    assert!(tree.tab_focus(root, false));
    assert_eq!(tree.focused(), Some(child));
    assert!(tree.set_focus_in(root, child));
    for display in [Display::Flex, Display::Contents] {
        tree.node_mut(wrapper)
            .unwrap()
            .edit_style(|style| style.display = display)
            .unwrap();
        if display == Display::Flex {
            assert!(tree.set_focus_in(root, wrapper));
        } else {
            assert_ne!(tree.focused(), Some(wrapper));
        }
    }
}

#[test]
fn keep_prior_preserves_text_focus_and_preedit_while_pointer_activation_runs() {
    use fret_core::{FocusMode, FocusOnPointer, input::PointerPhase};

    let mut tree = UiTree::new();
    let root = node(&mut tree, None, false);
    let editor = tree.spawn(
        NodeKind::Text("draft".into()),
        NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
    );
    tree.append_child(root, editor).unwrap();
    tree.set_text_input(editor, Some(Default::default()));
    let tool = node(&mut tree, Some(root), true);
    let icon = node(&mut tree, Some(tool), false);
    for (id, bounds) in [
        (root, Rect::new(0.0, 0.0, 140.0, 40.0)),
        (editor, Rect::new(0.0, 0.0, 70.0, 40.0)),
        (tool, Rect::new(80.0, 0.0, 60.0, 40.0)),
        (icon, Rect::new(90.0, 0.0, 20.0, 20.0)),
    ] {
        tree.node_mut(id).unwrap().set_bounds(bounds).unwrap();
    }
    assert!(tree.set_focus_in(root, editor));
    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "test".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    let marked = tree.marked_range_utf16(editor);
    assert!(marked.is_some());
    tree.set_focus_on_pointer(tool, FocusOnPointer::KeepPrior);
    tree.set_click_action(tool, Some(ActionId(45)));
    let click = |tree: &mut UiTree| {
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            let response = tree.dispatch(
                root,
                phase.at(PointerId::Mouse, [100.0, 10.0]),
                Default::default(),
            );
            assert_eq!(response.target, Some(icon));
        }
    };
    click(&mut tree);
    assert_eq!(tree.focused(), Some(editor));
    assert_eq!(tree.marked_range_utf16(editor), marked);
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::Trigger {
            action: ActionId(45),
            ..
        }]
    ));

    assert!(tree.set_focus_in(root, tool));
    assert_eq!(tree.focused(), Some(tool));
    assert!(tree.set_focus_in(root, editor));
    tree.set_focus_on_pointer(tool, FocusOnPointer::Default);
    click(&mut tree);
    assert_eq!(tree.focused(), Some(tool));
}

#[test]
fn routing_trace_reports_pointer_filters_clips_modal_focus_and_ime_ownership() {
    use fret_core::{
        ClipPath, DispatchOptions, RoutingEvent, RoutingOutcome, RoutingReason, input::PointerPhase,
    };

    let mut tree = UiTree::new();
    let root = node(&mut tree, None, false);
    let underlay = node(&mut tree, Some(root), true);
    let front = node(&mut tree, Some(root), true);
    for id in [root, underlay, front] {
        tree.node_mut(id)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, 80.0, 40.0))
            .unwrap();
    }
    tree.enable_routing_trace(true);
    let probe = PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [30.0, 15.0]);
    let _ = tree.dispatch(
        root,
        probe.clone(),
        DispatchOptions {
            hit_filter: Some(&|id, _| id != front),
            ..Default::default()
        },
    );
    let trace = tree.take_routing_trace().unwrap();
    let entry = &trace.entries()[0];
    assert_eq!(entry.event, RoutingEvent::Pointer);
    assert_eq!(entry.hit_target, Some(underlay));
    assert_eq!(entry.final_target, Some(underlay));
    assert_eq!(entry.blocked_by, None);
    assert_eq!(
        entry.skipped_hits,
        [fret_core::SkippedHit {
            node: front,
            reason: RoutingReason::PointerFilter
        }]
    );

    let clip = ClipPath::polygon(&[
        [Length::Px(0.0), Length::Px(0.0)],
        [Length::Px(10.0), Length::Px(0.0)],
        [Length::Px(0.0), Length::Px(10.0)],
    ])
    .unwrap();
    tree.node_mut(front)
        .unwrap()
        .edit_style(|style| style.clip_path = Some(clip))
        .unwrap();
    let _ = tree.dispatch(root, probe, Default::default());
    let trace = tree.take_routing_trace().unwrap();
    assert_eq!(trace.entries()[0].blocked_by, None);
    assert_eq!(
        trace.entries()[0].skipped_hits,
        [fret_core::SkippedHit {
            node: front,
            reason: RoutingReason::Clip
        }]
    );

    let editor = tree.spawn(
        NodeKind::Text("editor".into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(front, editor).unwrap();
    tree.set_text_input(editor, Some(Default::default()));
    tree.open_layer(root, Layer::new(front, LayerKind::Modal))
        .unwrap();
    assert!(tree.set_focus_in(root, editor));
    let _ = tree.take_routing_trace();
    assert!(!tree.set_focus_in(root, underlay));
    let trace = tree.take_routing_trace().unwrap();
    let record = trace
        .entries()
        .iter()
        .find(|record| matches!(record.event, RoutingEvent::Focus(_)))
        .unwrap();
    assert_eq!(record.hit_target, Some(underlay));
    assert_eq!(record.final_target, Some(editor));
    assert_eq!(record.outcome, RoutingOutcome::Blocked);
    assert_eq!(record.reason, RoutingReason::ModalTrap);
    assert_eq!(record.blocked_by, Some(front));

    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "編".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    assert!(key(&mut tree, root, KeyCode::Enter, Modifiers::default()));
    let trace = tree.take_routing_trace().unwrap();
    let [record] = trace.entries() else {
        panic!("expected one key route");
    };
    assert_eq!(record.event, RoutingEvent::Key);
    assert_eq!(record.hit_target, Some(editor));
    assert_eq!(record.final_target, Some(editor));
    assert_eq!(record.reason, RoutingReason::ImePreedit);
    assert_eq!(record.blocked_by, Some(editor));
}

#[test]
fn handled_clicks_do_not_attribute_skipped_hit_candidates_as_blockers() {
    use fret_core::{
        ClipPath, EventKind, PointerFilter, RoutingEvent, RoutingOutcome, RoutingReason,
        input::PointerPhase,
    };

    let mut tree = UiTree::new();
    let root = node(&mut tree, None, false);
    let parent = node(&mut tree, Some(root), false);
    let button = node(&mut tree, Some(parent), false);
    let sibling = node(&mut tree, Some(root), false);
    for id in [root, parent, button, sibling] {
        tree.node_mut(id)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, 80.0, 40.0))
            .unwrap();
    }
    tree.node_mut(parent)
        .unwrap()
        .edit_style(|style| style.pointer_filter = PointerFilter::IgnoreSelf)
        .unwrap();
    tree.node_mut(sibling)
        .unwrap()
        .edit_style(|style| {
            style.clip_path = ClipPath::polygon(&[
                [Length::Px(0.0), Length::Px(0.0)],
                [Length::Px(10.0), Length::Px(0.0)],
                [Length::Px(0.0), Length::Px(10.0)],
            ]);
        })
        .unwrap();
    tree.set_event_actions(button, &[(EventKind::PointerUp, ActionId(1))]);
    tree.set_click_action(button, Some(ActionId(2)));
    tree.enable_routing_trace(true);
    let mut send = |phase: PointerPhase| {
        tree.dispatch(
            root,
            phase.at(PointerId::Mouse, [30.0, 15.0]),
            Default::default(),
        )
    };
    send(PointerPhase::Down(PointerButton::Primary));
    assert!(send(PointerPhase::Up(PointerButton::Primary)).consumed);
    let trace = tree.take_routing_trace().unwrap();
    let route = trace
        .entries()
        .iter()
        .rfind(|route| route.event == RoutingEvent::Pointer)
        .unwrap();
    assert_eq!(route.outcome, RoutingOutcome::Handled);
    assert_eq!(route.final_target, Some(button));
    assert_eq!(route.blocked_by, None);
    assert_eq!(
        route.skipped_hits,
        [
            fret_core::SkippedHit {
                node: sibling,
                reason: RoutingReason::Clip
            },
            fret_core::SkippedHit {
                node: parent,
                reason: RoutingReason::PointerFilter
            },
        ]
    );
}

#[test]
fn roving_scope_uses_one_tab_stop_and_remembers_the_last_interacted_member() {
    let mut tree = UiTree::new();
    let root = node(&mut tree, None, false);
    let before = node(&mut tree, Some(root), true);
    let group = node(&mut tree, Some(root), false);
    let a = node(&mut tree, Some(group), true);
    let b = node(&mut tree, Some(group), true);
    let after = node(&mut tree, Some(root), true);
    tree.set_focus_scope(
        group,
        Some(FocusScope {
            roving: true,
            tab_order: vec![a, b],
            last_focused: Some(b),
            ..Default::default()
        }),
    );
    assert!(tree.set_focus_in(root, before));
    assert!(key(&mut tree, root, KeyCode::Tab, Modifiers::default()));
    assert_eq!(tree.focused(), Some(b));
    assert!(key(&mut tree, root, KeyCode::Tab, Modifiers::default()));
    assert_eq!(tree.focused(), Some(after));
    assert!(tree.set_focus_in(root, a));
    assert!(key(&mut tree, root, KeyCode::Tab, Modifiers::default()));
    assert_eq!(tree.focused(), Some(after));

    let back = Modifiers {
        shift: true,
        ..Default::default()
    };
    assert!(key(&mut tree, root, KeyCode::Tab, back));
    assert_eq!(tree.focused(), Some(a));
    assert!(key(&mut tree, root, KeyCode::Tab, back));
    assert_eq!(tree.focused(), Some(before));
    tree.node_mut(a)
        .and_then(|mut node| node.edit_style(|s| s.display = fret_core::layout::Display::None))
        .unwrap();
    assert!(key(&mut tree, root, KeyCode::Tab, Modifiers::default()));
    assert_eq!(tree.focused(), Some(b));
}

#[test]
fn tab_leaves_a_roving_scope_from_an_unlisted_descendant_in_both_directions() {
    for ranks in [[None; 3], [Some(1), Some(2), Some(3)]] {
        let mut tree = UiTree::new();
        let root = node(&mut tree, None, false);
        let before = node(&mut tree, Some(root), true);
        let group = node(&mut tree, Some(root), false);
        let member = node(&mut tree, Some(group), true);
        let auxiliary = node(&mut tree, Some(group), false);
        let non_member = node(&mut tree, Some(auxiliary), true);
        let after = node(&mut tree, Some(root), true);
        for (id, tab_index) in [before, group, after].into_iter().zip(ranks) {
            tree.node_mut(id)
                .and_then(|mut node| node.edit_style(|style| style.tab_index = tab_index))
                .unwrap();
        }
        tree.set_focus_scope(
            group,
            Some(FocusScope {
                roving: true,
                tab_order: vec![member],
                ..Default::default()
            }),
        );

        for enabled in [true, false] {
            tree.set_pseudo_state(member, fret_core::PseudoState::DISABLED, !enabled);
            for (shift, expected) in [(false, after), (true, before)] {
                assert!(tree.set_focus_in(root, non_member));
                assert!(key(
                    &mut tree,
                    root,
                    KeyCode::Tab,
                    Modifiers {
                        shift,
                        ..Default::default()
                    }
                ));
                assert_eq!(tree.focused(), Some(expected));
            }
        }
    }
}

#[test]
fn control_key_claim_respects_focused_path_keymaps_and_text_editing() {
    let mut tree = UiTree::new();
    let root = node(&mut tree, None, false);
    let group = node(&mut tree, Some(root), false);
    let row = node(&mut tree, Some(group), true);
    let field = tree.spawn(
        NodeKind::Text("one two".into()),
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    );
    tree.append_child(group, field).unwrap();
    tree.set_text_input(field, Some(Default::default()));
    tree.set_control_keys(
        group,
        ControlKeys::VERTICAL | ControlKeys::TYPEAHEAD | ControlKeys::ALT_DOWN,
    );
    assert!(tree.set_focus_in(root, row));
    assert!(tree.wants_keyboard(root));
    let other = node(&mut tree, None, true);
    assert!(!tree.wants_keyboard(other));
    let down = KeyCode::Arrow(NavDirection::Down);
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    assert!(key(&mut tree, root, down.clone(), alt));
    assert_eq!(tree.input_control_key(), Some(group));
    let gamepad = InputEvent::Navigate {
        direction: NavDirection::Down,
        device: ActiveInputDevice::Gamepad,
        seat: SeatId::PRIMARY,
    };
    assert!(tree.dispatch(root, gamepad, Default::default()).consumed);
    assert_eq!(tree.input_control_key(), Some(group));
    assert_eq!(tree.focused(), Some(row));

    tree.keymap_mut().bind(KeyBinding {
        when: None,
        args: None,
        chord: KeyChord::single(KeyStroke::logical(down.clone(), Modifiers::default())),
        context: None,
        action: ActionId(9),
        layer: 0,
        allow_in_text_input: false,
        repeat: true,
        route: Default::default(),
    });
    assert!(key(&mut tree, root, down, Modifiers::default()));
    assert_eq!(tree.input_control_key(), None);
    assert!(
        matches!(tree.pending_actions(), [UiAction::Trigger { action: ActionId(9), source, .. }] if *source == row)
    );
    assert!(tree.set_focus_in(root, field));
    let response = tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Character("o".into()), Modifiers::default()),
            repeat: false,
        },
        Default::default(),
    );
    assert!(response.accepts_text);
    assert_eq!(tree.input_control_key(), None);
}

#[test]
fn keyboard_scroll_pages_and_moves_to_axis_edges() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| {
            s.width = Length::Px(100.0);
            s.height = Length::Px(100.0);
            s.flex_direction = FlexDirection::Column;
            s.overflow_x = Overflow::Scroll;
            s.overflow_y = Overflow::Scroll;
            s.focus_mode = fret_core::FocusMode::All;
        }),
    );
    let content = node(&mut tree, Some(root), false);
    tree.node_mut(content)
        .and_then(|mut node| {
            node.edit_style(|s| {
                s.width = Length::Px(300.0);
                s.height = Length::Px(400.0);
                s.flex_shrink = 0.0;
            })
        })
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 100.0])));
    assert!(tree.set_focus_in(root, root));
    for (code, y) in [
        (KeyCode::PageDown, 100.0),
        (KeyCode::End, 300.0),
        (KeyCode::PageUp, 200.0),
        (KeyCode::Home, 0.0),
    ] {
        assert!(key(&mut tree, root, code, Modifiers::default()));
        assert_eq!(tree.scroll_offset(root), [0.0, y]);
    }
    let horizontal = Modifiers {
        shift: true,
        ..Default::default()
    };
    assert!(key(&mut tree, root, KeyCode::PageDown, horizontal));
    assert_eq!(tree.scroll_offset(root), [100.0, 0.0]);
    assert!(key(&mut tree, root, KeyCode::End, horizontal));
    assert_eq!(tree.scroll_offset(root), [200.0, 0.0]);
}

#[test]
fn modal_focus_and_escape_and_backdrop_are_independent() {
    for (escape, backdrop) in [(false, true), (true, false), (false, false), (true, true)] {
        let mut tree = UiTree::new();
        let root = node(&mut tree, None, false);
        let trigger = node(&mut tree, Some(root), true);
        let dialog = node(&mut tree, None, false);
        let first = node(&mut tree, Some(dialog), true);
        let initial = node(&mut tree, Some(dialog), true);
        tree.node_mut(root)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 150.0, 150.0)))
            .unwrap();
        tree.node_mut(dialog)
            .and_then(|mut node| node.set_bounds(Rect::new(30.0, 30.0, 90.0, 90.0)))
            .unwrap();
        tree.node_mut(first)
            .and_then(|mut node| node.set_bounds(Rect::new(32.0, 40.0, 80.0, 20.0)))
            .unwrap();
        tree.node_mut(initial)
            .and_then(|mut node| node.set_bounds(Rect::new(32.0, 65.0, 80.0, 20.0)))
            .unwrap();
        let layer = Layer::new(dialog, LayerKind::Modal).with(|layer| {
            layer.dismiss_on_escape = escape;
            layer.dismiss_on_backdrop = backdrop;
            layer.initial_focus = Some(initial);
        });
        assert!(tree.set_focus_in(root, trigger));
        tree.open_layer(root, layer).unwrap();
        assert_eq!(tree.focused(), Some(initial));
        assert!(key(&mut tree, root, KeyCode::Escape, Modifiers::default()));
        let attempt = tree.drain_dismiss_attempts().next();
        assert_eq!(attempt.is_some(), escape);
        if let Some(attempt) = attempt {
            assert!(tree.resolve_dismiss_attempt(attempt, true));
        }
        assert_eq!(tree.layers().contains(dialog), !escape);
        if escape {
            assert_eq!(tree.focused(), Some(trigger));
            tree.open_layer(root, layer).unwrap();
        }
        let response = tree.dispatch(
            root,
            InputEvent::PointerDown {
                id: PointerId::Mouse,
                button: PointerButton::Primary,
                point: [5.0, 5.0],
            },
            Default::default(),
        );
        assert!(response.consumed);
        assert!(tree.drain_dismiss_attempts().next().is_none());
        assert!(
            tree.dispatch(
                root,
                InputEvent::PointerUp {
                    id: PointerId::Mouse,
                    button: PointerButton::Primary,
                    point: [5.0, 5.0],
                },
                Default::default()
            )
            .consumed
        );
        let attempt = tree.drain_dismiss_attempts().next();
        assert_eq!(attempt.is_some(), backdrop);
        if let Some(attempt) = attempt {
            assert!(tree.resolve_dismiss_attempt(attempt, true));
        }
        assert_eq!(tree.layers().contains(dialog), !backdrop);
        if backdrop {
            assert_eq!(tree.focused(), Some(trigger));
        }
    }
}

#[test]
fn empty_modal_has_a_focusable_container_even_with_a_stale_autofocus_target() {
    let mut tree = UiTree::new();
    let root = node(&mut tree, None, false);
    let trigger = node(&mut tree, Some(root), true);
    let dialog = node(&mut tree, None, false);
    assert!(tree.set_focus_in(root, trigger));
    tree.open_layer(
        root,
        Layer::new(dialog, LayerKind::Modal).with(|layer| {
            layer.initial_focus = Some(trigger);
        }),
    )
    .unwrap();
    assert_eq!(tree.focused(), Some(dialog));
    let semantics = tree.semantic_node(dialog).unwrap();
    assert!(
        semantics
            .flags
            .contains(SemanticsFlags::FOCUSABLE | SemanticsFlags::MODAL)
    );
    assert!(semantics.actions.contains(SemanticsActions::FOCUS));
    for shift in [false, true] {
        tree.clear_focus_for_seat(SeatId::PRIMARY);
        assert_eq!(tree.focused(), None);
        assert!(key(
            &mut tree,
            root,
            KeyCode::Tab,
            Modifiers {
                shift,
                ..Default::default()
            }
        ));
        assert_eq!(tree.focused(), Some(dialog));
    }
    let child = node(&mut tree, Some(dialog), true);
    for _ in 0..2 {
        assert!(key(&mut tree, root, KeyCode::Tab, Modifiers::default()));
        assert_eq!(tree.focused(), Some(child));
    }
    assert!(tree.close_layer(dialog));
    assert_eq!(tree.focused(), Some(trigger));
}
