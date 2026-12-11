use std::{num::NonZeroU32, sync::Arc};

use fret_core::{
    ActionId, ChangeSource, ClockDomain, EventKind, NodeId, NodeKind, NodeStyle, PseudoState,
    SeatId, UiAction, UiTree, WakeDemand,
    behaviors::{
        Animation, AnimationDirection, AnimationFill, AnimationIterations, AnimationMarker, Curve,
        KeyframeTrack, Layer, LayerKind, MarkerEvent, MotionProperty, TransitionSpec,
    },
    diagnostics::{WakeSource, WakeSourceKind},
    layout::Display,
    semantics::{SemanticsFlags, SemanticsNode},
};
use fret_render::{BlendMode, Color};

fn timeline(property: MotionProperty, from: f64, to: f64) -> Animation {
    Animation {
        tracks: vec![
            KeyframeTrack::new(property, vec![(0.0, from.into()), (1.0, to.into())]).unwrap(),
        ],
        ..Animation::default()
    }
}

fn emit_at(offset: f32, action: ActionId) -> AnimationMarker {
    AnimationMarker {
        offset,
        event: MarkerEvent::Emit(action),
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
fn critically_damped_color_transition_sanitizes_all_channels() {
    let mut tree = UiTree::new();
    let node = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.background = Color::WHITE),
    );
    tree.set_transitions(
        node,
        &[(
            MotionProperty::Background,
            TransitionSpec {
                duration: 1.0,
                curve: Curve::Spring {
                    response: 0.5,
                    damping: 1.0,
                },
            },
        )],
    );
    for a in [1.0, f32::NAN] {
        tree.node_mut(node)
            .unwrap()
            .edit_style(|style| {
                style.background =
                    Color::from_linear(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, a);
            })
            .unwrap();
        assert!(tree.tick_animations(0.125));
        assert!(
            tree.style(node)
                .unwrap()
                .background
                .to_array()
                .into_iter()
                .all(f32::is_finite)
        );
        let _ = tree.tick_animations(10.0);
        assert_eq!(
            tree.style(node).unwrap().background,
            if a.is_finite() {
                Color::BLACK
            } else {
                Color::TRANSPARENT
            }
        );
    }
}

#[test]
fn real_timeline_wakes_once_at_the_delay_boundary() {
    for exiting in [false, true] {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        let now = 5_000_000_000;
        let deadline_ns = now + 500_000_000;
        tree.sample_frame_time(now);
        let delayed = Animation {
            delay: 0.5,
            ..timeline(MotionProperty::Opacity, 1.0, 0.0)
        };
        if exiting {
            tree.set_exit_animation(node, Some(Arc::new(delayed)));
            assert!(tree.start_exit(node));
        } else {
            tree.set_animation(node, Some(delayed));
        }
        assert!(tree.animation_running(node));
        assert!(!tree.has_active_animations());
        tree.sample_frame_time(now + 250_000_000);
        assert!(tree.tick_animations_for_frame(1, 0.25));
        assert!(tree.tick_animations_for_frame(1, 0.25));
        for sampled in [now, now + 250_000_000, deadline_ns - 1] {
            assert_eq!(
                tree.surface_wake_demand(node, sampled).demand,
                WakeDemand::OneShotDeadline { deadline_ns }
            );
        }
        assert_eq!(
            tree.surface_wake_demand(node, deadline_ns).demand,
            WakeDemand::ContinuousFrame
        );
        tree.sample_frame_time(deadline_ns);
        assert!(tree.catch_up_animations(0.25, 0.0));
        assert_eq!(opacity(&tree, node), 1.0);
        assert_eq!(
            tree.surface_wake_demand(node, deadline_ns).demand,
            WakeDemand::ContinuousFrame
        );
        assert!(tree.tick_animations_domains(0.25, 0.0));
        assert_eq!(opacity(&tree, node), 0.75);
    }
}

