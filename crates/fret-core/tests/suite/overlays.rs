use fret_core::EventKind;
use fret_core::behaviors::{
    Animation, DismissReason, Layer, LayerKind, Placement, PlacementAdjustments as Fit,
    PlacementAlign, PlacementSide, PlacementSize, PlacementTarget, Tooltip, compute_placement,
};
use fret_core::input::PointerPhase;
use fret_core::layout::{
    ArrowLayout, FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics,
};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::{TextEditConfig, TextLayoutCache};
use fret_core::{
    ActionId, CommitPolicy, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, Modifiers, NodeId,
    NodeKind, NodeStyle, PathId, PointerButton, PointerId, PseudoState, SeatId, Transform2d,
    UiAction, UiTree, WakeDemand, WriteBinding,
};
use fret_render::{Color, DrawCmd, DrawList, Rect};

const MOUSE: PointerId = PointerId::Mouse;
const PRIMARY: PointerButton = PointerButton::Primary;

fn layer(root: NodeId, kind: LayerKind) -> Layer {
    Layer::new(root, kind)
}

fn boxed(tree: &mut UiTree, parent: Option<NodeId>, rect: Rect) -> NodeId {
    let id = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.node_mut(id)
        .and_then(|mut node| node.set_bounds(rect))
        .unwrap();
    if let Some(parent) = parent {
        tree.append_child(parent, id).unwrap();
    }
    id
}

fn send(
    tree: &mut UiTree,
    root: NodeId,
    phase: PointerPhase,
    point: [f32; 2],
) -> fret_core::InputResponse {
    tree.dispatch(root, phase.at(MOUSE, point), Default::default())
}

fn actions(tree: &mut UiTree) -> Vec<ActionId> {
    tree.drain_actions()
        .map(|action| match action {
            UiAction::Trigger { action, .. } => action,
            other => panic!("unexpected action {other:?}"),
        })
        .collect()
}

#[test]
fn popover_autofocus_tabs_locally_and_restores_its_opener() {
    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0));
    let opener = boxed(&mut tree, Some(root), Rect::new(0.0, 0.0, 40.0, 24.0));
    let outside = boxed(&mut tree, Some(root), Rect::new(50.0, 0.0, 40.0, 24.0));
    let popover = boxed(&mut tree, Some(root), Rect::new(0.0, 24.0, 100.0, 80.0));
    let first = boxed(&mut tree, Some(popover), Rect::new(0.0, 24.0, 40.0, 24.0));
    let second = boxed(&mut tree, Some(popover), Rect::new(0.0, 48.0, 40.0, 24.0));
    tree.node_mut(popover)
        .unwrap()
        .edit_style(|style| style.focus_mode = fret_core::FocusMode::None)
        .unwrap();
    let popover = layer(popover, LayerKind::Popover).with(|layer| {
        layer.anchor = Some(opener);
        layer.dismiss_on_escape = true;
    });
    assert!(tree.set_focus_in(root, opener));
    tree.open_layer(root, popover).unwrap();
    assert_eq!(tree.focused(), Some(opener));
    assert!(tree.close_layer(popover.root));

    tree.node_mut(first)
        .unwrap()
        .edit_style(|style| style.autofocus = true)
        .unwrap();
    tree.open_layer(root, popover).unwrap();
    assert_eq!(tree.focused(), Some(first));
    let key = |tree: &mut UiTree, key| {
        assert!(
            tree.dispatch(
                root,
                InputEvent::KeyDown {
                    stroke: KeyStroke::logical(key, Modifiers::default()),
                    repeat: false,
                },
                Default::default()
            )
            .consumed
        );
    };
    key(&mut tree, KeyCode::Tab);
    assert_eq!(tree.focused(), Some(second));
    key(&mut tree, KeyCode::Escape);
    assert_eq!(tree.focused(), Some(opener));

    tree.open_layer(root, popover).unwrap();
    key(&mut tree, KeyCode::Tab);
    key(&mut tree, KeyCode::Tab);
    assert_eq!(tree.focused(), Some(outside));
}

fn assert_layer_text_settlement(kind: LayerKind, commit: CommitPolicy, phase: EditPhase) {
    for animated in [false, true] {
        let mut tree = UiTree::new();
        let surface = boxed(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0));
        let opener = boxed(&mut tree, Some(surface), Rect::new(0.0, 0.0, 40.0, 24.0));
        let popup = boxed(&mut tree, Some(surface), Rect::new(0.0, 32.0, 100.0, 80.0));
        let editor = boxed(&mut tree, Some(popup), Rect::new(0.0, 32.0, 100.0, 24.0));
        tree.node_mut(editor)
            .unwrap()
            .set_kind(NodeKind::Text("saved".into()))
            .unwrap();
        tree.set_text_input(editor, Some(TextEditConfig::default()));
        let path = PathId(7);
        tree.set_write_bindings(editor, &[("value".into(), WriteBinding { path, commit })]);
        let overlay = layer(popup, kind).with(|layer| {
            layer.anchor = Some(opener);
            layer.initial_focus = Some(editor);
            layer.dismiss_on_backdrop = true;
            layer.managed_dismissal = kind == LayerKind::Modal;
        });
        if animated {
            tree.set_exit_animation(popup, Some(std::sync::Arc::new(Animation::default())));
        }
        assert!(tree.set_focus_in(surface, opener));
        tree.open_layer(surface, overlay).unwrap();
        assert_eq!(tree.focused(), Some(editor));
        assert!(tree.set_text_selection_utf16(editor, [5, 5]));
        assert!(
            tree.dispatch(
                surface,
                InputEvent::TextCommit("+draft".into()),
                Default::default()
            )
            .consumed
        );
        assert_eq!(tree.text_edit(editor).unwrap().draft(), "saved+draft");

        let draft_actions: Vec<_> = tree.drain_actions().collect();
        let session = match draft_actions.as_slice() {
            [] if commit == CommitPolicy::Blur => None,
            [
                UiAction::SetPath {
                    phase: EditPhase::Begin,
                    tx,
                    ..
                },
                UiAction::SetPath {
                    phase: EditPhase::Live,
                    ..
                },
            ] if commit == CommitPolicy::Session => Some(*tx),
            other => panic!("unexpected draft actions {other:?}"),
        };
        if kind == LayerKind::Modal {
            for phase in [PointerPhase::Down(PRIMARY), PointerPhase::Up(PRIMARY)] {
                send(&mut tree, surface, phase, [150.0, 100.0]);
            }
            let attempt = tree.drain_dismiss_attempts().next().unwrap();
            assert_eq!(attempt.reason, DismissReason::Backdrop);
            assert!(tree.is_text_editing(editor));
            assert!(tree.resolve_dismiss_attempt(attempt, true));
        } else {
            assert!(tree.retire_layer(popup));
        }
        let value = if phase == EditPhase::Commit {
            "saved+draft"
        } else {
            "saved"
        };
        assert_eq!(
            tree.text_edit(editor).unwrap().draft(),
            value,
            "{kind:?}, animated={animated}"
        );
        assert!(!tree.is_text_editing(editor));
        assert_eq!(tree.focused(), Some(opener));
        assert!(tree.layer_open_generation(popup).is_none());
        assert_eq!(tree.layer_surface(popup), animated.then_some(surface));
        let settlement: Vec<_> = tree.drain_actions().collect();
        assert!(
            matches!(settlement.as_slice(),
                [UiAction::SetPath { source, path: bound, tx, phase: actual, mode: EditMode::Absolute(value_out), .. }]
                if *source == editor && *bound == path && *actual == phase && value_out.as_str() == Some(value)
                    && session.is_none_or(|session| *tx == session)
            ),
            "{kind:?}, animated={animated}: {settlement:?}"
        );

        if animated {
            assert!(tree.retire_layer(popup));
        }
        let _ = tree.tick_animations(1.1);
        assert!(tree.pending_actions().is_empty());
        assert_eq!(tree.layer_surface(popup), None);
        assert_eq!(tree.text_edit(editor).unwrap().draft(), value);
    }
}

#[test]
fn popover_close_commits_blur_binding_once_with_or_without_exit_motion() {
    assert_layer_text_settlement(LayerKind::Popover, CommitPolicy::Blur, EditPhase::Commit);
}

#[test]
fn accepted_modal_dismissal_cancels_text_once_with_or_without_exit_motion() {
    assert_layer_text_settlement(LayerKind::Modal, CommitPolicy::Session, EditPhase::Cancel);
}

