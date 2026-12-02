use std::sync::Arc;

use fret_core::{
    ActionId, ChangeSource, NodeId, NodeKind, NodeStyle, PseudoState, SeatId, UiAction, UiTree,
    behaviors::{
        Animation, AnimationFill, AnimationMarker, Curve, KeyframeTrack, Layer, LayerKind,
        MarkerEvent, MotionProperty, TransitionSpec,
    },
};

fn timeline(property: MotionProperty, from: f64, to: f64) -> Animation {
    Animation {
        tracks: vec![
            KeyframeTrack::new(property, vec![(0.0, from.into()), (1.0, to.into())]).unwrap(),
        ],
        ..Animation::default()
    }
}

fn opacity(tree: &UiTree, id: NodeId) -> f32 {
    tree.style(id).unwrap().opacity
}

fn set_track(tree: &mut UiTree, id: NodeId, name: &str, animation: Option<Animation>) {
    tree.set_animation_track_for_seat(id, Some(name), animation, ChangeSource::Gamepad, SeatId(2));
}

fn opacity_transition(tree: &mut UiTree, id: NodeId) {
    tree.set_transitions(
        id,
        &[(
            MotionProperty::Opacity,
            TransitionSpec {
                duration: 1.0,
                curve: Curve::Linear,
            },
        )],
    );
}

#[test]
fn starting_wakes_one_tick_for_the_marked_node_only() {
    let mut tree = UiTree::new();
    let participant = tree.spawn(NodeKind::Box, NodeStyle::default());
    let idle = tree.spawn(NodeKind::Box, NodeStyle::default());
    let removed = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.mark_starting(participant);
    tree.mark_starting(participant);
    tree.mark_starting(removed);
    let _ = tree.remove_subtree(removed);
    tree.mark_starting(removed);

    assert!(
        tree.pseudo_state(participant)
            .contains(PseudoState::STARTING)
    );
    assert!(!tree.pseudo_state(idle).contains(PseudoState::STARTING));
    assert!(tree.has_active_animations());
    assert!(tree.tick_animations(0.0));
    assert!(
        !tree
            .pseudo_state(participant)
            .contains(PseudoState::STARTING)
    );
    assert!(!tree.has_active_animations());
    assert!(!tree.tick_animations(0.0));
}

#[test]
fn transition_only_exit_waits_for_style_resolution_and_actual_motion() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popup = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let layer = Layer::new(popup, LayerKind::Popover);
    tree.open_layer(surface, layer).unwrap();
    tree.set_exit_transition(popup, true);

    assert!(tree.start_exit(popup));
    assert!(
        tree.pseudo_state(popup)
            .contains(PseudoState::ENDING | PseudoState::EXITING)
    );
    for _ in 0..3 {
        assert!(tree.tick_animations(0.25));
    }
    assert!(tree.layers().contains(popup));
    opacity_transition(&mut tree, popup);
    tree.node_mut(popup).unwrap().set_opacity(0.0).unwrap();
    tree.finish_exit_transition(popup);
    assert!(tree.tick_animations(0.5));
    assert_eq!(opacity(&tree, popup), 0.5);
    assert!(tree.animation_running(popup));
    let _ = tree.tick_animations(0.5);
    assert!(!tree.layers().contains(popup));
    assert!(
        !tree
            .pseudo_state(popup)
            .intersects(PseudoState::ENDING | PseudoState::EXITING)
    );
    assert!(!tree.animation_running(popup));
}

#[test]
fn reopening_retargets_a_transition_declared_only_while_ending() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popup = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let layer = Layer::new(popup, LayerKind::Popover);
    tree.open_layer(surface, layer).unwrap();
    tree.set_exit_transition(popup, true);
    assert!(tree.start_exit(popup));
    opacity_transition(&mut tree, popup);
    tree.node_mut(popup).unwrap().set_opacity(0.0).unwrap();
    tree.finish_exit_transition(popup);
    assert!(tree.tick_animations(0.5));

    tree.open_layer(surface, layer).unwrap();
    tree.set_transitions(popup, &[]);
    tree.node_mut(popup).unwrap().set_opacity(1.0).unwrap();
    assert_eq!(opacity(&tree, popup), 0.5);
    assert!(tree.tick_animations(0.5));
    assert_eq!(opacity(&tree, popup), 0.75);
    let _ = tree.tick_animations(0.5);
    assert_eq!(opacity(&tree, popup), 1.0);
    assert!(tree.layers().contains(popup));
    tree.node_mut(popup).unwrap().set_opacity(0.75).unwrap();
    assert_eq!(opacity(&tree, popup), 0.75);
    assert!(!tree.has_active_animations());
}