#[test]
fn catch_up_advances_each_clock_before_the_new_tracks_exist() {
    let mut tree = UiTree::new();
    let [real, sim, new] = [(); 3].map(|_| tree.spawn(NodeKind::Box, NodeStyle::default()));
    tree.set_motion_clock_domain(sim, ClockDomain::Sim);
    tree.set_animation(real, Some(timeline(MotionProperty::Opacity, 0.0, 1.0)));
    tree.set_animation(
        sim,
        Some(Animation {
            delay: 0.125,
            ..timeline(MotionProperty::Opacity, 0.0, 1.0)
        }),
    );
    assert_eq!(
        tree.surface_wake_demand(sim, 0).demand,
        WakeDemand::ContinuousFrame
    );

    assert!(tree.catch_up_animations(0.5, 0.25));
    assert_eq!(opacity(&tree, real), 0.5);
    assert_eq!(opacity(&tree, sim), 0.125);
    tree.set_animation(new, Some(timeline(MotionProperty::Opacity, 0.25, 1.0)));
    assert!(tree.tick_animations_domains_for_frame(1, 0.0, 0.0));
    assert_eq!(opacity(&tree, new), 0.25);
    assert_eq!(opacity(&tree, real), 0.5);
    assert_eq!(opacity(&tree, sim), 0.125);
}

#[test]
fn marker_budget_is_shared_across_catch_up_and_publication_in_one_epoch() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_animation(
        node,
        Some(Animation {
            markers: vec![emit_at(0.5, ActionId(1)); 2048],
            ..Animation::default()
        }),
    );
    assert!(tree.catch_up_animations(0.5, 0.0));
    assert_eq!(tree.drain_actions().count(), 1024);
    assert!(tree.tick_animations_domains_for_frame(1, 0.0, 0.0));
    assert_eq!(tree.drain_actions().count(), 0);
    assert!(tree.tick_animations_domains_for_frame(1, 0.5, 0.5));
    assert_eq!(tree.drain_actions().count(), 0);
    let _ = tree.tick_animations_domains_for_frame(2, 0.0, 0.0);
    assert_eq!(tree.drain_actions().count(), 1024);
}

#[test]
fn frozen_and_hidden_delays_reanchor_without_continuous_frames() {
    for frozen in [true, false] {
        let mut tree = UiTree::new();
        let parent = tree.spawn(NodeKind::Box, NodeStyle::default());
        let node = tree
            .spawn_child(parent, NodeKind::Box, NodeStyle::default())
            .unwrap();
        tree.sample_frame_time(0);
        tree.set_animation(
            node,
            Some(Animation {
                delay: 1.0,
                iterations: AnimationIterations::Infinite,
                ..timeline(MotionProperty::Opacity, 0.0, 1.0)
            }),
        );
        tree.sample_frame_time(250_000_000);
        let _ = tree.tick_animations(0.25);
        if frozen {
            tree.freeze_motion_samples(node);
        } else {
            tree.set_control_hidden(parent, true);
        }
        tree.sample_frame_time(3_000_000_000);
        assert_eq!(
            tree.surface_wake_demand(parent, 3_000_000_000).demand,
            WakeDemand::Parked
        );
        if frozen {
            tree.resume_motion_samples(node);
        } else {
            tree.set_control_hidden(parent, false);
        }
        for now in [3_000_000_000, 3_500_000_000] {
            assert_eq!(
                tree.surface_wake_demand(parent, now).demand,
                WakeDemand::OneShotDeadline {
                    deadline_ns: 3_750_000_000
                }
            );
        }
    }
}

#[test]
fn a_single_zero_stop_exit_can_fade_in_from_an_invisible_live_sample() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popover = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.opacity = 0.0),
    );
    tree.open_layer(root, Layer::new(popover, LayerKind::Popover))
        .unwrap();
    tree.set_exit_animation(
        popover,
        Some(Arc::new(Animation {
            tracks: vec![
                KeyframeTrack::new(MotionProperty::Opacity, vec![(0.0, 1.0.into())]).unwrap(),
            ],
            ..Animation::default()
        })),
    );
    assert!(tree.retire_layer(popover));
    assert!(tree.tick_animations(0.001));
    assert!(opacity(&tree, popover) < 1.0 / 255.0);
    assert!(tree.layers().contains(popover));
    assert!(tree.tick_animations(0.499));
    assert!((0.49..0.51).contains(&opacity(&tree, popover)));
    assert!(tree.tick_animations(0.51));
    assert!(!tree.layers().contains(popover));
}