#[test]
fn modal_scrim_owns_wheel_and_press_with_a_popover_above_two_dialogs() {
    use fret_core::input::CueSpec;
    use fret_core::{CueId, CueTrigger, HapticKind, Ray3, WorldPointerRouter, WorldPointerTarget};

    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0));
    let background = boxed(&mut tree, Some(root), Rect::new(0.0, 0.0, 240.0, 26.0));
    tree.set_event_actions(
        background,
        &[
            (EventKind::Click, ActionId(1)),
            (EventKind::Wheel, ActionId(2)),
        ],
    );
    tree.set_focus(Some(background));
    let lower = boxed(&mut tree, None, Rect::new(32.0, 32.0, 170.0, 120.0));
    let restore = boxed(&mut tree, Some(lower), Rect::new(45.0, 45.0, 40.0, 22.0));
    let lower_scrim = Color::from_srgb8(0, 0, 0, 64);
    tree.open_layer(
        root,
        layer(lower, LayerKind::Modal).with(|layer| {
            layer.initial_focus = Some(restore);
            layer.scrim_color = lower_scrim;
            layer.backdrop_blur = 3.0;
        }),
    )
    .unwrap();
    assert_eq!(tree.focused(), Some(restore));

    let upper = boxed(&mut tree, None, Rect::new(90.0, 65.0, 110.0, 80.0));
    let edit = boxed(&mut tree, Some(upper), Rect::new(100.0, 80.0, 86.0, 22.0));
    tree.node_mut(edit)
        .unwrap()
        .set_kind(NodeKind::Text("Saved".into()))
        .unwrap();
    tree.set_text_input(edit, Some(TextEditConfig::default()));
    tree.set_event_actions(upper, &[(EventKind::Dismiss, ActionId(3))]);
    tree.set_exit_animation(upper, Some(std::sync::Arc::new(Animation::default())));
    let upper_scrim = Color::from_srgb8(12, 20, 50, 150);
    tree.open_layer(
        root,
        layer(upper, LayerKind::Modal).with(|layer| {
            layer.initial_focus = Some(edit);
            layer.scrim_color = upper_scrim;
            layer.backdrop_blur = 7.0;
            layer.dismiss_on_backdrop = true;
        }),
    )
    .unwrap();
    assert_eq!(tree.focused(), Some(edit));
    assert!(
        tree.dispatch(
            root,
            InputEvent::TextCommit("draft".into()),
            Default::default()
        )
        .consumed
    );
    let draft = tree.text_edit(edit).unwrap().draft().to_owned();
    assert!(draft.contains("draft"));
    let popover = boxed(&mut tree, None, Rect::new(0.0, 0.0, 40.0, 32.0));
    tree.open_layer(
        root,
        layer(popover, LayerKind::Popover).with(|layer| layer.dismiss_on_backdrop = true),
    )
    .unwrap();
    tree.set_cue_capacity(16);
    tree.set_cue(
        restore,
        CueTrigger::Focus,
        Some(CueSpec {
            cue: CueId("returned".into()),
            haptic: HapticKind::None,
            param: None,
        }),
    );

    let mut router = WorldPointerRouter::<u8>::new(MOUSE, 3);
    let mut camera_events = 0;
    let mut route = |tree: &mut UiTree, phase, point| {
        let ray = Ray3 {
            origin: [0.0; 3],
            dir: [0.0, 0.0, -1.0],
        };
        assert_eq!(
            router.route(
                phase,
                point,
                ray,
                None,
                &[],
                |destination, event| match destination {
                    WorldPointerTarget::Hud =>
                        tree.dispatch_surface_pointer(root, event, Default::default())
                            .consumed,
                    WorldPointerTarget::Scene => {
                        camera_events +=
                            usize::from(!matches!(event, InputEvent::PointerLeave { .. }));
                        true
                    }
                    WorldPointerTarget::Panel(_) => unreachable!(),
                }
            ),
            Some(WorldPointerTarget::Hud)
        );
    };
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let mut draw = DrawList::new();
    let mut scrim = |tree: &UiTree| {
        extract_draw_list(tree, root, &mut text, &mut cache, 1.0, &mut draw);
        let backdrops = draw
            .commands()
            .iter()
            .filter_map(|command| match command {
                DrawCmd::BackdropBlur { bounds, radius, .. } => Some((*bounds, *radius)),
                _ => None,
            })
            .collect::<Vec<_>>();
        let dim = draw
            .commands()
            .iter()
            .filter_map(|command| match command {
                DrawCmd::SdfQuad { bounds, fill, .. }
                    if *bounds == Rect::new(0.0, 0.0, 240.0, 180.0) =>
                {
                    Some(*fill)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        (backdrops, dim)
    };
    let viewport = Rect::new(0.0, 0.0, 240.0, 180.0);
    assert_eq!(scrim(&tree), (vec![(viewport, 7.0)], vec![upper_scrim]));

    let wheel = PointerPhase::Wheel([0.0, 80.0], Modifiers::default());
    for phase in [PointerPhase::Down(PRIMARY), PointerPhase::Up(PRIMARY)] {
        route(&mut tree, phase, [58.0, 12.0]);
    }
    assert!(!tree.layers().contains(popover));
    assert!(tree.layers().contains(upper));
    assert!(tree.drain_dismiss_attempts().next().is_none());
    for accept in [false, true] {
        route(&mut tree, wheel, [12.0, 12.0]);
        route(&mut tree, wheel, [58.0, 12.0]);
        assert_eq!(tree.drain_dismiss_attempts().count(), 0);
        route(&mut tree, PointerPhase::Down(PRIMARY), [58.0, 12.0]);
        assert!(tree.drain_dismiss_attempts().next().is_none());
        route(&mut tree, PointerPhase::Move([1.0, 0.0]), [59.0, 12.0]);
        route(&mut tree, PointerPhase::Up(PRIMARY), [59.0, 12.0]);
        let [attempt] = tree.drain_dismiss_attempts().collect::<Vec<_>>()[..] else {
            panic!("expected one dismiss attempt");
        };
        assert_eq!(
            (attempt.root, attempt.surface, attempt.reason),
            (upper, root, DismissReason::Backdrop)
        );
        assert_eq!(tree.focused(), Some(edit));
        assert_eq!(tree.text_edit(edit).unwrap().draft(), draft);
        assert_eq!(scrim(&tree), (vec![(viewport, 7.0)], vec![upper_scrim]));
        assert!(tree.pending_actions().is_empty());
        assert!(tree.resolve_dismiss_attempt(attempt, accept));
        assert!(!tree.resolve_dismiss_attempt(attempt, true));
        if accept {
            assert!(tree.pseudo_state(upper).contains(PseudoState::EXITING));
            assert_eq!(tree.focused(), Some(restore));
            assert_eq!(scrim(&tree), (vec![(viewport, 7.0)], vec![upper_scrim]));
            assert_eq!(actions(&mut tree), [ActionId(3)]);
        } else {
            assert_eq!(tree.focused(), Some(edit));
            assert_eq!(tree.text_edit(edit).unwrap().draft(), draft);
            assert!(tree.pending_actions().is_empty());
        }
    }
    assert_eq!(camera_events, 0);
    let _ = tree.tick_animations(1.1);
    assert!(!tree.layers().contains(upper));
    assert_eq!(scrim(&tree), (vec![(viewport, 3.0)], vec![lower_scrim]));
    assert_eq!(tree.focused(), Some(restore));
    assert_eq!(
        tree.drain_cues()
            .filter(|cue| cue.source == restore && cue.trigger == CueTrigger::Focus)
            .count(),
        1
    );
}

#[test]
fn native_targets_use_the_presenting_viewport_and_defer_entrance() {
    use fret_core::{ChangeSource, layout::RootSizing};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let layout = |tree: &mut UiTree| {
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([300.0, 200.0]))
                .for_root(root, RootSizing::Surface),
        )
    };
    for (index, (target, anchor_point, expected)) in [
        (
            PlacementTarget::ViewportCenter,
            [150.0, 100.0],
            Rect::new(110.0, 80.0, 80.0, 40.0),
        ),
        (
            PlacementTarget::ViewportTop(24.0),
            [150.0, 24.0],
            Rect::new(110.0, 24.0, 80.0, 40.0),
        ),
        (
            PlacementTarget::Point([133.0, 138.0]),
            [133.0, 138.0],
            Rect::new(133.0, 138.0, 80.0, 40.0),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let popup = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(80.0);
                style.height = Length::Px(40.0);
            }),
        );
        tree.set_event_actions(
            popup,
            &[(EventKind::AnimationStart, ActionId(index as u32 + 1))],
        );
        tree.defer_animation(
            popup,
            Animation::default(),
            ChangeSource::Programmatic,
            SeatId::PRIMARY,
        );
        tree.open_layer(
            root,
            layer(popup, LayerKind::Popover).with(|layer| layer.placement_target = Some(target)),
        )
        .unwrap();
        let _ = tree.tick_animations(0.25);
        assert!(tree.pending_actions().is_empty());
        assert_eq!(tree.layer_placement(popup), None);
        layout(&mut tree);
        assert_eq!(tree.visual_bounds(popup), Some(expected));
        let placed = tree.layer_placement(popup).unwrap();
        assert_eq!(
            (
                placed.surface,
                placed.target,
                placed.anchor_point,
                placed.bounds
            ),
            (root, target, anchor_point, expected)
        );
        assert_eq!(actions(&mut tree), [ActionId(index as u32 + 1)]);
        assert!(tree.close_layer(popup));
    }
    for target in [
        PlacementTarget::ViewportTop(f32::INFINITY),
        PlacementTarget::Point([f32::NAN, 42.0]),
    ] {
        let popup = tree.spawn(NodeKind::Box, NodeStyle::default());
        assert!(matches!(
            tree.open_layer(
                root,
                layer(popup, LayerKind::Popover)
                    .with(|layer| layer.placement_target = Some(target)),
            ),
            Err(fret_core::TreeError::InvalidLayer)
        ));
        assert!(!tree.layers().contains(popup));
    }
}

#[test]
fn context_points_follow_the_mouse_and_the_visible_keyboard_and_semantic_edge() {
    use fret_core::{ChangeSource, layout::Display, semantics::SemanticsActions};

    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0));
    let clip = boxed(&mut tree, Some(root), Rect::new(20.0, 30.0, 90.0, 60.0));
    tree.node_mut(clip)
        .unwrap()
        .edit_style(|style| {
            style.display = Display::Flex;
            style.clip_children = true;
        })
        .unwrap();
    let opener = boxed(&mut tree, Some(clip), Rect::new(10.0, 70.0, 50.0, 40.0));
    tree.set_event_actions(opener, &[(EventKind::ContextMenu, ActionId(11))]);
    tree.set_focus(Some(opener));
    let mouse = [42.0, 78.0];
    let keyboard_edge = [20.0, 90.0];
    let check = |tree: &mut UiTree, source_kind, expected| {
        let emitted = tree.drain_actions().collect::<Vec<_>>();
        assert!(
            matches!(emitted.as_slice(), [UiAction::Trigger {
            source, surface, action: ActionId(11), source_kind: actual, point: Some(point), ..
        }] if (*source, *surface, *actual, *point) == (opener, tree.surface_origin(root), source_kind, expected)),
            "{emitted:?}"
        );
    };
    let secondary = PointerButton::Secondary;
    assert!(send(&mut tree, root, PointerPhase::Down(secondary), mouse).consumed);
    let _ = send(&mut tree, root, PointerPhase::Up(secondary), mouse);
    check(&mut tree, ChangeSource::Mouse, mouse);
    assert!(
        tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(
                    KeyCode::Function(10),
                    Modifiers {
                        shift: true,
                        ..Default::default()
                    }
                ),
                repeat: false,
            },
            Default::default()
        )
        .consumed
    );
    check(&mut tree, ChangeSource::Keyboard, keyboard_edge);
    assert!(tree.run_semantic_navigation(root, opener, SemanticsActions::SHOW_CONTEXT_MENU, None));
    check(&mut tree, ChangeSource::Programmatic, keyboard_edge);
    assert_eq!(tree.context_menu_point(root, opener), Some(keyboard_edge));
    let other = boxed(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0));
    tree.append_child(other, clip).unwrap();
    assert_eq!(tree.context_menu_point(other, opener), None);
    assert!(tree.run_semantic_navigation(other, opener, SemanticsActions::SHOW_CONTEXT_MENU, None));
    assert!(
        matches!(tree.pending_actions(), [UiAction::Trigger { surface, point: Some(point), .. }]
        if (*surface, *point) == (tree.surface_origin(other), keyboard_edge))
    );
    assert_eq!(tree.context_menu_point(other, opener), Some(keyboard_edge));
    assert_eq!(tree.context_menu_point(root, opener), None);
}

#[test]
fn recycling_a_row_retires_a_popup_with_a_separate_placement_anchor() {
    let mut tree = UiTree::new();
    let fixed = |width, height| {
        NodeStyle::default().with(|style| {
            style.width = Length::Px(width);
            style.height = Length::Px(height);
        })
    };
    let root = tree.spawn(NodeKind::Box, fixed(240.0, 180.0));
    let row = tree
        .spawn_child(root, NodeKind::Box, fixed(90.0, 60.0))
        .unwrap();
    let opener = tree
        .spawn_child(
            row,
            NodeKind::Box,
            fixed(80.0, 50.0).with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    let anchor = tree
        .spawn_child(
            root,
            NodeKind::Box,
            fixed(40.0, 40.0).with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    let popup = tree.spawn(NodeKind::Box, fixed(60.0, 30.0));
    let item = tree
        .spawn_child(
            popup,
            NodeKind::Box,
            fixed(40.0, 20.0).with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    assert!(tree.set_focus_in(root, opener));
    let old_identity = tree.semantics_id(opener);
    let context = std::sync::Arc::new(
        tree.capture_command_context(root, SeatId::PRIMARY, Some(opener))
            .unwrap(),
    );
    let layer = layer(popup, LayerKind::Menu).with(|layer| {
        layer.placement_target = Some(PlacementTarget::Anchor(anchor));
        layer.hide_when_detached = true;
    });
    tree.open_layer_with_command_context(root, layer, context.clone())
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 180.0])));
    assert!(tree.layer_placement(popup).is_some());
    assert_eq!(tree.focused(), Some(item));
    let opening = tree
        .layer_command_context(popup, SeatId::PRIMARY)
        .unwrap()
        .clone();
    let anchor_bounds = tree.visual_bounds(anchor);
    let anchor_identity = tree.semantics_id(anchor);

    tree.reset_interactive_subtrees([row]);
    assert!(!tree.layers().contains(popup));
    assert_eq!(tree.focused(), Some(anchor));
    tree.retire_occupant(row).unwrap();
    assert_eq!(tree.parent(opener), Some(row));
    assert_ne!(tree.semantics_id(opener), old_identity);
    assert!(!opening.is_valid_in(&tree));
    assert!(!context.is_valid_in(&tree));
    for hide_when_detached in [true, false] {
        let layer = layer.with(|layer| layer.hide_when_detached = hide_when_detached);
        assert_eq!(
            tree.open_layer_with_command_context(root, layer, context.clone()),
            Err(fret_core::TreeError::InvalidLayer)
        );
    }
    assert_eq!(tree.visual_bounds(anchor), anchor_bounds);
    assert_eq!(tree.semantics_id(anchor), anchor_identity);
}

#[test]
fn a_removed_opener_cannot_open_an_overlay_that_ignores_detachment() {
    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 80.0, 80.0));
    let opener = boxed(&mut tree, Some(root), Rect::new(0.0, 0.0, 40.0, 24.0));
    let popup = boxed(&mut tree, None, Rect::new(0.0, 0.0, 40.0, 24.0));
    let context = std::sync::Arc::new(
        tree.capture_command_context(root, SeatId::PRIMARY, Some(opener))
            .unwrap(),
    );
    assert!(tree.remove_subtree(opener));
    assert_eq!(
        tree.open_layer_with_command_context(root, layer(popup, LayerKind::Menu), context),
        Err(fret_core::TreeError::InvalidLayer)
    );
    assert!(!tree.layers().contains(popup));
}

#[test]
fn removing_an_overlay_anchor_recovers_focus_outside_the_removed_subtree() {
    for (hide_when_detached, bulk_removal) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let mut tree = UiTree::new();
        let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0));
        let parent = boxed(&mut tree, Some(root), Rect::new(0.0, 0.0, 80.0, 24.0));
        tree.node_mut(parent)
            .unwrap()
            .edit_style(|style| style.focus_mode = fret_core::FocusMode::None)
            .unwrap();
        let opener = boxed(&mut tree, Some(parent), Rect::new(0.0, 0.0, 40.0, 24.0));
        let disabled = boxed(&mut tree, Some(root), Rect::new(40.0, 0.0, 28.0, 24.0));
        let fallback = boxed(&mut tree, Some(root), Rect::new(72.0, 0.0, 40.0, 24.0));
        let popup = boxed(&mut tree, None, Rect::new(0.0, 24.0, 100.0, 80.0));
        tree.set_pseudo_state(disabled, PseudoState::DISABLED, true);
        assert!(tree.set_focus_in(root, opener));
        tree.open_layer(
            root,
            layer(popup, LayerKind::Menu).with(|layer| {
                layer.anchor = Some(opener);
                layer.initial_focus = Some(popup);
                layer.hide_when_detached = hide_when_detached;
            }),
        )
        .unwrap();
        assert_eq!(tree.focused(), Some(popup));

        if bulk_removal {
            assert_eq!(tree.remove_children(parent), Ok(1));
        } else {
            assert!(tree.remove_subtree(opener));
        }
        assert!(!tree.layers().contains(popup));
        assert_eq!(tree.kind(opener), None);
        assert_eq!(tree.focused(), Some(fallback));
    }
}