#[test]
fn a_keyframed_exit_holds_its_last_frame_until_ending_transitions_settle() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popup = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let layer = Layer::new(popup, LayerKind::Popover);
    tree.open_layer(surface, layer).unwrap();
    tree.set_exit_transition(popup, true);
    tree.set_exit_animation(
        popup,
        Some(Arc::new(Animation {
            duration: 0.5,
            ..timeline(MotionProperty::TranslateX, 0.0, 20.0)
        })),
    );
    assert!(tree.start_exit(popup));
    opacity_transition(&mut tree, popup);
    tree.node_mut(popup).unwrap().set_opacity(0.0).unwrap();
    tree.finish_exit_transition(popup);

    assert!(tree.tick_animations(0.5));
    assert!(tree.layers().contains(popup));
    assert_eq!(tree.transform(popup).unwrap().translate[0], 20.0);
    assert_eq!(opacity(&tree, popup), 0.5);
    let _ = tree.tick_animations(0.5);
    assert!(!tree.layers().contains(popup));
    assert!(tree.transform(popup).is_none());
    assert!(!tree.animation_running(popup));
}

#[test]
fn reopening_restores_an_ending_transition_that_settled_before_the_exit_timeline() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popup = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let layer = Layer::new(popup, LayerKind::Popover);
    tree.open_layer(surface, layer).unwrap();
    tree.set_exit_transition(popup, true);
    tree.set_exit_animation(
        popup,
        Some(Arc::new(Animation {
            duration: 2.0,
            ..timeline(MotionProperty::TranslateX, 0.0, 20.0)
        })),
    );
    assert!(tree.start_exit(popup));
    opacity_transition(&mut tree, popup);
    tree.node_mut(popup).unwrap().set_opacity(0.0).unwrap();
    tree.finish_exit_transition(popup);
    assert!(tree.tick_animations(1.0));
    assert_eq!(opacity(&tree, popup), 0.0);
    assert_eq!(tree.transform(popup).unwrap().translate[0], 10.0);

    tree.open_layer(surface, layer).unwrap();
    tree.set_transitions(popup, &[]);
    tree.node_mut(popup).unwrap().set_opacity(1.0).unwrap();
    assert_eq!(opacity(&tree, popup), 0.0);
    assert_eq!(tree.transform(popup).unwrap().translate[0], 10.0);
    assert!(tree.tick_animations(0.5));
    assert_eq!(opacity(&tree, popup), 0.5);
    assert_eq!(tree.transform(popup).unwrap().translate[0], 5.0);
    let _ = tree.tick_animations(0.5);
    assert_eq!(opacity(&tree, popup), 1.0);
    assert!(tree.transform(popup).is_none());
    assert!(tree.layers().contains(popup));
    assert!(!tree.has_active_animations());
}

#[test]
fn an_exit_only_layer_reopens_from_its_live_keyframe_sample() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popup = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let layer = Layer::new(popup, LayerKind::Popover);
    tree.set_exit_animation(
        popup,
        Some(Arc::new(timeline(MotionProperty::Opacity, 1.0, 0.0))),
    );
    tree.open_layer(surface, layer).unwrap();

    assert!(tree.start_exit(popup));
    assert!(tree.tick_animations(0.5));
    assert_eq!(opacity(&tree, popup), 0.5);
    tree.open_layer(surface, layer).unwrap();
    assert_eq!(opacity(&tree, popup), 0.5);
    assert!(
        !tree
            .pseudo_state(popup)
            .intersects(PseudoState::ENDING | PseudoState::EXITING)
    );
    assert!(tree.tick_animations(0.25));
    assert_eq!(opacity(&tree, popup), 0.75);
    let _ = tree.tick_animations(0.25);
    assert_eq!(opacity(&tree, popup), 1.0);
    assert!(tree.layers().contains(popup));
    assert!(!tree.has_active_animations());
}

#[test]
fn a_reused_node_reverses_its_keyframed_exit_without_emitting_completion() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_exit_animation(
        node,
        Some(Arc::new(timeline(MotionProperty::Opacity, 1.0, 0.0))),
    );
    tree.set_event_actions(node, &[(fret_core::EventKind::AnimationEnd, ActionId(1))]);
    assert!(tree.start_exit(node));
    assert!(tree.tick_animations(0.5));
    assert_eq!(opacity(&tree, node), 0.5);

    tree.cancel_exit(node);
    tree.node_mut(node).unwrap().set_opacity(1.0).unwrap();
    assert!(
        !tree
            .pseudo_state(node)
            .intersects(PseudoState::ENDING | PseudoState::EXITING)
    );
    assert_eq!(opacity(&tree, node), 0.5);
    assert!(tree.tick_animations(0.25));
    assert_eq!(opacity(&tree, node), 0.75);
    let _ = tree.tick_animations(0.25);
    assert_eq!(opacity(&tree, node), 1.0);
    assert!(!tree.animation_running(node));
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn named_tracks_compose_by_registration_order_and_restore_the_latest_base() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_animation(node, Some(timeline(MotionProperty::Opacity, 0.0, 1.0)));
    set_track(
        &mut tree,
        node,
        "shift",
        Some(Animation {
            delay: 0.25,
            ..timeline(MotionProperty::TranslateX, 0.0, 16.0)
        }),
    );
    set_track(
        &mut tree,
        node,
        "z-lower",
        Some(timeline(MotionProperty::Opacity, 0.25, 0.75)),
    );
    set_track(
        &mut tree,
        node,
        "a-upper",
        Some(timeline(MotionProperty::Opacity, 0.5, 1.0)),
    );
    assert_eq!(opacity(&tree, node), 0.5);
    assert!(tree.transform(node).is_none());

    assert!(tree.tick_animations(0.5));
    assert_eq!(opacity(&tree, node), 0.75);
    assert_eq!(tree.transform(node).unwrap().translate[0], 4.0);
    tree.node_mut(node).unwrap().set_opacity(0.875).unwrap();
    set_track(
        &mut tree,
        node,
        "z-lower",
        Some(timeline(MotionProperty::Opacity, 0.125, 0.625)),
    );
    assert_eq!(opacity(&tree, node), 0.75);
    set_track(&mut tree, node, "a-upper", None);
    assert_eq!(opacity(&tree, node), 0.125);
    set_track(&mut tree, node, "z-lower", None);
    assert_eq!(opacity(&tree, node), 0.5);
    assert!(tree.tick_animations(0.5));
    assert_eq!(opacity(&tree, node), 0.875);
    assert_eq!(tree.transform(node).unwrap().translate[0], 12.0);
    let _ = tree.tick_animations(0.25);
    assert!(tree.transform(node).is_none());
    assert!(!tree.has_active_animations());
}