#[test]
fn exit_retirement_keeps_destination_masks_and_inline_slots() {
    for slot in [false, true] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let popover = tree.spawn(NodeKind::Box, NodeStyle::default());
        let (kind, style) = if slot {
            (NodeKind::RenderSlot { id: 1 }, NodeStyle::default())
        } else {
            (
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.background = Color::WHITE;
                    style.blend_mode = BlendMode::DstIn;
                }),
            )
        };
        tree.spawn_child(popover, kind, style).unwrap();
        tree.open_layer(root, Layer::new(popover, LayerKind::Popover))
            .unwrap();
        tree.set_exit_animation(
            popover,
            Some(Arc::new(Animation {
                tracks: vec![
                    KeyframeTrack::new(
                        MotionProperty::Opacity,
                        vec![(0.0, 1.0.into()), (0.1, 0.002.into())],
                    )
                    .unwrap(),
                ],
                ..Animation::default()
            })),
        );
        assert!(tree.retire_layer(popover));
        assert!(tree.tick_animations(0.2));
        assert_eq!(opacity(&tree, popover), 0.002);
        assert!(tree.layers().contains(popover));
        assert!(tree.tick_animations(0.9));
        assert!(!tree.layers().contains(popover));
    }
}

#[test]
fn completed_entrance_registration_allows_invisible_exit_retirement() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popover = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(root, Layer::new(popover, LayerKind::Popover))
        .unwrap();
    tree.set_animation(
        popover,
        Some(Animation {
            duration: 0.1,
            ..timeline(MotionProperty::Opacity, 0.0, 1.0)
        }),
    );
    let _ = tree.tick_animations(0.2);
    assert!(!tree.animation_running(popover));
    tree.set_exit_animation(
        popover,
        Some(Arc::new(Animation {
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::Opacity,
                    vec![(0.0, 1.0.into()), (0.1, 0.0.into())],
                )
                .unwrap(),
            ],
            ..Animation::default()
        })),
    );
    assert!(tree.retire_layer(popover));
    assert!(tree.tick_animations(0.2));
    assert!(!tree.layers().contains(popover));
}

#[test]
fn switching_to_real_time_anchors_the_remaining_delay() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.sample_frame_time(1_000_000_000);
    tree.set_motion_clock_domain(node, ClockDomain::Sim);
    tree.set_animation(
        node,
        Some(Animation {
            delay: 1.0,
            ..timeline(MotionProperty::Opacity, 0.0, 1.0)
        }),
    );
    let now = 5_000_000_000;
    tree.sample_frame_time(now);
    assert!(tree.catch_up_animations(4.0, 0.25));
    tree.set_motion_clock_domain(node, ClockDomain::Real);
    assert_eq!(
        tree.surface_wake_demand(node, now).demand,
        WakeDemand::OneShotDeadline {
            deadline_ns: now + 750_000_000,
        }
    );
}

#[test]
fn an_invisible_exit_tail_completes_its_branch_epoch_at_effective_opacity() {
    let mut tree = UiTree::new();
    let parent = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.opacity = 0.5),
    );
    let node = tree
        .spawn_child(parent, NodeKind::Box, NodeStyle::default())
        .unwrap();
    tree.set_event_actions(node, &[(EventKind::AnimationEnd, ActionId(1))]);
    tree.set_exit_animation(
        node,
        Some(Arc::new(timeline(MotionProperty::Opacity, 1.0, 0.0))),
    );
    assert!(tree.start_branch_exit(node));
    let epoch = tree.transition_epoch(node).unwrap();
    assert!(tree.tick_animations(0.99));
    assert!(tree.animation_running(node));
    assert!(tree.tick_animations(0.004));
    assert!(opacity(&tree, node) > 1.0 / 255.0);
    assert!(!tree.animation_running(node));
    assert_eq!(
        tree.surface_wake_demand(parent, 1_000_000_000).demand,
        WakeDemand::Parked
    );
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::Trigger {
            action: ActionId(1),
            ..
        }]
    ));
    assert_eq!(tree.finish_branch_exit(node), Some(epoch));
    assert_eq!(tree.finish_branch_exit(node), None);
}

#[test]
fn an_opacity_only_exit_transition_retires_its_invisible_tail() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_event_actions(node, &[(EventKind::TransitionEnd, ActionId(2))]);
    tree.set_exit_transition(node, true);
    assert!(tree.start_branch_exit(node));
    opacity_transition(&mut tree, node);
    tree.node_mut(node).unwrap().set_opacity(0.0).unwrap();
    tree.finish_exit_transition(node);
    assert!(tree.tick_animations(0.995));
    assert!(tree.animation_running(node));
    assert!(tree.tick_animations(0.002));
    assert_eq!(opacity(&tree, node), 0.0);
    assert!(!tree.animation_running(node));
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::Trigger {
            action: ActionId(2),
            ..
        }]
    ));
    assert!(tree.finish_branch_exit(node).is_some());
}