#[test]
fn live_anchor_clipping_and_detachment_follow_layer_policy() {
    for (hide_when_detached, detach) in [(false, false), (true, false), (false, true), (true, true)]
    {
        let mut tree = UiTree::new();
        let (root, anchor, popup) =
            placement_fixture(&mut tree, Rect::new(20.0, 25.0, 40.0, 20.0), [60.0, 30.0]);
        let pass = || LayoutPass::new(ViewportMetrics::new([240.0, 180.0]));
        tree.open_layer(
            root,
            layer(popup, LayerKind::Popover).with(|layer| {
                layer.anchor = Some(anchor);
                layer.placement = Some(Placement::default());
                layer.hide_when_detached = hide_when_detached;
            }),
        )
        .unwrap();
        tree.layout(pass());
        let placed = tree.layer_placement(popup).unwrap();

        if detach {
            tree.detach_subtree(anchor).unwrap();
            tree.layout(pass());
            if !hide_when_detached {
                assert_eq!(tree.layer_placement(popup), Some(placed));
            }
        } else {
            tree.node_mut(anchor)
                .unwrap()
                .set_transform(Transform2d {
                    translate: [240.0, 0.0],
                    ..Default::default()
                })
                .unwrap();
            tree.reconcile_pointer_hover(root);
        }
        assert!(tree.kind(anchor).is_some());
        assert_eq!(tree.parent(anchor), (!detach).then_some(root));
        assert_eq!(
            tree.layer_surface(popup),
            (!hide_when_detached).then_some(root)
        );
        assert_eq!(tree.layer_placement(popup).is_some(), !hide_when_detached);
    }
}

#[test]
fn fit_flips_then_measures_at_the_anchor_width_and_available_height() {
    use fret_core::layout::{AvailableSpace, Position, RootSizing, Size};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let anchor = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.position = Position::Absolute;
                style.inset.start = Length::Px(180.0);
                style.inset.top = Length::Px(92.0);
                style.width = Length::Px(112.0);
                style.height = Length::Px(20.0);
            }),
        )
        .unwrap();
    let popup = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.width = Length::Px(160.0)),
    );
    tree.open_layer(
        root,
        layer(popup, LayerKind::Popover).with(|layer| {
            layer.placement_target = Some(PlacementTarget::Anchor(anchor));
            layer.placement_size =
                PlacementSize::MATCH_ANCHOR_WIDTH | PlacementSize::FIT_AVAILABLE_MAIN;
        }),
    )
    .unwrap();
    let mut measured_widths = Vec::new();
    let mut measure = |id,
                       _: &NodeKind,
                       _: fret_core::text::ResolvedTextStyle<'_>,
                       known: Size<Option<f32>>,
                       space: Size<AvailableSpace>| {
        if id != popup {
            return Size::ZERO;
        }
        measured_widths.push(known.width.or(match space.width {
            AvailableSpace::Definite(width) => Some(width),
            _ => None,
        }));
        Size {
            width: 160.0,
            height: 116.0,
        }
    };
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([300.0, 180.0]))
            .for_root(root, RootSizing::Surface)
            .with_measure(&mut measure),
    );
    let placed = tree.layer_placement(popup).unwrap();
    assert_eq!(placed.side, PlacementSide::Above);
    assert_eq!(placed.align, PlacementAlign::Start);
    assert_eq!(placed.anchor_point, [180.0, 92.0]);
    assert_eq!(placed.bounds, Rect::new(180.0, 0.0, 112.0, 92.0));
    assert_eq!(placed.available_size, [300.0, 92.0]);
    assert_eq!(
        placed.arrow,
        Some(ArrowLayout {
            offset: 56.0,
            edge: PlacementSide::Below,
        })
    );
    assert_eq!(tree.visual_bounds(popup), Some(placed.bounds));
    measured_widths.dedup();
    assert_eq!(measured_widths, [Some(160.0), Some(112.0)]);
}

#[test]
fn fit_caps_menu_scrollports_without_stretching_short_content() {
    for (side, fit, cap) in [
        (
            PlacementSide::Below,
            PlacementSize::FIT_AVAILABLE_MAIN,
            75.0,
        ),
        (
            PlacementSide::Right,
            PlacementSize::FIT_AVAILABLE_CROSS,
            120.0,
        ),
    ] {
        for content_height in [24.0_f32, 180.0] {
            let mut tree = UiTree::new();
            let (surface, anchor, menu) =
                placement_fixture(&mut tree, Rect::new(55.0, 30.0, 40.0, 20.0), [60.0, 0.0]);
            tree.node_mut(menu)
                .unwrap()
                .edit_style(|style| {
                    style.height = Length::Auto;
                    style.flex_direction = FlexDirection::Column;
                })
                .unwrap();
            let scrollport = tree
                .spawn_child(
                    menu,
                    NodeKind::Box,
                    NodeStyle::default().with(|style| {
                        style.flex_direction = FlexDirection::Column;
                        style.overflow_y = Overflow::Scroll;
                    }),
                )
                .unwrap();
            tree.spawn_child(
                scrollport,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.height = Length::Px(content_height);
                    style.flex_shrink = 0.0;
                }),
            )
            .unwrap();
            tree.open_layer(
                surface,
                layer(menu, LayerKind::Menu).with(|layer| {
                    layer.anchor = Some(anchor);
                    layer.placement = Some(Placement {
                        side,
                        margin: 10.0,
                        gap: 5.0,
                        adjustments: Fit::SLIDE_Y,
                        ..Placement::default()
                    });
                    layer.placement_size = fit;
                }),
            )
            .unwrap();
            tree.layout(LayoutPass::new(ViewportMetrics::new([220.0, 140.0])));

            let placed = tree.layer_placement(menu).unwrap();
            let height = content_height.min(cap);
            assert_eq!(placed.side, side);
            assert_eq!(placed.available_size[1], cap);
            assert_eq!(placed.bounds.height, height);
            assert_eq!(tree.local_bounds(scrollport).unwrap().height, height);
            assert_eq!(tree.scroll_limit(scrollport)[1], content_height - height);
        }
    }
}

#[test]
fn clipped_anchor_changes_flip_and_available_space_but_keeps_its_width() {
    use fret_core::layout::Position;

    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let scroller = tree
        .spawn_child(
            surface,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.position = Position::Absolute;
                style.inset.start = Length::Px(20.0);
                style.inset.top = Length::Px(60.0);
                style.width = Length::Px(120.0);
                style.height = Length::Px(50.0);
                style.overflow_x = Overflow::Scroll;
                style.overflow_y = Overflow::Scroll;
            }),
        )
        .unwrap();
    let content = tree
        .spawn_child(
            scroller,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(200.0);
                style.height = Length::Px(200.0);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    let anchor = tree
        .spawn_child(
            content,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(90.0);
                style.height = Length::Px(90.0);
            }),
        )
        .unwrap();
    let popup = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.height = Length::Px(70.0)),
    );
    let pass = || LayoutPass::new(ViewportMetrics::new([240.0, 140.0]));
    tree.layout(pass());
    assert!(tree.set_scroll_offset(scroller, [20.0, 40.0]));
    assert_eq!(
        tree.visual_bounds(anchor),
        Some(Rect::new(0.0, 20.0, 90.0, 90.0))
    );
    tree.open_layer(
        surface,
        layer(popup, LayerKind::Menu).with(|layer| {
            layer.anchor = Some(anchor);
            layer.hide_when_detached = true;
            layer.placement = Some(Placement {
                gap: 5.0,
                ..Placement::default()
            });
            layer.placement_size =
                PlacementSize::MATCH_ANCHOR_WIDTH | PlacementSize::FIT_AVAILABLE_MAIN;
        }),
    )
    .unwrap();
    tree.layout(pass());

    let placed = tree.layer_placement(popup).unwrap();
    assert_eq!(placed.side, PlacementSide::Above);
    assert_eq!(placed.anchor_point, [20.0, 60.0]);
    assert_eq!(placed.available_size, [240.0, 55.0]);
    assert_eq!(placed.bounds, Rect::new(20.0, 0.0, 90.0, 55.0));
}

fn placement_fixture(
    tree: &mut UiTree,
    anchor: Rect,
    popup_size: [f32; 2],
) -> (NodeId, NodeId, NodeId) {
    use fret_core::layout::Position;

    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let trigger = tree
        .spawn_child(
            surface,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.position = Position::Absolute;
                style.inset.start = Length::Px(anchor.x);
                style.inset.top = Length::Px(anchor.y);
                style.width = Length::Px(anchor.width);
                style.height = Length::Px(anchor.height);
            }),
        )
        .unwrap();
    let popup = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(popup_size[0]);
            style.height = Length::Px(popup_size[1]);
        }),
    );
    (surface, trigger, popup)
}

#[test]
fn point_alignment_uses_panel_direction_inside_mixed_direction_surfaces() {
    use fret_core::layout::{Direction, LayoutDirection};

    for (surface_direction, panel_direction, start_x, end_x) in [
        (Direction::Ltr, LayoutDirection::Rtl, 60.0, 120.0),
        (Direction::Rtl, LayoutDirection::Ltr, 120.0, 60.0),
    ] {
        let mut tree = UiTree::new();
        tree.set_root_language(surface_direction, None);
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let popup = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.direction = panel_direction;
                style.width = Length::Px(60.0);
                style.height = Length::Px(20.0);
            }),
        );
        for (align, x, data_align) in [
            (PlacementAlign::Start, start_x, "start"),
            (PlacementAlign::End, end_x, "end"),
        ] {
            tree.open_layer(
                surface,
                layer(popup, LayerKind::Menu).with(|layer| {
                    layer.placement_target = Some(PlacementTarget::Point([120.0, 40.0]));
                    layer.placement = Some(Placement {
                        align,
                        ..Placement::default()
                    });
                }),
            )
            .unwrap();
            tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 140.0])));

            let placed = tree.layer_placement(popup).unwrap();
            assert_eq!(placed.bounds, Rect::new(x, 40.0, 60.0, 20.0));
            assert_eq!(placed.anchor_point, [120.0, 40.0]);
            assert_eq!(placed.align, align);
            assert_eq!(placed.arrow, None);
            assert_eq!(tree.state_attr(popup, "data-align"), Some(data_align));
            assert!(tree.close_layer(popup));
        }
    }
}

#[test]
fn anchored_rtl_start_aligns_to_the_right_edge_and_points_toward_the_anchor() {
    let mut tree = UiTree::new();
    tree.set_root_language(fret_core::layout::Direction::Rtl, None);
    let (surface, anchor, popup) =
        placement_fixture(&mut tree, Rect::new(55.0, 24.0, 36.0, 20.0), [72.0, 40.0]);
    tree.open_layer(
        surface,
        layer(popup, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(anchor);
            layer.placement = Some(Placement {
                align: PlacementAlign::Start,
                ..Placement::default()
            });
        }),
    )
    .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 150.0])));

    let trigger = tree.visual_bounds(anchor).unwrap();
    let placed = tree.layer_placement(popup).unwrap();
    assert_eq!(
        placed.bounds.x + placed.bounds.width,
        trigger.x + trigger.width
    );
    assert_eq!(
        (placed.side, placed.align),
        (PlacementSide::Below, PlacementAlign::Start)
    );
    assert_eq!(tree.state_attr(popup, "data-align"), Some("start"));
    let arrow = placed.arrow.unwrap();
    assert_eq!(arrow.edge, PlacementSide::Above);
    assert_eq!(
        placed.bounds.x + arrow.offset,
        trigger.x + trigger.width / 2.0
    );

    tree.node_mut(popup)
        .unwrap()
        .set_transform(Transform2d {
            scale: [0.5; 2],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        tree.world_affine(popup).unwrap().point([arrow.offset, 0.0]),
        [trigger.x + trigger.width / 2.0, placed.bounds.y]
    );
}

#[test]
fn projected_arrow_and_pivot_follow_the_final_flipped_and_slid_rect() {
    let mut tree = UiTree::new();
    let (surface, trigger, popup) =
        placement_fixture(&mut tree, Rect::new(178.0, 115.0, 16.0, 10.0), [60.0, 40.0]);
    tree.open_layer(
        surface,
        layer(popup, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(trigger);
            layer.placement = Some(Placement {
                gap: 4.0,
                margin: 8.0,
                ..Placement::default()
            });
        }),
    )
    .unwrap();
    assert_eq!(tree.state_attr(popup, "data-popup-open"), Some("true"));
    assert_eq!(tree.state_attr(popup, "data-side"), None);

    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 140.0])));
    let placed = tree.layer_placement(popup).unwrap();
    assert_eq!(
        (placed.side, placed.align),
        (PlacementSide::Above, PlacementAlign::End)
    );
    assert_eq!(placed.anchor_point, [194.0, 115.0]);
    assert_eq!(placed.bounds, Rect::new(132.0, 71.0, 60.0, 40.0));
    assert_eq!(placed.available_size, [184.0, 103.0]);
    assert_eq!(
        placed.arrow,
        Some(ArrowLayout {
            offset: 54.0,
            edge: PlacementSide::Below,
        })
    );
    assert_eq!(tree.state_attr(popup, "data-side"), Some("top"));
    assert_eq!(tree.state_attr(popup, "data-align"), Some("end"));
    assert_eq!(tree.state_attr(trigger, "data-side"), None);

    let scale = Transform2d {
        scale: [0.5; 2],
        ..Transform2d::default()
    };
    tree.node_mut(popup).unwrap().set_transform(scale).unwrap();
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(159.0, 91.0, 30.0, 20.0))
    );
    assert_eq!(
        tree.world_affine(popup).unwrap().point([54.0, 40.0]),
        [186.0, 111.0]
    );

    tree.node_mut(trigger)
        .unwrap()
        .set_transform(Transform2d {
            translate: [20.0, 0.0],
            ..Transform2d::default()
        })
        .unwrap();
    tree.reconcile_pointer_hover(surface);
    let clamped = tree.layer_placement(popup).unwrap();
    assert_eq!(clamped.bounds, placed.bounds);
    assert_eq!(clamped.arrow.unwrap().offset, 60.0);
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(162.0, 91.0, 30.0, 20.0))
    );
    assert_eq!(tree.transform(popup), Some(scale));
}