#[test]
fn a_completed_forward_fill_survives_until_the_next_underlying_edit() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_animation(node, Some(timeline(MotionProperty::Opacity, 0.0, 1.0)));
    set_track(
        &mut tree,
        node,
        "fill",
        Some(Animation {
            duration: 0.25,
            fill: AnimationFill::Forwards,
            ..timeline(MotionProperty::Opacity, 0.25, 0.75)
        }),
    );
    let _ = tree.tick_animations(0.25);
    assert_eq!(opacity(&tree, node), 0.25);
    let _ = tree.tick_animations(0.75);
    assert_eq!(opacity(&tree, node), 0.75);
    tree.node_mut(node).unwrap().set_opacity(0.875).unwrap();
    assert_eq!(opacity(&tree, node), 0.875);
}

#[test]
fn pause_seek_and_signed_rate_apply_to_one_track() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_animation(node, Some(timeline(MotionProperty::TranslateX, 0.0, 8.0)));
    let track = Some("fade");
    set_track(
        &mut tree,
        node,
        "fade",
        Some(timeline(MotionProperty::Opacity, 0.0, 1.0)),
    );
    assert!(!tree.pause_animation(node, Some("missing")));
    assert!(tree.pause_animation(node, track));
    assert!(tree.seek_animation(node, track, 0.75));
    assert!(!tree.seek_animation(node, track, f32::INFINITY));
    assert!(tree.tick_animations(0.5));
    assert_eq!(opacity(&tree, node), 0.75);
    assert_eq!(tree.transform(node).unwrap().translate[0], 4.0);
    assert!(tree.set_animation_playback_rate(node, track, 0.0));
    assert!(tree.resume_animation(node, track));
    let _ = tree.tick_animations(0.5);
    assert_eq!(opacity(&tree, node), 0.75);
    assert!(!tree.has_active_animations());

    assert!(tree.set_animation_playback_rate(node, track, -2.0));
    assert!(!tree.set_animation_playback_rate(node, track, f32::NAN));
    assert!(tree.tick_animations(0.25));
    assert_eq!(opacity(&tree, node), 0.25);
    let _ = tree.tick_animations(0.125);
    assert_eq!(opacity(&tree, node), 1.0);
    assert!(!tree.animation_running(node));
}

#[test]
fn reverse_playback_emits_crossed_markers_in_order_and_seek_is_silent() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    set_track(
        &mut tree,
        node,
        "markers",
        Some(Animation {
            markers: [(0.0, 1), (0.25, 2), (0.75, 3), (0.75, 4), (1.0, 5)]
                .into_iter()
                .map(|(offset, action)| AnimationMarker {
                    offset,
                    event: MarkerEvent::Emit(ActionId(action)),
                })
                .collect(),
            ..Animation::default()
        }),
    );
    assert_eq!(tree.drain_actions().count(), 1);
    assert!(tree.seek_animation(node, Some("markers"), 1.0));
    assert!(tree.pending_actions().is_empty());
    assert!(tree.set_animation_playback_rate(node, Some("markers"), -1.0));
    let _ = tree.tick_animations(1.0);
    let actions: Vec<_> = tree
        .drain_actions()
        .map(|event| match event {
            UiAction::Trigger {
                action,
                seat: SeatId(2),
                ..
            } => action,
            unexpected => panic!("unexpected marker event {unexpected:?}"),
        })
        .collect();
    assert_eq!(
        actions,
        [ActionId(3), ActionId(4), ActionId(2), ActionId(1)]
    );
    assert!(!tree.has_active_animations());
}