#[test]
fn an_exit_keeps_future_visibility_markers_and_unrelated_descendant_motion() {
    for (visibility, marker, independent) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        let mut exit = timeline(MotionProperty::Opacity, 1.0, 0.0);
        if visibility {
            exit.tracks = vec![
                KeyframeTrack::new(
                    MotionProperty::Opacity,
                    vec![(0.0, 1.0.into()), (0.5, 0.0.into()), (1.0, 1.0.into())],
                )
                .unwrap(),
            ];
        }
        if marker {
            exit.markers.push(emit_at(1.0, ActionId(2)));
        }
        if independent {
            let child = tree
                .spawn_child(node, NodeKind::Box, NodeStyle::default())
                .unwrap();
            tree.set_animation(
                child,
                Some(Animation {
                    duration: 2.0,
                    ..timeline(MotionProperty::Opacity, 1.0, 0.0)
                }),
            );
        }
        tree.set_exit_animation(node, Some(Arc::new(exit)));
        assert!(tree.start_branch_exit(node));
        assert!(tree.tick_animations(if visibility { 0.5 } else { 0.998 }));
        assert!(opacity(&tree, node) < 1.0 / 255.0);
        assert!(tree.animation_running(node));
        assert!(tree.tick_animations(0.5));
        if visibility {
            assert_eq!(opacity(&tree, node), 1.0);
        }
        if marker {
            assert!(matches!(
                tree.pending_actions(),
                [UiAction::Trigger {
                    action: ActionId(2),
                    ..
                }]
            ));
        }
    }
}

#[test]
fn hidden_repeating_animation_stops_waking_and_resumes_from_its_sample() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let container = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let spinner = tree
        .spawn_child(container, NodeKind::Box, NodeStyle::default())
        .unwrap();
    tree.set_animation(
        spinner,
        Some(Animation {
            iterations: AnimationIterations::Infinite,
            ..timeline(MotionProperty::Opacity, 0.0, 1.0)
        }),
    );
    let wake = WakeSource {
        kind: WakeSourceKind::RepeatingAnimation,
        node: Some(spinner),
    };
    let set_hidden = |tree: &mut UiTree, target, semantic, hidden: bool| {
        let mut node = tree.node_mut(target).unwrap();
        if semantic {
            node.set_semantics(hidden.then(|| {
                SemanticsNode::default().with(|semantics| semantics.flags = SemanticsFlags::HIDDEN)
            }))
            .unwrap();
        } else {
            node.edit_style(|style| {
                style.display = if hidden { Display::None } else { Display::Flex }
            })
            .unwrap();
        }
    };

    assert!(tree.tick_animations(0.125));
    for (target, semantic, sample) in [
        (spinner, false, 0.125),
        (container, false, 0.25),
        (container, true, 0.375),
    ] {
        assert!(tree.has_active_animations());
        assert!(tree.active_wake_sources(surface).contains(&wake));
        assert_eq!(
            tree.surface_wake_demand(surface, 0).demand,
            WakeDemand::ContinuousFrame
        );
        assert_eq!(opacity(&tree, spinner), sample);

        set_hidden(&mut tree, target, semantic, true);
        assert!(!tree.has_active_animations());
        assert!(!tree.active_wake_sources(surface).contains(&wake));
        assert_eq!(
            tree.surface_wake_demand(surface, 0).demand,
            WakeDemand::Parked
        );
        assert!(tree.animation_running(spinner));
        tree.clear_dirty();
        assert!(!tree.tick_animations(10.5));
        assert!(tree.dirty_nodes().is_empty());
        assert_eq!(opacity(&tree, spinner), sample);

        set_hidden(&mut tree, target, semantic, false);
        assert!(tree.has_active_animations());
        assert!(tree.active_wake_sources(surface).contains(&wake));
        assert_eq!(opacity(&tree, spinner), sample);
        assert!(tree.tick_animations(0.125));
        assert_eq!(opacity(&tree, spinner), sample + 0.125);
    }
}