#[test]
fn placement_channels_follow_open_exit_and_live_reconfiguration() {
    use fret_core::AttrChannel;

    let mut tree = UiTree::new();
    let (surface, trigger, popup) =
        placement_fixture(&mut tree, Rect::new(24.0, 32.0, 20.0, 12.0), [48.0, 32.0]);
    let tooltip = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popover = layer(popup, LayerKind::Popover).with(|layer| {
        layer.anchor = Some(trigger);
        layer.placement = Some(Placement::default());
    });
    let own_attrs = AttrChannel::DEFAULT;
    tree.set_state_attr(popup, own_attrs, "data-side", Some("controller"));
    tree.set_state_attr(popup, own_attrs, "data-popup-open", Some("controller"));
    tree.watch_state_attrs(popup, ["data-side", "data-align", "data-popup-open"]);
    tree.open_layer(surface, popover).unwrap();
    tree.open_layer(
        surface,
        layer(tooltip, LayerKind::Tooltip).with(|layer| {
            layer.anchor = Some(trigger);
            layer.placement = Some(Placement::default());
        }),
    )
    .unwrap();
    let viewport = ViewportMetrics::new([200.0, 140.0]);
    tree.layout(LayoutPass::new(viewport));
    assert_eq!(
        tree.drain_state_attr_changes(|_| true).collect::<Vec<_>>(),
        [popup]
    );
    assert!(tree.state_attr_matches(popup, "data-side", Some("controller")));

    let new_side = popover.with(|layer| {
        layer.placement = Some(Placement {
            side: PlacementSide::Right,
            ..Placement::default()
        });
    });
    assert!(tree.update_open_layer(surface, new_side).unwrap());
    assert_eq!(tree.layer_placement(popup), None);
    assert_eq!(tree.state_attr(popup, "data-side"), Some("controller"));
    assert_eq!(tree.state_attr(popup, "data-align"), None);
    assert_eq!(tree.state_attr(popup, "data-popup-open"), Some("true"));
    assert_eq!(tree.state_attr(tooltip, "data-side"), Some("bottom"));
    tree.layout(LayoutPass::new(viewport));
    let placed = tree.layer_placement(popup).unwrap();
    assert_eq!(tree.state_attr(popup, "data-side"), Some("right"));

    tree.set_exit_animation(popup, Some(std::sync::Arc::new(Animation::default())));
    assert!(tree.start_exit(popup));
    assert_eq!(
        tree.state_attr(popup, "data-popup-open"),
        Some("controller")
    );
    tree.set_state_attr(popup, own_attrs, "data-popup-open", None);
    assert!(!tree.state_attr_matches(popup, "data-popup-open", None));
    assert_eq!(tree.layer_placement(popup), Some(placed));
    assert_eq!(tree.state_attr(popup, "data-side"), Some("right"));
    assert_eq!(tree.state_attr(popup, "data-align"), Some("start"));
    tree.cancel_exit(popup);
    assert_eq!(tree.state_attr(popup, "data-popup-open"), Some("true"));
    assert!(tree.start_exit(popup));
    let _ = tree.tick_animations(1.1);
    assert_eq!(tree.layer_placement(popup), None);
    assert_eq!(tree.state_attr(popup, "data-side"), Some("controller"));
    assert_eq!(tree.state_attr(popup, "data-align"), None);
    assert_eq!(tree.state_attr(popup, "data-popup-open"), None);
    assert_eq!(tree.state_attr(tooltip, "data-popup-open"), Some("true"));
}

#[test]
fn authored_origins_override_the_placement_pivot_without_rewriting_motion_channels() {
    use fret_core::UiValue;
    use fret_core::behaviors::{KeyframeTrack, MotionProperty};

    let mut tree = UiTree::new();
    let (surface, trigger, popup) =
        placement_fixture(&mut tree, Rect::new(80.0, 40.0, 20.0, 20.0), [80.0, 64.0]);
    tree.open_layer(
        surface,
        layer(popup, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(trigger);
            layer.placement = Some(Placement::default());
        }),
    )
    .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 200.0])));
    let scale = Transform2d {
        scale: [0.5; 2],
        ..Transform2d::default()
    };
    let visual = |tree: &UiTree| tree.visual_bounds(popup).unwrap();
    tree.node_mut(popup).unwrap().set_transform(scale).unwrap();
    assert_eq!(visual(&tree), Rect::new(85.0, 60.0, 40.0, 32.0));

    assert!(tree.set_transform_origin_explicit(popup, true).unwrap());
    assert_eq!(visual(&tree), Rect::new(100.0, 76.0, 40.0, 32.0));
    assert_eq!(tree.transform(popup), Some(scale));
    let origin_x = KeyframeTrack::new(
        MotionProperty::OriginX,
        vec![(0.0, UiValue::I64(0)), (1.0, UiValue::I64(1))],
    )
    .unwrap();
    tree.set_animation(
        popup,
        Some(Animation {
            tracks: vec![origin_x],
            ..Animation::default()
        }),
    );
    let _ = tree.tick_animations(0.25);
    assert_eq!(tree.transform(popup).unwrap().origin, [0.25, 0.5]);
    assert_eq!(visual(&tree), Rect::new(90.0, 76.0, 40.0, 32.0));
    tree.set_animation(popup, None);

    assert!(tree.set_transform_origin_explicit(popup, false).unwrap());
    assert_eq!(visual(&tree), Rect::new(85.0, 60.0, 40.0, 32.0));
    let authored = Transform2d {
        origin: [1.0; 2],
        ..scale
    };
    tree.node_mut(popup)
        .unwrap()
        .set_transform(authored)
        .unwrap();
    assert_eq!(visual(&tree), Rect::new(120.0, 92.0, 40.0, 32.0));
    assert_eq!(tree.transform(popup), Some(authored));
}

#[test]
fn parked_popup_does_not_reserve_inline_space_before_or_after_opening() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let mut spawn = |height| {
        tree.spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(height);
            }),
        )
        .unwrap()
    };
    let anchor = spawn(20.0);
    let popup = spawn(90.0);
    let after = spawn(10.0);
    let layout = |tree: &mut UiTree| tree.layout(LayoutPass::new(ViewportMetrics::new([200.0; 2])));
    tree.park_layer(popup).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(after).unwrap().y, 20.0);
    tree.open_layer(
        root,
        Layer::new(popup, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(anchor);
            layer.placement = Some(Placement::default());
        }),
    )
    .unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(after).unwrap().y, 20.0);
    assert!(tree.close_layer(popup));
    layout(&mut tree);
    assert_eq!(tree.bounds(after).unwrap().y, 20.0);
    tree.unregister_layer(popup);
    layout(&mut tree);
    assert_eq!(tree.bounds(after).unwrap().y, 110.0);
}

#[test]
fn unavailable_surface_layers_neither_paint_nor_handle_input() {
    use fret_core::{
        layout::Display,
        semantics::{SemanticsFlags as F, SemanticsNode},
    };

    for (display, flags) in [
        (Display::None, F::empty()),
        (Display::Flex, F::HIDDEN),
        (Display::Flex, F::DISABLED),
    ] {
        let mut tree = UiTree::new();
        let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 100.0, 100.0));
        let popup = boxed(&mut tree, None, Rect::new(30.0, 30.0, 40.0, 40.0));
        tree.node_mut(root)
            .and_then(|mut node| node.edit_style(|style| style.display = display))
            .unwrap();
        tree.node_mut(root)
            .and_then(|mut node| {
                node.set_semantics(Some(
                    SemanticsNode::default().with(|node| node.flags = flags),
                ))
            })
            .unwrap();
        tree.node_mut(popup)
            .and_then(|mut node| node.edit_style(|style| style.background = Color::WHITE))
            .unwrap();
        tree.set_event_actions(popup, &[(EventKind::Dismiss, ActionId(1))]);
        tree.open_layer(
            root,
            layer(popup, LayerKind::Modal).with(|layer| {
                layer.dismiss_on_escape = true;
                layer.dismiss_on_backdrop = true;
                layer.dismiss_on_blur = true;
                layer.block_shortcuts = true;
            }),
        )
        .unwrap();

        assert!(
            tree.semantic_flags(popup)
                .intersects(F::HIDDEN | F::DISABLED)
        );
        assert_ne!(tree.inspect_hit_test(root, [40.0, 40.0]), Some(popup));
        assert_eq!(tree.hit_test(root, [40.0, 40.0]), None);
        assert!(!send(&mut tree, root, PointerPhase::Down(PRIMARY), [5.0, 5.0]).consumed);
        assert!(!tree.wants_keyboard(root));
        assert!(
            !tree
                .dispatch(
                    root,
                    InputEvent::KeyDown {
                        stroke: KeyStroke::logical(KeyCode::Escape, Modifiers::default()),
                        repeat: false,
                    },
                    Default::default()
                )
                .consumed
        );
        assert!(
            !tree
                .dispatch(root, InputEvent::WindowFocus(false), Default::default())
                .consumed
        );
        assert!(tree.layers().contains(popup));
        assert!(tree.pending_actions().is_empty());

        let mut text = TextLayoutCache::new();
        let mut paint_cache = PaintCache::new();
        let mut draw = DrawList::new();
        extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut draw);
        assert!(draw.commands().is_empty());
        tree.node_mut(root)
            .and_then(|mut node| node.set_semantics(None))
            .unwrap();
        tree.node_mut(root)
            .and_then(|mut node| node.edit_style(|style| style.display = Display::Flex))
            .unwrap();
        extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut draw);
        assert!(matches!(draw.commands(), [DrawCmd::SdfQuad { .. }]));
        assert_eq!(tree.hit_test(root, [40.0, 40.0]), Some(popup));
    }
}

#[test]
fn closing_a_non_blocking_layer_cascades_through_descendants_and_restores_focus() {
    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 160.0, 140.0));
    let outside = boxed(&mut tree, Some(root), Rect::new(0.0, 0.0, 10.0, 10.0));
    let outer = boxed(&mut tree, None, Rect::new(10.0, 10.0, 40.0, 40.0));
    let anchor = boxed(&mut tree, Some(outer), Rect::new(10.0, 10.0, 20.0, 20.0));
    let child = boxed(&mut tree, None, Rect::new(35.0, 35.0, 40.0, 40.0));
    let surface = boxed(&mut tree, Some(outer), Rect::new(15.0, 15.0, 20.0, 20.0));
    let persistent = boxed(&mut tree, Some(outer), Rect::new(60.0, 60.0, 20.0, 20.0));
    let nested = boxed(&mut tree, None, Rect::new(70.0, 70.0, 20.0, 20.0));
    assert!(tree.set_focus_in(root, outside));
    tree.open_layer(root, layer(outer, LayerKind::Popover))
        .unwrap();
    assert!(tree.set_focus_in(root, anchor));
    tree.open_layer(
        root,
        layer(child, LayerKind::Modal).with(|layer| layer.anchor = Some(anchor)),
    )
    .unwrap();
    tree.open_layer(root, layer(persistent, LayerKind::Persistent))
        .unwrap();
    tree.open_layer(surface, layer(nested, LayerKind::Persistent))
        .unwrap();
    assert_eq!(tree.focused(), Some(child));

    assert!(tree.close_layer(outer));
    assert!(tree.layers().paint_order().next().is_none());
    assert_eq!(tree.focused(), Some(outside));
}