#[test]
fn a_hidden_repeating_track_does_not_block_a_finite_track_on_the_same_node() {
    let mut tree = UiTree::new();
    let node = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.display = Display::None),
    );
    set_track(
        &mut tree,
        node,
        "repeat",
        Some(Animation {
            iterations: AnimationIterations::Infinite,
            ..timeline(MotionProperty::Opacity, 0.0, 1.0)
        }),
    );
    set_track(
        &mut tree,
        node,
        "finite",
        Some(timeline(MotionProperty::TranslateX, 0.0, 20.0)),
    );
    tree.clear_dirty();

    assert!(tree.has_active_animations());
    assert_eq!(
        tree.active_wake_sources(node),
        [WakeSource {
            kind: WakeSourceKind::Animation,
            node: Some(node),
        }]
    );
    assert!(tree.tick_animations(0.5));
    assert_eq!(tree.transform(node).unwrap().translate[0], 10.0);
    assert_eq!(opacity(&tree, node), 0.0);
    let _ = tree.tick_animations(0.5);
    assert!(!tree.has_active_animations());
    assert!(tree.animation_running(node));
    assert!(!tree.tick_animations(0.5));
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
fn restarting_a_track_keeps_its_priority_below_a_later_track() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    let (start, end) = (ActionId(1), ActionId(2));
    let lower = Animation {
        markers: vec![emit_at(0.0, start), emit_at(1.0, end)],
        ..timeline(MotionProperty::Opacity, 0.0, 1.0)
    };
    let restart = |tree: &mut UiTree| {
        tree.restart_animation_track(
            node,
            Some("lower"),
            lower.clone(),
            ChangeSource::Programmatic,
            SeatId::PRIMARY,
            false,
        );
        let mut actions = tree.drain_actions();
        assert!(
            matches!(actions.next(), Some(UiAction::Trigger { action, .. }) if action == start)
        );
        assert!(actions.next().is_none());
    };
    restart(&mut tree);
    set_track(
        &mut tree,
        node,
        "upper",
        Some(Animation {
            duration: 4.0,
            ..timeline(MotionProperty::Opacity, 0.75, 0.75)
        }),
    );
    let _ = tree.tick_animations(0.75);

    restart(&mut tree);
    let _ = tree.tick_animations(0.25);
    assert_eq!(opacity(&tree, node), 0.75);
    assert!(tree.pending_actions().is_empty());
    let _ = tree.tick_animations(0.75);
    let mut actions = tree.drain_actions();
    assert!(matches!(actions.next(), Some(UiAction::Trigger { action, .. }) if action == end));
    assert!(actions.next().is_none());
    drop(actions);

    restart(&mut tree);
    assert_eq!(opacity(&tree, node), 0.75);
    set_track(&mut tree, node, "upper", None);
    assert_eq!(opacity(&tree, node), 0.0);
}

#[test]
fn an_essential_restart_blends_only_its_first_iteration_under_reduced_motion() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_reduced_motion(true);
    let animation = Animation {
        essential: true,
        delay: 0.25,
        iterations: AnimationIterations::Count(NonZeroU32::new(2).unwrap()),
        ..timeline(MotionProperty::Opacity, 0.25, 0.75)
    };
    let restart = |tree: &mut UiTree| {
        tree.restart_animation_track(
            node,
            None,
            animation.clone(),
            ChangeSource::Programmatic,
            SeatId::PRIMARY,
            false,
        );
    };

    restart(&mut tree);
    assert_eq!(opacity(&tree, node), 1.0);
    let _ = tree.tick_animations(0.75);
    assert_eq!(opacity(&tree, node), 0.5);

    restart(&mut tree);
    for (step, sample) in [(0.125, 0.5), (0.125, 0.5), (0.5, 0.625), (0.5, 0.25)] {
        let _ = tree.tick_animations(step);
        assert_eq!(opacity(&tree, node), sample);
    }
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
fn delayed_exit_honors_backwards_fill_without_starting_early() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    let start = ActionId(1);
    tree.set_event_actions(node, &[(fret_core::EventKind::AnimationStart, start)]);
    tree.set_exit_animation(
        node,
        Some(Arc::new(Animation {
            delay: 0.5,
            fill: AnimationFill::Backwards,
            ..timeline(MotionProperty::Opacity, 0.25, 0.75)
        })),
    );

    assert!(tree.start_exit(node));
    assert_eq!(opacity(&tree, node), 0.25);
    let _ = tree.tick_animations(0.25);
    assert_eq!(opacity(&tree, node), 0.25);
    assert!(tree.pending_actions().is_empty());
    let _ = tree.tick_animations(0.25);
    assert_eq!(opacity(&tree, node), 0.25);
    assert!(
        matches!(tree.drain_actions().collect::<Vec<_>>().as_slice(), [
        UiAction::Trigger { action, .. }
    ] if *action == start)
    );
    let _ = tree.tick_animations(0.5);
    assert_eq!(opacity(&tree, node), 0.5);
    assert!(tree.animation_running(node));
    let _ = tree.tick_animations(0.5);
    assert!(!tree.animation_running(node));
}