#[test]
fn nested_surface_modals_restore_each_seat_in_both_close_orders() {
    const SECONDARY: SeatId = SeatId(1);
    for close_inner_first in [false, true] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let panel = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let viewport = tree
            .spawn_child(panel, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let button = |tree: &mut UiTree, parent| {
            tree.spawn_child(
                parent,
                NodeKind::Box,
                NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
            )
            .unwrap()
        };
        let root_trigger = button(&mut tree, root);
        let viewport_trigger = button(&mut tree, viewport);
        let inner = tree.spawn(NodeKind::Box, NodeStyle::default());
        let inner_item = button(&mut tree, inner);
        let outer = tree.spawn(NodeKind::Box, NodeStyle::default());
        let outer_item = button(&mut tree, outer);
        assert!(tree.set_focus_in(viewport, viewport_trigger));
        assert!(tree.set_focus_for_seat(root, SECONDARY, root_trigger));

        tree.open_layer(panel, layer(inner, LayerKind::Modal))
            .unwrap();
        assert_eq!(tree.focused(), Some(inner_item));
        assert_eq!(tree.focused_for_seat(SECONDARY), Some(root_trigger));
        tree.open_layer(root, layer(outer, LayerKind::Modal))
            .unwrap();
        assert_eq!(tree.focused(), Some(outer_item));
        assert_eq!(tree.focused_for_seat(SECONDARY), Some(outer_item));

        if close_inner_first {
            assert!(tree.close_layer(inner));
            assert_eq!(tree.focused(), Some(outer_item));
            assert_eq!(tree.focused_for_seat(SECONDARY), Some(outer_item));
        }
        assert!(tree.close_layer(outer));
        assert_eq!(tree.focused_for_seat(SECONDARY), Some(root_trigger));
        if !close_inner_first {
            assert_eq!(tree.layer_surface(inner), Some(panel));
            assert_eq!(tree.focused(), Some(inner_item));
            assert!(tree.close_layer(inner));
        }
        assert_eq!(tree.focused(), Some(viewport_trigger));

        // A modal opened on the viewport must recognize its restored seat.
        tree.open_layer(viewport, layer(inner, LayerKind::Modal))
            .unwrap();
        assert_eq!(tree.focused(), Some(inner_item));
        assert_eq!(tree.focused_for_seat(SECONDARY), Some(root_trigger));
    }
}

#[test]
fn clicking_a_popover_can_take_focus_from_a_non_modal_trap() {
    use fret_core::behaviors::FocusScope;

    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 160.0, 140.0));
    let trap = boxed(&mut tree, Some(root), Rect::new(0.0, 0.0, 30.0, 30.0));
    let inside = boxed(&mut tree, Some(trap), Rect::new(0.0, 0.0, 20.0, 20.0));
    let popup = boxed(&mut tree, None, Rect::new(35.0, 35.0, 40.0, 40.0));
    tree.set_focus_scope(
        trap,
        Some(FocusScope {
            trap: true,
            ..Default::default()
        }),
    );
    assert!(tree.set_focus_in(root, inside));
    tree.open_layer(root, layer(popup, LayerKind::Popover))
        .unwrap();
    assert_eq!(tree.focused(), Some(inside));
    assert_eq!(
        send(&mut tree, root, PointerPhase::Down(PRIMARY), [40.0, 40.0]).target,
        Some(popup)
    );
    assert_eq!(tree.focused(), Some(popup));
}

#[test]
fn cascading_menu_routes_to_ancestors_and_dismisses_one_layer_per_press() {
    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0));
    let trigger = boxed(&mut tree, Some(root), Rect::new(0.0, 0.0, 10.0, 10.0));
    let parent = boxed(&mut tree, None, Rect::new(0.0, 20.0, 45.0, 80.0));
    let anchor1 = boxed(&mut tree, Some(parent), Rect::new(5.0, 30.0, 30.0, 20.0));
    let other = boxed(&mut tree, Some(parent), Rect::new(5.0, 65.0, 30.0, 20.0));
    let middle = boxed(&mut tree, None, Rect::new(55.0, 35.0, 45.0, 80.0));
    let anchor2 = boxed(&mut tree, Some(middle), Rect::new(60.0, 45.0, 30.0, 20.0));
    let last = boxed(&mut tree, None, Rect::new(110.0, 60.0, 45.0, 80.0));
    tree.set_click_action(other, Some(ActionId(9)));
    tree.set_focus(Some(trigger));
    for (index, (popup, anchor, parent_layer)) in [
        (parent, trigger, None),
        (middle, anchor1, Some(parent)),
        (last, anchor2, Some(middle)),
    ]
    .into_iter()
    .enumerate()
    {
        tree.set_event_actions(popup, &[(EventKind::Dismiss, ActionId(index as u32 + 1))]);
        tree.open_layer(
            root,
            layer(popup, LayerKind::Menu).with(|layer| {
                layer.anchor = Some(anchor);
                layer.parent_layer = parent_layer;
                layer.dismiss_on_escape = true;
                layer.dismiss_on_backdrop = true;
                layer.dismiss_on_blur = true;
            }),
        )
        .unwrap();
    }
    assert_eq!(
        send(
            &mut tree,
            root,
            PointerPhase::Move([12.0, 0.0]),
            [75.0, 55.0]
        )
        .target,
        Some(anchor2)
    );
    assert_eq!(
        send(
            &mut tree,
            root,
            PointerPhase::Move([30.0, 18.0]),
            [105.0, 73.0]
        )
        .target,
        Some(anchor2)
    );
    assert!(tree.pseudo_state(anchor2).contains(PseudoState::HOVERED));
    assert_eq!(
        send(
            &mut tree,
            root,
            PointerPhase::Move([14.0, 0.0]),
            [119.0, 73.0]
        )
        .target,
        Some(last)
    );
    assert_eq!(
        send(
            &mut tree,
            root,
            PointerPhase::Move([-100.0, 0.0]),
            [19.0, 73.0]
        )
        .target,
        Some(other)
    );
    for phase in [PointerPhase::Down(PRIMARY), PointerPhase::Up(PRIMARY)] {
        assert_eq!(
            send(&mut tree, root, phase, [19.0, 73.0]).target,
            Some(other)
        );
    }
    assert_eq!(actions(&mut tree), [ActionId(9)]);
    for count in (1..=3).rev() {
        assert!(send(&mut tree, root, PointerPhase::Down(PRIMARY), [200.0, 150.0]).consumed);
        assert_eq!(tree.layers().paint_order().count(), count);
        assert!(send(&mut tree, root, PointerPhase::Up(PRIMARY), [200.0, 150.0]).consumed);
        assert_eq!(tree.layers().paint_order().count(), count - 1);
        assert_eq!(actions(&mut tree), [ActionId(count as u32)]);
    }
    assert_eq!(tree.focused(), Some(trigger));
}

#[test]
fn a_menu_chain_routes_one_click_to_its_root_opener() {
    let mut tree = UiTree::new();
    let surface = boxed(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0));
    let trigger = boxed(&mut tree, Some(surface), Rect::new(0.0, 0.0, 40.0, 20.0));
    let menu = boxed(&mut tree, None, Rect::new(0.0, 20.0, 50.0, 60.0));
    let child = boxed(&mut tree, Some(menu), Rect::new(0.0, 20.0, 50.0, 20.0));
    let submenu = boxed(&mut tree, None, Rect::new(50.0, 20.0, 50.0, 40.0));
    tree.set_click_action(trigger, Some(ActionId(1)));
    for (panel, anchor, parent) in [(menu, trigger, None), (submenu, child, Some(menu))] {
        tree.open_layer(
            surface,
            layer(panel, LayerKind::Menu).with(|layer| {
                layer.anchor = Some(anchor);
                layer.toggle_opener = true;
                layer.parent_layer = parent;
                layer.dismiss_on_backdrop = true;
            }),
        )
        .unwrap();
    }
    for phase in [PointerPhase::Down(PRIMARY), PointerPhase::Up(PRIMARY)] {
        let response = send(&mut tree, surface, phase, [12.0, 10.0]);
        assert_eq!(response.target, Some(trigger));
        assert!(tree.layers().contains(menu) && tree.layers().contains(submenu));
    }
    assert_eq!(actions(&mut tree), [ActionId(1)]);
}

#[test]
fn a_point_positioned_menu_treats_its_opener_as_an_outside_press() {
    let mut tree = UiTree::new();
    let surface = boxed(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0));
    let trigger = boxed(&mut tree, Some(surface), Rect::new(0.0, 0.0, 160.0, 25.0));
    let panel = boxed(&mut tree, None, Rect::new(80.0, 30.0, 60.0, 50.0));
    tree.set_click_action(trigger, Some(ActionId(1)));
    tree.set_event_actions(panel, &[(EventKind::Dismiss, ActionId(2))]);
    tree.open_layer(
        surface,
        layer(panel, LayerKind::Menu).with(|layer| {
            layer.anchor = Some(trigger);
            layer.placement_target = Some(PlacementTarget::Point([80.0, 30.0]));
            layer.dismiss_on_backdrop = true;
        }),
    )
    .unwrap();
    let point = [12.0, 10.0];
    assert!(send(&mut tree, surface, PointerPhase::Down(PRIMARY), point).consumed);
    assert!(tree.layers().contains(panel));
    assert!(send(&mut tree, surface, PointerPhase::Up(PRIMARY), point).consumed);
    assert!(!tree.layers().contains(panel));
    assert_eq!(actions(&mut tree), [ActionId(2)]);
}

#[test]
fn popovers_allow_background_clicks_and_click_through_dismiss_activates_in_one_click() {
    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 160.0, 90.0));
    let button = boxed(&mut tree, Some(root), Rect::new(90.0, 0.0, 40.0, 40.0));
    let popup = boxed(&mut tree, None, Rect::new(0.0, 0.0, 50.0, 50.0));
    tree.set_click_action(button, Some(ActionId(2)));
    tree.set_event_actions(popup, &[(EventKind::Dismiss, ActionId(1))]);
    tree.open_layer(root, layer(popup, LayerKind::Popover))
        .unwrap();
    for phase in [PointerPhase::Down(PRIMARY), PointerPhase::Up(PRIMARY)] {
        assert_eq!(
            send(&mut tree, root, phase, [100.0, 10.0]).target,
            Some(button)
        );
    }
    assert!(tree.layers().contains(popup));
    assert_eq!(actions(&mut tree), [ActionId(2)]);
    let _ = tree.close_layer(popup);
    tree.open_layer(
        root,
        layer(popup, LayerKind::Popover).with(|layer| {
            layer.managed_dismissal = true;
            layer.dismiss_on_backdrop = true;
            layer.click_through_dismiss = true;
            layer.initial_focus = Some(popup);
        }),
    )
    .unwrap();
    for phase in [PointerPhase::Down(PRIMARY), PointerPhase::Up(PRIMARY)] {
        assert_eq!(
            send(&mut tree, root, phase, [100.0, 10.0]).target,
            Some(button)
        );
    }
    let attempt = tree.drain_dismiss_attempts().next().unwrap();
    assert!(tree.resolve_dismiss_attempt(attempt, false));
    assert!(tree.layers().contains(popup));
    assert_eq!(tree.focused(), Some(button));
    assert_eq!(actions(&mut tree), [ActionId(2)]);
    let _ = tree.close_layer(popup);
    tree.open_layer(
        root,
        layer(popup, LayerKind::Menu).with(|layer| {
            layer.dismiss_on_escape = true;
            layer.dismiss_on_backdrop = true;
            layer.dismiss_on_blur = true;
            layer.click_through_dismiss = true;
        }),
    )
    .unwrap();
    for phase in [PointerPhase::Down(PRIMARY), PointerPhase::Up(PRIMARY)] {
        assert_eq!(
            send(&mut tree, root, phase, [100.0, 10.0]).target,
            Some(button)
        );
    }
    assert!(!tree.layers().contains(popup));
    assert_eq!(actions(&mut tree), [ActionId(1), ActionId(2)]);
}

#[test]
fn outside_press_dismisses_the_menu_before_its_parent_modal_shield() {
    for click_through in [false, true] {
        let mut tree = UiTree::new();
        let surface = boxed(&mut tree, None, Rect::new(0.0, 0.0, 200.0, 160.0));
        let background = boxed(&mut tree, Some(surface), Rect::new(0.0, 0.0, 200.0, 25.0));
        let dialog = boxed(&mut tree, None, Rect::new(30.0, 30.0, 140.0, 110.0));
        let opener = boxed(&mut tree, Some(dialog), Rect::new(35.0, 35.0, 30.0, 20.0));
        let dialog_button = boxed(&mut tree, Some(dialog), Rect::new(110.0, 95.0, 42.0, 26.0));
        let menu = boxed(&mut tree, None, Rect::new(35.0, 55.0, 60.0, 50.0));
        tree.set_click_action(background, Some(ActionId(1)));
        tree.set_click_action(dialog_button, Some(ActionId(2)));
        tree.set_event_actions(menu, &[(EventKind::Dismiss, ActionId(3))]);
        tree.open_layer(
            surface,
            layer(dialog, LayerKind::Modal).with(|l| l.dismiss_on_backdrop = true),
        )
        .unwrap();
        let menu_layer = layer(menu, LayerKind::Menu).with(|l| {
            l.anchor = Some(opener);
            l.dismiss_on_backdrop = true;
            l.click_through_dismiss = click_through;
        });
        for point in [[120.0, 110.0], [10.0, 10.0]] {
            tree.open_layer(surface, menu_layer).unwrap();
            for phase in [PointerPhase::Down(PRIMARY), PointerPhase::Up(PRIMARY)] {
                assert!(send(&mut tree, surface, phase, point).consumed);
            }
            assert!(!tree.layers().contains(menu));
            assert!(tree.layers().contains(dialog));
            assert!(tree.drain_dismiss_attempts().next().is_none());
            let mut expected = vec![ActionId(3)];
            if click_through && point[1] > 30.0 {
                expected.push(ActionId(2));
            }
            assert_eq!(actions(&mut tree), expected);
        }
    }
}

#[test]
fn intentional_presses_require_two_outside_endpoints_in_one_opening() {
    let mut tree = UiTree::new();
    let surface = boxed(&mut tree, None, Rect::new(0.0, 0.0, 200.0, 160.0));
    let trigger = boxed(&mut tree, Some(surface), Rect::new(5.0, 5.0, 30.0, 20.0));
    let exempt = boxed(&mut tree, Some(surface), Rect::new(150.0, 5.0, 40.0, 20.0));
    let popup = boxed(&mut tree, None, Rect::new(50.0, 40.0, 60.0, 40.0));
    let layer = layer(popup, LayerKind::Menu).with(|layer| {
        layer.anchor = Some(trigger);
        layer.toggle_opener = true;
        layer.dismiss_on_backdrop = true;
    });
    tree.set_outside_dismiss_exempt(exempt, true);
    tree.open_layer(surface, layer).unwrap();
    let outside = [175.0, 140.0];
    for inside in [[65.0, 60.0], [10.0, 10.0], [165.0, 10.0]] {
        for (down, up) in [(outside, inside), (inside, outside)] {
            send(&mut tree, surface, PointerPhase::Down(PRIMARY), down);
            send(&mut tree, surface, PointerPhase::Move([0.0; 2]), up);
            send(&mut tree, surface, PointerPhase::Up(PRIMARY), up);
            assert!(tree.layers().contains(popup));
        }
    }
    send(&mut tree, surface, PointerPhase::Down(PRIMARY), outside);
    assert!(tree.close_layer(popup));
    tree.open_layer(surface, layer).unwrap();
    send(&mut tree, surface, PointerPhase::Up(PRIMARY), outside);
    assert!(tree.layers().contains(popup));
    send(&mut tree, surface, PointerPhase::Down(PRIMARY), outside);
    send(&mut tree, surface, PointerPhase::Up(PRIMARY), outside);
    assert!(!tree.layers().contains(popup));
}

#[test]
fn opening_menu_sibling_retires_the_active_sibling_during_an_older_exit() {
    let mut tree = UiTree::new();
    let surface = boxed(&mut tree, None, Rect::new(0.0, 0.0, 250.0, 160.0));
    let parent = boxed(&mut tree, None, Rect::new(0.0, 0.0, 50.0, 40.0));
    let first = boxed(&mut tree, None, Rect::new(50.0, 0.0, 50.0, 40.0));
    let second = boxed(&mut tree, None, Rect::new(100.0, 0.0, 50.0, 40.0));
    let third = boxed(&mut tree, None, Rect::new(150.0, 0.0, 50.0, 40.0));
    tree.open_layer(surface, layer(parent, LayerKind::Menu))
        .unwrap();
    for sibling in [first, second, third] {
        tree.set_exit_animation(sibling, Some(std::sync::Arc::new(Animation::default())));
        tree.open_layer(
            surface,
            layer(sibling, LayerKind::Menu).with(|layer| {
                layer.parent_layer = Some(parent);
            }),
        )
        .unwrap();
    }
    for sibling in [first, second] {
        assert!(tree.pseudo_state(sibling).contains(PseudoState::EXITING));
    }
    assert_eq!(tree.layers().open_child_layers(parent), 1);
    assert!(!tree.pseudo_state(third).contains(PseudoState::EXITING));
}

#[test]
fn menu_chain_exit_retains_ending_layers_until_they_settle() {
    for force_remove in [false, true] {
        let mut tree = UiTree::new();
        let surface = boxed(&mut tree, None, Rect::new(0.0, 0.0, 300.0, 120.0));
        let first = boxed(&mut tree, None, Rect::new(0.0, 0.0, 50.0, 40.0));
        let second = boxed(&mut tree, None, Rect::new(60.0, 0.0, 50.0, 40.0));
        let third = boxed(&mut tree, None, Rect::new(120.0, 0.0, 50.0, 40.0));
        for (panel, parent, duration, action) in [
            (first, None, 0.25, ActionId(1)),
            (second, Some(first), 0.5, ActionId(2)),
            (third, Some(second), 1.0, ActionId(3)),
        ] {
            tree.set_event_actions(panel, &[(EventKind::AnimationEnd, action)]);
            tree.set_exit_animation(
                panel,
                Some(std::sync::Arc::new(Animation {
                    duration,
                    ..Animation::default()
                })),
            );
            tree.open_layer(
                surface,
                layer(panel, LayerKind::Menu).with(|layer| layer.parent_layer = parent),
            )
            .unwrap();
        }
        for panel in [third, second, first] {
            assert!(tree.retire_layer(panel));
        }
        for panel in [first, second, third] {
            assert!(tree.layers().contains(panel));
            assert!(tree.pseudo_state(panel).contains(PseudoState::EXITING));
        }
        if force_remove {
            assert!(tree.remove_subtree(first));
            for panel in [first, second, third] {
                assert!(!tree.layers().contains(panel));
                assert!(!tree.animation_running(panel));
            }
            assert!(actions(&mut tree).is_empty());
        } else {
            let _ = tree.tick_animations(0.3);
            assert!(!tree.layers().contains(first));
            assert!(tree.layers().contains(second));
            assert!(tree.layers().contains(third));
            assert_eq!(actions(&mut tree), [ActionId(1)]);
            let _ = tree.tick_animations(0.3);
            assert!(!tree.layers().contains(second));
            assert!(tree.layers().contains(third));
            assert_eq!(actions(&mut tree), [ActionId(2)]);
            let _ = tree.tick_animations(0.5);
            assert!(!tree.layers().contains(third));
            assert!(!tree.animation_running(third));
            assert_eq!(actions(&mut tree), [ActionId(3)]);
        }
    }
}

#[test]
fn deleted_unkeyed_opener_restores_nearest_focus_in_its_original_scope() {
    let mut tree = UiTree::new();
    let surface = boxed(&mut tree, None, Rect::new(0.0, 0.0, 320.0, 200.0));
    let scope = boxed(&mut tree, Some(surface), Rect::new(0.0, 0.0, 240.0, 150.0));
    tree.set_focus_scope(scope, Some(fret_core::behaviors::FocusScope::default()));
    let opener = boxed(&mut tree, Some(scope), Rect::new(160.0, 80.0, 10.0, 10.0));
    let nearest_in_scope = boxed(&mut tree, Some(scope), Rect::new(190.0, 80.0, 10.0, 10.0));
    let _near_origin = boxed(&mut tree, Some(scope), Rect::new(10.0, 10.0, 10.0, 10.0));
    let _nearer_outside = boxed(&mut tree, Some(surface), Rect::new(158.0, 80.0, 10.0, 10.0));
    let modal = boxed(&mut tree, None, Rect::new(40.0, 30.0, 50.0, 50.0));
    assert!(tree.set_focus_in(surface, opener));
    tree.open_layer(
        surface,
        layer(modal, LayerKind::Modal).with(|layer| {
            layer.initial_focus = Some(modal);
        }),
    )
    .unwrap();
    assert_eq!(tree.focused(), Some(modal));
    assert!(tree.remove_subtree(opener));
    assert!(tree.close_layer(modal));
    assert_eq!(tree.focused(), Some(nearest_in_scope));
}

#[test]
fn a_touch_gesture_claims_one_layer_until_its_contacts_end() {
    let mut tree = UiTree::new();
    let surface = boxed(&mut tree, None, Rect::new(0.0, 0.0, 200.0, 160.0));
    let modal = boxed(&mut tree, None, Rect::new(20.0, 20.0, 140.0, 110.0));
    let child = boxed(&mut tree, None, Rect::new(50.0, 50.0, 40.0, 40.0));
    for (node, kind, parent) in [
        (modal, LayerKind::Modal, None),
        (child, LayerKind::Popover, Some(modal)),
    ] {
        tree.open_layer(
            surface,
            layer(node, kind).with(|layer| {
                layer.parent_layer = parent;
                layer.dismiss_on_backdrop = true;
            }),
        )
        .unwrap();
    }
    assert_eq!(tree.state_attr(modal, "data-nested-open"), Some("true"));
    for id in [1, 2] {
        let _ = tree.dispatch(
            surface,
            PointerPhase::Down(PRIMARY).at(PointerId::Touch(id), [5.0, 5.0]),
            Default::default(),
        );
        assert!(tree.layers().contains(modal));
        assert!(!tree.layers().contains(child));
        assert_eq!(tree.state_attr(modal, "data-nested-open"), None);
    }
    assert!(tree.drain_dismiss_attempts().next().is_none());
    for id in [1, 2] {
        let _ = tree.dispatch(
            surface,
            InputEvent::PointerCancel {
                id: PointerId::Touch(id),
            },
            Default::default(),
        );
    }
    let _ = tree.dispatch(
        surface,
        PointerPhase::Down(PRIMARY).at(PointerId::Touch(3), [5.0, 5.0]),
        Default::default(),
    );
    let attempt = tree.drain_dismiss_attempts().next().unwrap();
    assert_eq!(attempt.root, modal);
    assert!(tree.resolve_dismiss_attempt(attempt, true));
    assert!(!tree.layers().contains(modal));
}

#[test]
fn descendant_activity_tracks_hover_focus_and_forced_retirement() {
    let mut tree = UiTree::new();
    let surface = boxed(&mut tree, None, Rect::new(0.0, 0.0, 250.0, 160.0));
    let parent = boxed(&mut tree, None, Rect::new(0.0, 0.0, 50.0, 40.0));
    let child = boxed(&mut tree, None, Rect::new(60.0, 0.0, 50.0, 40.0));
    let grandchild = boxed(&mut tree, None, Rect::new(120.0, 0.0, 50.0, 40.0));
    for (node, kind, opener) in [
        (parent, LayerKind::HoverCard, None),
        (child, LayerKind::Popover, Some(parent)),
        (grandchild, LayerKind::Popover, Some(child)),
    ] {
        tree.open_layer(
            surface,
            layer(node, kind).with(|layer| layer.anchor = opener),
        )
        .unwrap();
    }
    assert_eq!(tree.layers().open_child_layers(parent), 1);
    assert_eq!(tree.layers().open_child_layers(child), 1);
    assert_eq!(
        send(
            &mut tree,
            surface,
            PointerPhase::Move([15.0, 0.0]),
            [130.0, 15.0]
        )
        .target,
        Some(grandchild)
    );
    assert!(tree.layers().active_descendant_lock(parent));
    assert!(tree.layers().active_descendant_lock(child));
    for seat in [SeatId::PRIMARY, SeatId(1)] {
        assert!(tree.set_focus_for_seat(surface, seat, grandchild));
    }
    let _ = tree.dispatch(
        surface,
        InputEvent::PointerCancel { id: MOUSE },
        Default::default(),
    );
    tree.clear_focus_for_seat(SeatId::PRIMARY);
    assert!(tree.layers().active_descendant_lock(parent));
    tree.clear_focus_for_seat(SeatId(1));
    assert!(!tree.layers().active_descendant_lock(parent));
    assert!(!tree.layers().active_descendant_lock(child));

    tree.set_exit_transition(grandchild, true);
    assert!(tree.retire_layer(grandchild));
    assert!(tree.pseudo_state(grandchild).contains(PseudoState::EXITING));
    assert_eq!(tree.layers().open_child_layers(child), 0);
    assert!(tree.remove_subtree(parent));
    assert!(!tree.layers().contains(child));
    assert!(!tree.layers().contains(grandchild));
    assert!(!tree.animation_running(grandchild));
}

#[test]
fn dismissed_escape_owns_repeats_and_physical_release_until_blur() {
    use fret_core::PhysicalKey;

    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 160.0, 90.0));
    let control = boxed(&mut tree, Some(root), Rect::new(5.0, 5.0, 40.0, 24.0));
    let modal = boxed(&mut tree, None, Rect::new(45.0, 25.0, 60.0, 40.0));
    tree.set_event_actions(
        control,
        &[
            (EventKind::KeyDown, ActionId(1)),
            (EventKind::KeyUp, ActionId(2)),
        ],
    );
    let stroke = KeyStroke {
        key: KeyCode::Escape,
        modifiers: Modifiers::default(),
        physical_key: Some(PhysicalKey(0x29)),
    };
    let dismiss = |tree: &mut UiTree| {
        assert!(tree.set_focus_in(root, control));
        tree.open_layer(
            root,
            layer(modal, LayerKind::Modal).with(|l| l.dismiss_on_escape = true),
        )
        .unwrap();
        assert!(
            tree.dispatch(
                root,
                InputEvent::KeyDown {
                    stroke: stroke.clone(),
                    repeat: false
                },
                Default::default()
            )
            .consumed
        );
        let attempt = tree.drain_dismiss_attempts().next().unwrap();
        assert!(tree.resolve_dismiss_attempt(attempt, true));
        assert_eq!(tree.focused(), Some(control));
    };
    let send =
        |tree: &mut UiTree, event| assert!(tree.dispatch(root, event, Default::default()).consumed);
    dismiss(&mut tree);
    send(
        &mut tree,
        InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: true,
        },
    );
    send(
        &mut tree,
        InputEvent::KeyUp {
            stroke: KeyStroke::physical(PhysicalKey(0x28), Modifiers::default()),
        },
    );
    assert_eq!(actions(&mut tree), [ActionId(2)]);
    let physical_up = || InputEvent::KeyUp {
        stroke: KeyStroke::physical(PhysicalKey(0x29), Modifiers::default()),
    };
    send(&mut tree, physical_up());
    assert!(actions(&mut tree).is_empty());
    send(&mut tree, physical_up());
    assert_eq!(actions(&mut tree), [ActionId(2)]);

    dismiss(&mut tree);
    for focus in [false, true] {
        let _ = tree.dispatch(root, InputEvent::WindowFocus(focus), Default::default());
    }
    send(&mut tree, physical_up());
    assert_eq!(actions(&mut tree), [ActionId(2)]);
}