#[test]
fn delayed_exit_freezes_the_interrupted_pose_until_its_own_clock_starts() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_animation(node, Some(timeline(MotionProperty::Opacity, 0.0, 1.0)));
    let _ = tree.tick_animations(0.5);
    assert_eq!(opacity(&tree, node), 0.5);
    tree.set_exit_animation(
        node,
        Some(Arc::new(Animation {
            delay: 0.5,
            ..timeline(MotionProperty::Opacity, 1.0, 0.0)
        })),
    );

    assert!(tree.start_exit(node));
    assert_eq!(opacity(&tree, node), 0.5);
    for dt in [0.25, 0.25] {
        let _ = tree.tick_animations(dt);
        assert_eq!(opacity(&tree, node), 0.5);
    }
    let _ = tree.tick_animations(0.5);
    assert_eq!(opacity(&tree, node), 0.25);
}

#[test]
fn zero_duration_snaps_at_the_delay_boundary() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    let (start, marker, end) = (ActionId(1), ActionId(2), ActionId(3));
    tree.set_event_actions(
        node,
        &[
            (fret_core::EventKind::AnimationStart, start),
            (fret_core::EventKind::AnimationEnd, end),
        ],
    );
    tree.set_animation(
        node,
        Some(Animation {
            duration: 0.0,
            delay: 0.5,
            fill: AnimationFill::Both,
            markers: vec![AnimationMarker {
                offset: 0.0,
                event: MarkerEvent::Emit(marker),
            }],
            ..timeline(MotionProperty::Opacity, 0.25, 0.75)
        }),
    );
    assert_eq!(opacity(&tree, node), 0.25);
    let _ = tree.tick_animations(0.25);
    assert_eq!(opacity(&tree, node), 0.25);
    assert!(tree.pending_actions().is_empty());
    let _ = tree.tick_animations(0.25);
    assert_eq!(opacity(&tree, node), 0.75);
    assert!(
        tree.drain_actions()
            .map(|event| match event {
                UiAction::Trigger { action, .. } => action,
                unexpected => panic!("unexpected event {unexpected:?}"),
            })
            .eq([start, marker, end])
    );
    assert!(!tree.has_active_animations());
}

#[test]
fn authored_reverse_directions_sample_delay_turns_and_finite_fill() {
    for (direction, turns, expected) in [
        (
            AnimationDirection::Reverse,
            2,
            [0.75, 0.625, 0.75, 0.625, 0.25],
        ),
        (
            AnimationDirection::AlternateReverse,
            2,
            [0.75, 0.625, 0.25, 0.375, 0.75],
        ),
        (
            AnimationDirection::AlternateReverse,
            3,
            [0.75, 0.625, 0.25, 0.375, 0.25],
        ),
    ] {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.set_animation(
            node,
            Some(Animation {
                delay: 0.5,
                fill: AnimationFill::Both,
                iterations: AnimationIterations::Count(NonZeroU32::new(turns).unwrap()),
                direction,
                ..timeline(MotionProperty::Opacity, 0.25, 0.75)
            }),
        );
        assert_eq!(opacity(&tree, node), expected[0]);
        for (dt, sample) in [0.5, 0.25, 0.75, 0.25, turns as f32 - 1.25]
            .into_iter()
            .zip([
                expected[0],
                expected[1],
                expected[2],
                expected[3],
                expected[4],
            ])
        {
            let _ = tree.tick_animations(dt);
            assert_eq!(opacity(&tree, node), sample, "{direction:?}, {turns}");
        }
        assert!(!tree.has_active_animations());
    }
}

#[test]
fn placed_reverse_entrance_holds_its_initial_pose_until_its_delay_elapses() {
    use fret_core::{
        EventKind,
        behaviors::PlacementTarget,
        layout::{LayoutPass, ViewportMetrics},
    };

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popup = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    tree.park_layer(popup).unwrap();
    tree.set_event_actions(popup, &[(EventKind::AnimationStart, ActionId(1))]);
    tree.defer_animation(
        popup,
        Animation {
            delay: 0.5,
            direction: AnimationDirection::Reverse,
            fill: AnimationFill::Forwards,
            ..timeline(MotionProperty::Opacity, 0.25, 0.75)
        },
        ChangeSource::Programmatic,
        SeatId::PRIMARY,
    );
    tree.open_layer(
        root,
        Layer::new(popup, LayerKind::Popover).with(|layer| {
            layer.placement_target = Some(PlacementTarget::ViewportCenter);
        }),
    )
    .unwrap();

    let _ = tree.tick_animations(0.75);
    assert!(tree.pending_actions().is_empty());
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 200.0])));
    assert_eq!(opacity(&tree, popup), 0.75);
    let _ = tree.tick_animations(0.25);
    assert_eq!(opacity(&tree, popup), 0.75);
    assert!(tree.pending_actions().is_empty());
    let _ = tree.tick_animations(0.5);
    assert_eq!(opacity(&tree, popup), 0.625);
    assert!(matches!(
        tree.drain_actions().next(),
        Some(UiAction::Trigger {
            action: ActionId(1),
            ..
        })
    ));
    let _ = tree.tick_animations(0.75);
    assert_eq!(opacity(&tree, popup), 0.25);
}

#[test]
fn placement_keeps_the_restart_origin_and_rearms_the_entrance_on_reopen() {
    use fret_core::{
        CueId, HapticKind,
        behaviors::PlacementTarget,
        input::CueSpec,
        layout::{LayoutPass, ViewportMetrics},
    };

    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popup = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let layer = Layer::new(popup, LayerKind::Popover).with(|layer| {
        layer.placement_target = Some(PlacementTarget::ViewportCenter);
    });
    let (entrance, end) = (ActionId(1), ActionId(2));
    let (opener_seat, restart_seat) = (SeatId(1), SeatId(2));
    tree.park_layer(popup).unwrap();
    tree.set_cue_capacity(4);
    tree.defer_animation_track(
        popup,
        Some("entrance"),
        Animation {
            markers: vec![emit_at(0.0, entrance)],
            ..Animation::default()
        },
        ChangeSource::Programmatic,
        SeatId::PRIMARY,
    );
    tree.restart_animation_track(
        popup,
        Some("pulse"),
        Animation {
            markers: vec![
                AnimationMarker {
                    offset: 0.0,
                    event: MarkerEvent::Cue(CueSpec {
                        cue: CueId("pulse".into()),
                        haptic: HapticKind::Light,
                        param: None,
                    }),
                },
                emit_at(1.0, end),
            ],
            ..Animation::default()
        },
        ChangeSource::Gamepad,
        restart_seat,
        true,
    );

    let viewport = ViewportMetrics::new([200.0, 200.0]);
    let assert_action = |tree: &mut UiTree, expected| {
        let mut actions = tree.drain_actions();
        assert!(
            matches!(actions.next(), Some(UiAction::Trigger { action, seat, .. }) if (action, seat) == expected)
        );
        assert!(actions.next().is_none());
    };
    for first_open in [true, false] {
        tree.set_deferred_animation_origin(popup, ChangeSource::Gamepad, opener_seat);
        tree.open_layer(surface, layer).unwrap();
        assert!(!tree.animation_running(popup));
        let _ = tree.tick_animations(0.25);
        assert!(tree.pending_actions().is_empty());
        assert_eq!(tree.drain_cues().len(), 0);
        tree.layout(LayoutPass::new(viewport));
        assert_action(&mut tree, (entrance, opener_seat));
        if first_open {
            let [cue] = tree.drain_cues().collect::<Vec<_>>().try_into().unwrap();
            assert_eq!((cue.seat, cue.haptic), (restart_seat, HapticKind::Light));
        }
        let _ = tree.tick_animations(1.0);
        if first_open {
            assert_action(&mut tree, (end, restart_seat));
        }
        assert!(tree.pending_actions().is_empty());
        assert_eq!(tree.drain_cues().len(), 0);
        assert!(tree.close_layer(popup));
    }
}