#[test]
fn modal_scrim_takes_wheel_without_a_dismissal_even_with_custom_flags() {
    use fret_core::{ScopeKind, input::ScrollPhase};

    let mut tree = UiTree::new();
    let surface = boxed(&mut tree, None, Rect::new(0.0, 0.0, 100.0, 100.0));
    let modal = boxed(&mut tree, None, Rect::new(20.0, 20.0, 40.0, 40.0));
    let opener = boxed(&mut tree, Some(modal), Rect::new(50.0, 45.0, 10.0, 10.0));
    let popover = boxed(&mut tree, None, Rect::new(40.0, 20.0, 20.0, 20.0));
    tree.set_event_actions(surface, &[(EventKind::Wheel, ActionId(1))]);
    let dialog = layer(modal, LayerKind::Modal).with(|layer| {
        layer.occlude = false;
        layer.dismiss_on_wheel = true;
        layer.dismiss_on_blur = true;
        layer.click_through_dismiss = true;
    });
    tree.open_layer(surface, dialog).unwrap();
    let modal_scope = tree
        .scope_tree()
        .scope_for(modal, ScopeKind::Overlay)
        .unwrap();
    let policy = tree.scope_record(modal_scope).unwrap().policy;
    assert!(policy.wheel);
    assert!(!policy.dismiss);

    tree.open_layer(
        surface,
        layer(popover, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(opener);
            layer.parent_layer = Some(modal);
            layer.managed_dismissal = true;
            layer.dismiss_on_wheel = true;
        }),
    )
    .unwrap();
    let outside = [80.0, 80.0];
    let wheel = PointerPhase::Wheel([0.0, 12.0], Modifiers::default());
    assert!(!tree.wheel_dismissal_pending(surface, MOUSE, outside, None));
    for phase in [
        wheel,
        PointerPhase::Wheel(
            [0.0, 12.0],
            Modifiers {
                ctrl: true,
                ..Default::default()
            },
        ),
        PointerPhase::TrackpadScroll([0.0, 12.0], Modifiers::default(), ScrollPhase::Started),
    ] {
        let response = send(&mut tree, surface, phase, outside);
        assert!(response.consumed);
        assert_eq!(response.target, None);
        assert!(tree.drain_dismiss_attempts().next().is_none());
        assert!(actions(&mut tree).is_empty());
    }
    assert!(tree.layers().contains(modal));
    assert!(tree.layers().contains(popover));

    let in_modal = [25.0, 25.0];
    assert!(tree.wheel_dismissal_pending(surface, MOUSE, in_modal, None));
    assert!(send(&mut tree, surface, wheel, in_modal).consumed);
    let attempts: Vec<_> = tree.drain_dismiss_attempts().collect();
    assert_eq!(attempts.len(), 1);
    assert_eq!(
        (attempts[0].root, attempts[0].reason),
        (popover, DismissReason::Wheel)
    );
    assert!(tree.resolve_dismiss_attempt(attempts[0], true));
    assert!(tree.layers().contains(modal));
}

#[test]
fn a_menu_shield_does_not_make_the_modal_scrim_dismissible_by_wheel() {
    let mut tree = UiTree::new();
    let surface = boxed(&mut tree, None, Rect::new(0.0, 0.0, 100.0, 100.0));
    let modal = boxed(&mut tree, None, Rect::new(20.0, 20.0, 40.0, 40.0));
    let menu = boxed(&mut tree, None, Rect::new(40.0, 35.0, 20.0, 20.0));
    tree.open_layer(surface, layer(modal, LayerKind::Modal))
        .unwrap();
    tree.open_layer(
        surface,
        layer(menu, LayerKind::Menu).with(|layer| {
            layer.parent_layer = Some(modal);
            layer.managed_dismissal = true;
            layer.dismiss_on_wheel = true;
        }),
    )
    .unwrap();

    let outside = [80.0, 80.0];
    let wheel = PointerPhase::Wheel([0.0, 12.0], Modifiers::default());
    assert!(!tree.wheel_dismissal_pending(surface, MOUSE, outside, None));
    assert!(send(&mut tree, surface, wheel, outside).consumed);
    assert!(tree.drain_dismiss_attempts().next().is_none());

    let in_modal = [25.0, 25.0];
    assert!(tree.wheel_dismissal_pending(surface, MOUSE, in_modal, None));
    assert!(send(&mut tree, surface, wheel, in_modal).consumed);
    let attempts: Vec<_> = tree.drain_dismiss_attempts().collect();
    assert_eq!(attempts.len(), 1);
    assert_eq!(
        (attempts[0].root, attempts[0].reason),
        (menu, DismissReason::Wheel)
    );
}

#[test]
fn a_submenus_blur_policy_can_dismiss_its_menu_group() {
    for managed in [false, true] {
        let mut tree = UiTree::new();
        let surface = boxed(&mut tree, None, Rect::new(0.0, 0.0, 100.0, 100.0));
        let menu = boxed(&mut tree, None, Rect::new(0.0, 0.0, 40.0, 40.0));
        let submenu = boxed(&mut tree, None, Rect::new(40.0, 0.0, 40.0, 40.0));
        tree.open_layer(
            surface,
            layer(menu, LayerKind::Menu).with(|layer| layer.managed_dismissal = managed),
        )
        .unwrap();
        tree.open_layer(
            surface,
            layer(submenu, LayerKind::Menu).with(|layer| {
                layer.parent_layer = Some(menu);
                layer.dismiss_on_blur = true;
            }),
        )
        .unwrap();

        assert!(
            tree.dispatch(surface, InputEvent::WindowFocus(false), Default::default())
                .consumed
        );
        let attempts: Vec<_> = tree.drain_dismiss_attempts().collect();
        if managed {
            assert_eq!(attempts.len(), 1);
            assert_eq!(
                (attempts[0].root, attempts[0].reason),
                (menu, DismissReason::Blur)
            );
            assert!(tree.resolve_dismiss_attempt(attempts[0], true));
        } else {
            assert!(attempts.is_empty());
        }
        assert!(!tree.layers().contains(submenu));
        assert!(!tree.layers().contains(menu));
    }
}

#[test]
fn wheel_outside_and_window_blur_dismiss_light_layers() {
    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 100.0, 100.0));
    let popup = boxed(&mut tree, None, Rect::new(0.0, 0.0, 40.0, 40.0));
    let persistent = boxed(&mut tree, None, Rect::new(0.0, 0.0, 10.0, 10.0));
    tree.set_event_actions(popup, &[(EventKind::Dismiss, ActionId(1))]);
    tree.open_layer(root, layer(persistent, LayerKind::Persistent))
        .unwrap();
    let menu = layer(popup, LayerKind::Menu).with(|layer| {
        layer.dismiss_on_escape = true;
        layer.dismiss_on_backdrop = true;
        layer.dismiss_on_blur = true;
    });
    tree.open_layer(root, menu).unwrap();
    assert!(
        send(
            &mut tree,
            root,
            PointerPhase::Wheel([0.0, 5.0], Default::default()),
            [80.0, 70.0]
        )
        .consumed
    );
    assert!(tree.layers().contains(popup));
    assert!(actions(&mut tree).is_empty());
    let menu = menu.with(|layer| layer.dismiss_on_wheel = true);
    assert!(tree.update_open_layer(root, menu).unwrap());
    send(
        &mut tree,
        root,
        PointerPhase::Wheel([0.0, 5.0], Default::default()),
        [80.0, 70.0],
    );
    assert!(!tree.layers().contains(popup));
    tree.open_layer(root, menu).unwrap();
    let _ = tree.dispatch(root, InputEvent::WindowFocus(false), Default::default());
    assert!(!tree.layers().contains(popup) && tree.layers().contains(persistent));
    assert_eq!(actions(&mut tree), [ActionId(1), ActionId(1)]);
}

#[test]
fn positioned_popover_uses_measured_content_and_follows_scroll_transform_and_resize() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Vw(100.0);
            style.height = Length::Vh(100.0);
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let scroller = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(80.0);
            style.height = Length::Px(100.0);
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
            style.flex_direction = FlexDirection::Column;
            style.flex_shrink = 0.0;
        }),
    );
    let anchor = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(25.0);
            style.height = Length::Px(15.0);
            style.flex_shrink = 0.0;
        }),
    );
    let filler = |tree: &mut UiTree, height| {
        tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.height = Length::Px(height);
                style.flex_shrink = 0.0;
            }),
        )
    };
    let before = filler(&mut tree, 35.0);
    let after = filler(&mut tree, 130.0);
    tree.append_child(root, scroller).unwrap();
    for id in [before, anchor, after] {
        tree.append_child(scroller, id).unwrap();
    }
    let popup = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(50.0);
            style.background = Color::WHITE;
            style.flex_direction = FlexDirection::Column;
        }),
    );
    tree.append_child(anchor, popup).unwrap();
    let first = filler(&mut tree, 12.0);
    let second = filler(&mut tree, 22.0);
    tree.append_child(popup, first).unwrap();
    tree.append_child(popup, second).unwrap();
    tree.open_layer(
        root,
        layer(popup, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(anchor);
            layer.placement = Some(Placement {
                gap: 5.0,
                ..Default::default()
            });
        }),
    )
    .unwrap();
    let solve =
        |tree: &mut UiTree, w, h| tree.layout(LayoutPass::new(ViewportMetrics::new([w, h])));
    solve(&mut tree, 140.0, 120.0);
    assert_eq!(tree.parent(popup), Some(anchor));
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(0.0, 55.0, 50.0, 34.0))
    );
    assert_eq!(tree.hit_test(root, [5.0, 58.0]), Some(first));
    let response = send(
        &mut tree,
        root,
        PointerPhase::Wheel([0.0, 20.0], Default::default()),
        [65.0, 80.0],
    );
    assert!(response.consumed);
    assert_eq!(tree.visual_bounds(popup).unwrap().y, 35.0);
    tree.node_mut(anchor)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [18.0, 0.0],
                ..Default::default()
            })
        })
        .unwrap();
    tree.reconcile_pointer_hover(root);
    assert_eq!(tree.visual_bounds(popup).unwrap().x, 18.0);
    assert_eq!(tree.hit_test(root, [22.0, 38.0]), Some(first));
    assert_ne!(tree.hit_test(root, [5.0, 58.0]), Some(first));
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    let [
        DrawCmd::PushTransform(matrix),
        DrawCmd::SdfQuad { bounds, .. },
        DrawCmd::PopTransform,
    ] = list.commands().last_chunk::<3>().unwrap()
    else {
        panic!(
            "expected positioned popup draw commands: {:?}",
            list.commands()
        );
    };
    let matrix = list.transform(*matrix).unwrap();
    assert_eq!(
        (bounds.x + matrix[3][0], bounds.y + matrix[3][1]),
        (18.0, 35.0)
    );
    solve(&mut tree, 45.0, 120.0);
    assert_eq!(
        tree.visual_bounds(popup).unwrap(),
        Rect::new(0.0, 35.0, 45.0, 34.0)
    );
    solve(&mut tree, 140.0, 120.0);
    assert_eq!(tree.visual_bounds(popup).unwrap().width, 50.0);
}

#[test]
fn placement_can_flip_both_axes_and_fit_with_a_margin_and_cross_alignment() {
    let area = Rect::new(-100.0, 15.0, 100.0, 80.0);
    let anchor = Rect::new(-20.0, 70.0, 10.0, 10.0);
    let fit = Placement {
        side: PlacementSide::Right,
        margin: 5.0,
        gap: 2.0,
        ..Default::default()
    };
    assert_eq!(
        compute_placement(anchor, [20.0, 30.0], area, fit),
        (Rect::new(-42.0, 50.0, 20.0, 30.0), PlacementSide::Left)
    );
    let centered = Placement {
        align: PlacementAlign::Center,
        adjustments: Fit::SLIDE_X | Fit::SLIDE_Y | Fit::RESIZE_X | Fit::RESIZE_Y,
        ..fit
    };
    let (rect, side) = compute_placement(anchor, [180.0, 120.0], area, centered);
    assert_eq!(side, PlacementSide::Right);
    assert_eq!(rect, Rect::new(-95.0, 20.0, 90.0, 70.0));
    let aligned = Placement {
        side: PlacementSide::Below,
        align: PlacementAlign::End,
        adjustments: Fit::empty(),
        ..fit
    };
    assert_eq!(
        compute_placement(anchor, [20.0, 10.0], area, aligned).0,
        Rect::new(-30.0, 82.0, 20.0, 10.0)
    );
}