#[test]
fn a_restart_drops_pending_output_when_its_seat_generation_retires() {
    use fret_core::{
        CueId, EventKind, HapticKind, behaviors::ControllerGlyphFamily, input::CueSpec,
    };

    for (deferred, delay) in [(false, 0.5), (true, 0.0)] {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        let seat = SeatId(2);
        let (start, end) = (ActionId(1), ActionId(2));
        let cue = MarkerEvent::Cue(CueSpec {
            cue: CueId("pulse".into()),
            haptic: HapticKind::Light,
            param: None,
        });
        let animation = Animation {
            delay,
            markers: vec![
                AnimationMarker {
                    offset: 0.0,
                    event: cue.clone(),
                },
                AnimationMarker {
                    offset: 1.0,
                    event: cue,
                },
                emit_at(1.0, ActionId(3)),
            ],
            ..Animation::default()
        };
        tree.set_event_actions(
            node,
            &[
                (EventKind::AnimationStart, start),
                (EventKind::AnimationEnd, end),
            ],
        );
        tree.set_cue_capacity(1);
        let restart = |tree: &mut UiTree| {
            tree.restart_animation_track(
                node,
                None,
                animation.clone(),
                ChangeSource::Gamepad,
                seat,
                deferred,
            );
        };
        let reconnect = |tree: &mut UiTree| {
            tree.set_controller_glyph_family_for_seat(seat, ControllerGlyphFamily::Xbox);
        };
        reconnect(&mut tree);
        restart(&mut tree);
        tree.disconnect_gamepad_seat(seat);
        reconnect(&mut tree);
        tree.start_deferred_animation(node);
        let _ = tree.tick_animations(1.5);
        assert!(tree.pending_actions().is_empty());
        assert_eq!(tree.drain_cues().len(), 0);
        assert!(!tree.animation_running(node));

        restart(&mut tree);
        tree.start_deferred_animation(node);
        let _ = tree.tick_animations(1.5);
        assert!(
            matches!(tree.drain_actions().collect::<Vec<_>>().as_slice(),
            [UiAction::Trigger { action, seat: origin, .. }] if *action == start && *origin == seat)
        );
        let [cue] = tree.drain_cues().collect::<Vec<_>>().try_into().unwrap();
        assert_eq!((cue.seat, cue.haptic), (seat, HapticKind::Light));
        assert!(tree.animation_running(node));

        tree.disconnect_gamepad_seat(seat);
        if deferred {
            tree.set_reduced_motion(true);
        } else {
            let _ = tree.tick_animations(0.0);
        }
        assert!(tree.pending_actions().is_empty());
        assert_eq!(tree.drain_cues().len(), 0);
        assert!(!tree.animation_running(node));
    }
}

#[test]
fn alternate_reverse_markers_keep_time_and_source_order_at_turns() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    set_track(
        &mut tree,
        node,
        "markers",
        Some(Animation {
            direction: AnimationDirection::AlternateReverse,
            iterations: AnimationIterations::Count(NonZeroU32::new(2).unwrap()),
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
    let assert_actions = |tree: &mut UiTree, expected: &[u32]| {
        assert!(
            tree.drain_actions()
                .map(|event| match event {
                    UiAction::Trigger {
                        action,
                        seat: SeatId(2),
                        ..
                    } => action,
                    unexpected => panic!("unexpected event {unexpected:?}"),
                })
                .eq(expected.iter().copied().map(ActionId))
        );
    };
    assert_actions(&mut tree, &[5]);
    let _ = tree.tick_animations(1.0);
    assert_actions(&mut tree, &[3, 4, 2, 1]);
    let _ = tree.tick_animations(1.0);
    assert_actions(&mut tree, &[2, 3, 4, 5]);
}

#[test]
fn reverse_exit_blends_from_live_and_reopen_rewinds_without_completion() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popup = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let layer = Layer::new(popup, LayerKind::Popover);
    tree.open_layer(surface, layer).unwrap();
    tree.node_mut(popup).unwrap().set_opacity(0.75).unwrap();
    tree.set_event_actions(popup, &[(fret_core::EventKind::AnimationEnd, ActionId(1))]);
    tree.set_exit_animation(
        popup,
        Some(Arc::new(Animation {
            direction: AnimationDirection::Reverse,
            ..timeline(MotionProperty::Opacity, 0.0, 1.0)
        })),
    );

    assert!(tree.start_exit(popup));
    assert_eq!(opacity(&tree, popup), 0.75);
    let _ = tree.tick_animations(0.5);
    assert_eq!(opacity(&tree, popup), 0.375);
    tree.cancel_exit(popup);
    assert_eq!(opacity(&tree, popup), 0.375);
    let _ = tree.tick_animations(0.5);
    assert_eq!(opacity(&tree, popup), 0.75);
    assert!(tree.layers().contains(popup));
    assert!(tree.pending_actions().is_empty());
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