#[test]
fn tooltip_waits_through_jitter_transfers_warm_and_cancels_without_stealing_hover() {
    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 120.0, 90.0));
    let a = boxed(&mut tree, Some(root), Rect::new(0.0, 0.0, 45.0, 22.0));
    let b = boxed(&mut tree, Some(root), Rect::new(45.0, 0.0, 50.0, 22.0));
    let popup_a = boxed(&mut tree, None, Rect::new(0.0, 0.0, 45.0, 20.0));
    let popup_b = boxed(&mut tree, None, Rect::new(0.0, 0.0, 50.0, 20.0));
    tree.set_tooltip(
        a,
        Some(Tooltip {
            dwell_seconds: 0.5,
            ..Tooltip::new(popup_a)
        }),
    )
    .unwrap();
    tree.set_tooltip(b, Some(Tooltip::new(popup_b))).unwrap();
    assert!(!tree.has_active_animations());
    let mv = PointerPhase::Move([12.0, 0.0]);
    let hovered = |tree: &UiTree, id| tree.pseudo_state(id).contains(PseudoState::HOVERED);
    send(&mut tree, root, mv, [5.0, 5.0]);
    assert_eq!(
        tree.surface_wake_demand(root, 1_000_000_000).demand,
        WakeDemand::OneShotDeadline {
            deadline_ns: 1_500_000_000
        }
    );
    assert!(!tree.tick_tooltips(root, 0.3));
    send(&mut tree, root, mv, [11.0, 5.0]);
    assert!(!tree.tick_tooltips(root, 0.375));
    send(&mut tree, root, mv, [13.0, 5.0]);
    assert_eq!(
        tree.surface_wake_demand(root, 1_675_000_000).demand,
        WakeDemand::OneShotDeadline {
            deadline_ns: 1_800_000_000
        }
    );
    assert!(tree.tick_tooltips(root, 0.125));
    assert!(hovered(&tree, a) && tree.layers().contains(popup_a));
    assert_eq!(tree.hit_test(root, [6.0, 36.0]), Some(root));
    send(&mut tree, root, mv, [55.0, 5.0]);
    assert!(hovered(&tree, b) && tree.layers().contains(popup_b));
    assert!(!tree.layers().contains(popup_a));
    for cancel in [
        PointerPhase::Down(PRIMARY).at(MOUSE, [55.0, 5.0]),
        PointerPhase::Wheel([0.0, 5.0], Default::default()).at(MOUSE, [62.0, 5.0]),
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Escape, Modifiers::default()),
            repeat: false,
        },
    ] {
        assert!(tree.layers().contains(popup_b));
        let _ = tree.dispatch(root, cancel, Default::default());
        assert!(!tree.layers().contains(popup_b));
        assert!(!tree.tick_tooltips(root, 1.0));
        send(&mut tree, root, PointerPhase::Up(PRIMARY), [55.0, 5.0]);
        send(&mut tree, root, mv, [75.0, 5.0]);
        assert!(tree.tick_tooltips(root, 0.5));
    }
    let _ = tree.dispatch(
        root,
        InputEvent::PointerLeave { id: MOUSE },
        Default::default(),
    );
    assert!(!tree.layers().contains(popup_b));
}

#[test]
fn nonmodal_popover_tabs_back_to_its_parent_modal() {
    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0));
    let underlay = boxed(&mut tree, Some(root), Rect::new(0.0, 0.0, 80.0, 60.0));
    let unrelated_item = boxed(&mut tree, Some(underlay), Rect::new(0.0, 0.0, 40.0, 24.0));
    tree.set_event_actions(unrelated_item, &[(EventKind::Click, ActionId(20))]);
    tree.open_layer(root, layer(underlay, LayerKind::Popover))
        .unwrap();
    let modal = boxed(&mut tree, None, Rect::new(0.0, 0.0, 200.0, 160.0));
    let opener = boxed(&mut tree, Some(modal), Rect::new(0.0, 0.0, 40.0, 24.0));
    tree.set_event_actions(opener, &[(EventKind::Click, ActionId(21))]);
    let next = boxed(&mut tree, Some(modal), Rect::new(50.0, 0.0, 40.0, 24.0));
    let popup = boxed(&mut tree, Some(modal), Rect::new(0.0, 24.0, 100.0, 80.0));
    let item = boxed(&mut tree, Some(popup), Rect::new(0.0, 24.0, 40.0, 24.0));
    tree.node_mut(popup)
        .unwrap()
        .edit_style(|style| style.focus_mode = fret_core::FocusMode::None)
        .unwrap();
    tree.open_layer(root, layer(modal, LayerKind::Modal))
        .unwrap();
    assert!(tree.set_focus_in(root, opener));
    assert!(tree.layers().contains(underlay));
    assert!(!tree.set_focus_in(root, unrelated_item));
    assert!(
        tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Enter, Modifiers::default()),
                repeat: false,
            },
            Default::default(),
        )
        .consumed
    );
    assert_eq!(actions(&mut tree), [ActionId(21)]);
    tree.open_layer(
        root,
        layer(popup, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(opener);
            layer.parent_layer = Some(modal);
        }),
    )
    .unwrap();
    for (backwards, expected) in [(false, item), (true, opener), (false, item), (false, next)] {
        assert!(
            tree.dispatch(
                root,
                InputEvent::KeyDown {
                    stroke: KeyStroke::logical(
                        KeyCode::Tab,
                        Modifiers {
                            shift: backwards,
                            ..Default::default()
                        }
                    ),
                    repeat: false,
                },
                Default::default(),
            )
            .consumed
        );
        assert_eq!(tree.focused(), Some(expected));
        assert!(tree.layers().contains(popup));
        assert!(!tree.set_focus_in(root, unrelated_item));
    }
}

#[test]
fn a_mount_modal_replaces_the_surface_scrim_only_inside_the_mount() {
    let mut tree = UiTree::new();
    let viewport = Rect::new(0.0, 0.0, 240.0, 180.0);
    let mount_bounds = Rect::new(30.0, 30.0, 100.0, 100.0);
    let root = boxed(&mut tree, None, viewport);
    let lower = boxed(&mut tree, Some(root), viewport);
    let mount = boxed(&mut tree, Some(lower), mount_bounds);
    let upper = boxed(&mut tree, Some(mount), Rect::new(40.0, 40.0, 40.0, 40.0));
    let lifetime = std::sync::Arc::new(());
    tree.set_mount_interaction_limits(mount, std::sync::Arc::downgrade(&lifetime), 4, 4)
        .unwrap();
    tree.open_layer(
        root,
        layer(lower, LayerKind::Modal).with(|layer| {
            layer.scrim_color = Color::from_linear(0.0, 0.0, 0.0, 0.4);
        }),
    )
    .unwrap();
    let mut child = layer(upper, LayerKind::Modal).with(|layer| {
        layer.anchor = Some(mount);
        layer.parent_layer = Some(lower);
        layer.scrim_color = Color::from_linear(0.0, 0.0, 0.0, 0.2);
    });
    tree.open_layer(root, child).unwrap();

    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let mut draw = DrawList::new();
    for (presence, expected_inside) in [(1.0, 0.2), (0.5, 0.3), (0.0, 0.4)] {
        child.scrim_opacity = presence;
        tree.update_open_layer(root, child).unwrap();
        extract_draw_list(&tree, root, &mut text, &mut cache, 1.0, &mut draw);
        for (point, expected) in [([50.0, 50.0], expected_inside), ([20.0, 20.0], 0.4)] {
            let backdrop = draw
                .commands()
                .iter()
                .filter_map(|command| match command {
                    DrawCmd::SdfQuad {
                        bounds,
                        fill,
                        opacity,
                        ..
                    } if bounds.contains(point[0], point[1]) => Some(1.0 - fill.a * opacity),
                    _ => None,
                })
                .product::<f32>();
            assert!(
                (1.0 - backdrop - expected).abs() < 1e-6,
                "{presence} at {point:?}"
            );
        }
    }
}

#[test]
fn modal_scrim_follows_entrance_exit_and_swipe_presence() {
    use fret_core::UiValue;
    use fret_core::behaviors::{KeyframeTrack, MotionProperty};

    let viewport = Rect::new(0.0, 0.0, 240.0, 180.0);
    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, viewport);
    let background = boxed(&mut tree, Some(root), Rect::new(0.0, 0.0, 30.0, 30.0));
    let lower = boxed(&mut tree, None, Rect::new(40.0, 40.0, 160.0, 110.0));
    let upper = boxed(&mut tree, None, Rect::new(70.0, 70.0, 100.0, 60.0));
    let lower_fill = Color::from_srgb8(240, 180, 40, 255);
    tree.node_mut(lower)
        .unwrap()
        .edit_style(|style| style.background = lower_fill)
        .unwrap();
    let layer = |id, alpha, blur| {
        Layer::new(id, LayerKind::Modal).with(|layer| {
            layer.scrim_color = Color::from_linear(0.0, 0.0, 0.0, alpha);
            layer.backdrop_blur = blur;
        })
    };
    let lower_layer = layer(lower, 0.25, 4.0);
    let mut upper_layer = layer(upper, 0.75, 12.0);
    let animation = |from, to| Animation {
        tracks: vec![
            KeyframeTrack::new(
                MotionProperty::Opacity,
                vec![(0.0, UiValue::I64(from)), (1.0, UiValue::I64(to))],
            )
            .unwrap(),
        ],
        ..Animation::default()
    };
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let mut draw = DrawList::new();
    let mut scrim = |tree: &UiTree, alpha: f32, blur: f32| {
        extract_draw_list(tree, root, &mut text, &mut cache, 1.0, &mut draw);
        let colors: Vec<_> = draw
            .commands()
            .iter()
            .filter_map(|command| match command {
                DrawCmd::SdfQuad {
                    bounds,
                    fill,
                    opacity,
                    ..
                } if *bounds == viewport => Some((*fill, *opacity)),
                _ => None,
            })
            .collect();
        let radii: Vec<_> = draw
            .commands()
            .iter()
            .filter_map(|command| match command {
                DrawCmd::BackdropBlur {
                    radius, opacity, ..
                } => Some((*radius, *opacity)),
                _ => None,
            })
            .collect();
        let composed = 1.0
            - colors
                .iter()
                .map(|(color, opacity)| 1.0 - color.a * opacity)
                .product::<f32>();
        assert!((composed - alpha).abs() < 1e-6);
        assert_eq!(
            radii
                .iter()
                .map(|(radius, opacity)| radius * opacity)
                .sum::<f32>(),
            blur
        );
        if alpha == 0.0 {
            assert!(colors.is_empty());
        }
        if blur == 0.0 {
            assert!(radii.is_empty());
        }
        if alpha == 0.25
            && tree.layers().contains(lower)
            && tree.layers().contains(upper)
            && !tree.pseudo_state(upper).contains(PseudoState::EXITING)
        {
            let panel = draw.commands().iter().position(|command| {
                matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == lower_fill)
            }).unwrap();
            assert!(draw.commands()[..panel].iter().any(|command| {
                matches!(command, DrawCmd::SdfQuad { bounds, fill, .. } if *bounds == viewport && fill.a == 0.25)
            }));
        }
    };
    assert!(tree.set_focus_in(root, background));
    tree.open_layer(root, lower_layer).unwrap();
    tree.set_animation(lower, Some(animation(0, 1)));
    scrim(&tree, 0.0, 0.0);
    let _ = tree.tick_animations(0.5);
    scrim(&tree, 0.125, 2.0);
    let _ = tree.tick_animations(0.5);
    scrim(&tree, 0.25, 4.0);

    tree.open_layer(root, upper_layer).unwrap();
    tree.set_animation(upper, Some(animation(0, 1)));
    scrim(&tree, 0.25, 4.0);
    let _ = tree.tick_animations(0.5);
    scrim(&tree, 0.5, 8.0);
    let _ = tree.tick_animations(0.5);
    scrim(&tree, 0.75, 12.0);
    upper_layer.scrim_opacity = 0.5;
    assert!(tree.update_open_layer(root, upper_layer).unwrap());
    scrim(&tree, 0.5, 8.0);
    upper_layer.scrim_opacity = 1.0;
    assert!(tree.update_open_layer(root, upper_layer).unwrap());

    tree.set_exit_animation(upper, Some(std::sync::Arc::new(animation(1, 0))));
    assert!(tree.retire_layer(upper));
    assert_eq!(tree.active_modal_for(root, background).unwrap().root, lower);
    assert_eq!(tree.focused(), Some(lower));
    assert_ne!(tree.hit_test(root, [80.0, 80.0]), Some(upper));
    scrim(&tree, 0.75, 12.0);
    let _ = tree.tick_animations(0.5);
    scrim(&tree, 0.5, 8.0);
    let _ = tree.tick_animations(0.5);
    scrim(&tree, 0.25, 4.0);

    tree.set_exit_animation(lower, Some(std::sync::Arc::new(animation(1, 0))));
    assert!(tree.retire_layer(lower));
    assert!(tree.active_modal_for(root, background).is_none());
    assert_eq!(tree.focused(), Some(background));
    assert_eq!(tree.hit_test(root, [10.0, 10.0]), Some(background));
    let _ = tree.tick_animations(0.5);
    scrim(&tree, 0.125, 2.0);
    let _ = tree.tick_animations(0.5);
    scrim(&tree, 0.0, 0.0);

    tree.set_reduced_motion(true);
    tree.open_layer(root, lower_layer).unwrap();
    tree.set_animation(lower, Some(animation(0, 1)));
    scrim(&tree, 0.25, 4.0);
    assert!(tree.retire_layer(lower));
    scrim(&tree, 0.0, 0.0);
}
