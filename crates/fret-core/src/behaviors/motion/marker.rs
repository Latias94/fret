use crate::{
    ActionId, ChangeSource, NodeId, SeatId, UiTree,
    input::{CueSpec, CueTrigger},
};

use super::Animation;

/// A cue or action emitted when the playhead crosses a normalized keyframe offset.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationMarker {
    /// Normalized offset in `0..=1` at which the marker is delivered.
    pub offset: f32,
    /// Output queued when playback reaches this offset.
    pub event: MarkerEvent,
}

/// Host-facing output associated with an animation marker.
#[derive(Debug, Clone, PartialEq)]
pub enum MarkerEvent {
    /// Queues a cue such as a sound or haptic effect.
    Cue(CueSpec),
    /// Queues an action with the animation's node and input origin.
    Emit(ActionId),
}

// Bound catch-up work across all active timelines, including very short infinite animations.
const MARKER_BUDGET: usize = 1024;

#[derive(Debug, Clone, Copy)]
pub(super) struct MarkerBudget {
    remaining: usize,
    first: Option<NodeId>,
    cue_blocked: bool,
    encountered_backpressure: bool,
    real_dt: f32,
    real_start: f32,
}

impl Default for MarkerBudget {
    fn default() -> Self {
        Self::for_frame(0.0)
    }
}

impl MarkerBudget {
    pub(super) fn for_frame(real_dt: f32) -> Self {
        Self {
            remaining: MARKER_BUDGET,
            first: None,
            cue_blocked: false,
            encountered_backpressure: false,
            real_dt,
            real_start: 0.0,
        }
    }

    pub(super) fn sample_interval(&mut self, real_start: f32, real_dt: f32) {
        self.real_start = real_start;
        self.real_dt = real_dt;
    }

    pub(super) fn record_external(&mut self, emitted: bool) {
        if emitted {
            self.remaining -= 1;
        } else {
            self.block_cues();
        }
    }

    fn block_cues(&mut self) {
        self.cue_blocked = true;
        self.encountered_backpressure = true;
    }

    pub(super) fn saturated(&self) -> bool {
        self.remaining == 0 || self.cue_blocked
    }

    pub(super) fn resume_cues(&mut self) {
        self.cue_blocked = false;
    }

    pub(super) fn rotate_after(&self) -> Option<NodeId> {
        // Move the first contender to the end after a saturated frame.
        self.first
            .filter(|_| self.remaining == 0 || self.encountered_backpressure)
    }
}

pub(super) struct MarkerWindow {
    elapsed: f64,
    before: f64,
    delta: f64,
}

impl MarkerWindow {
    pub(super) fn new(elapsed: f64, before: f64, delta: f64) -> Self {
        Self {
            elapsed,
            before,
            delta,
        }
    }

    fn subframe_offset_s(&self, crossing: f64, budget: &MarkerBudget) -> f32 {
        if self.delta == 0.0 {
            return 0.0;
        }
        let fraction = (crossing - self.before) / self.delta;
        if fraction < 0.0 {
            0.0
        } else {
            budget.real_start + fraction.min(1.0) as f32 * budget.real_dt
        }
    }
}

fn marker_time(iteration: f64, descending: bool, marker: &AnimationMarker) -> f64 {
    let offset = f64::from(marker.offset);
    iteration + if descending { 1.0 - offset } else { offset }
}

#[derive(Debug)]
enum MarkerResume {
    Crossing { iteration: f64, next: usize },
    Snap { next: usize },
}

#[derive(Debug)]
pub(super) struct MarkerCursor {
    through: f64,
    resume: Option<MarkerResume>,
    reversed: bool,
}

impl MarkerCursor {
    pub(super) fn new(elapsed: f64, animation: &Animation) -> Self {
        Self {
            // At a zero start time the markers at offset zero have not fired yet.
            through: if elapsed == 0.0 {
                -1.0
            } else {
                animation.normalized_time(elapsed)
            },
            resume: None,
            reversed: false,
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.resume.is_some()
    }

    pub(super) fn snapping(&self) -> bool {
        matches!(self.resume, Some(MarkerResume::Snap { .. }))
    }

    pub(super) fn reposition(&mut self, elapsed: f64, animation: &Animation, reversed: bool) {
        self.through = animation.normalized_time(elapsed);
        self.resume = None;
        self.reversed = reversed;
    }

    pub(super) fn set_direction(&mut self, elapsed: f64, animation: &Animation, reversed: bool) {
        if self.reversed != reversed {
            self.reposition(elapsed, animation, reversed);
        }
    }
}

impl Animation {
    pub(super) fn has_remaining_exit_markers(&self, cursor: &MarkerCursor) -> bool {
        if cursor.pending() {
            return true;
        }
        let last = self.iteration_count() - 1.0;
        let backwards = self.direction.reversed(last);
        let marker = if backwards {
            self.markers.first()
        } else {
            self.markers.last()
        };
        marker.is_some_and(|marker| marker_time(last, backwards, marker) > cursor.through)
    }

    pub(super) fn valid_markers(&self) -> bool {
        self.markers.iter().all(|m| (0.0..=1.0).contains(&m.offset))
            && self
                .markers
                .windows(2)
                .all(|pair| pair[0].offset <= pair[1].offset)
    }

    fn pending_terminal_start(&self, cursor: &MarkerCursor) -> Option<usize> {
        if let Some(MarkerResume::Snap { next }) = cursor.resume {
            return Some(next);
        }
        if cursor.reversed {
            return None;
        }

        let last = self.iteration_count() - 1.0;
        // A reversed alternating iteration starts at the previous iteration's turn.
        let iteration =
            if last > 0.0 && self.direction.alternates() && self.direction.reversed(last) {
                last - 1.0
            } else {
                last
            };
        let descending = self.direction.reversed(iteration);
        let crossing = if descending {
            iteration
        } else {
            iteration + 1.0
        };
        if cursor.through >= crossing {
            return None;
        }
        if let Some(MarkerResume::Crossing {
            iteration: queued,
            next,
        }) = cursor.resume
        {
            if queued > iteration {
                return None;
            }
            if queued == iteration {
                if self.markers[next].offset == 1.0 {
                    return Some(next);
                }
                if descending {
                    return None;
                }
            }
        }
        Some(self.markers.partition_point(|marker| marker.offset < 1.0))
    }

    pub(super) fn queue_snap_emits(
        &self,
        tree: &mut UiTree,
        id: NodeId,
        (source_kind, seat): (ChangeSource, SeatId),
        cursor: &mut MarkerCursor,
        budget: &mut MarkerBudget,
    ) {
        let first = self.pending_terminal_start(cursor);
        cursor.through = self.iteration_count();
        cursor.resume = None;
        let end = self.markers.len();
        let Some(first) = first.filter(|&first| first < end) else {
            return;
        };
        budget.first.get_or_insert(id);
        // Bound the scan even when cues are interleaved with terminal actions.
        let next = first + (end - first).min(budget.remaining);
        for marker in &self.markers[first..next] {
            if let MarkerEvent::Emit(action) = marker.event {
                tree.emit_trigger(id, action, None, source_kind, seat);
            }
        }
        budget.remaining -= next - first;
        if next < end {
            cursor.resume = Some(MarkerResume::Snap { next });
        }
    }

    pub(super) fn queue_markers(
        &self,
        tree: &mut UiTree,
        id: NodeId,
        origin: (ChangeSource, SeatId),
        window: MarkerWindow,
        cursor: &mut MarkerCursor,
        budget: &mut MarkerBudget,
    ) {
        let before = cursor.through;
        let after = self.normalized_time(window.elapsed);
        let reversed = cursor.reversed;
        if self.markers.is_empty()
            || if reversed {
                before <= after
            } else {
                before >= after
            }
        {
            return;
        }
        let (lower, upper) = (before.min(after), before.max(after));
        let count = self.iteration_count();
        let alternate = self.direction.alternates();
        let first_iteration = before.max(0.0).floor().min(count - 1.0);
        let (mut iteration, mut resume) = match cursor.resume.take() {
            Some(MarkerResume::Crossing { iteration, next }) => (iteration, Some(next)),
            _ => (first_iteration, None),
        };
        let mut point = None;
        let mut emit = |first: usize, end: usize, iteration, descending| {
            if first >= end {
                return first;
            }
            budget.first.get_or_insert(id);
            let next = first + (end - first).min(budget.remaining);
            for (index, marker) in self.markers[first..next].iter().enumerate() {
                let queued = match &marker.event {
                    MarkerEvent::Cue(cue) => {
                        let point = *point.get_or_insert_with(|| tree.center(id));
                        let crossing =
                            marker_time(iteration, descending, marker) * f64::from(self.duration);
                        tree.try_emit_cue_spec(
                            id,
                            CueTrigger::AnimationMarker,
                            origin,
                            point,
                            cue,
                            window.subframe_offset_s(crossing, budget),
                        )
                    }
                    MarkerEvent::Emit(action) => {
                        tree.emit_trigger(id, *action, None, origin.0, origin.1);
                        true
                    }
                };
                if !queued {
                    budget.block_cues();
                    return first + index;
                }
                budget.remaining -= 1;
            }
            next
        };
        while iteration >= 0.0
            && iteration < count
            && iteration <= upper
            && iteration + 1.0 >= lower
        {
            let descending = self.direction.reversed(iteration);
            let time = |marker: &AnimationMarker| marker_time(iteration, descending, marker);
            let before_window = |marker: &AnimationMarker| {
                let time = time(marker);
                time < lower
                    || !reversed && time == lower
                    || alternate && iteration > 0.0 && time == iteration
            };
            let after_window = |marker: &AnimationMarker| {
                let time = time(marker);
                time > upper || reversed && time == upper
            };
            let (first, mut end) = if descending {
                (
                    self.markers.partition_point(after_window),
                    self.markers
                        .partition_point(|marker| !before_window(marker)),
                )
            } else {
                (
                    self.markers.partition_point(before_window),
                    self.markers.partition_point(|marker| !after_window(marker)),
                )
            };
            if descending != reversed {
                if let Some(index) = resume {
                    let offset = self.markers[index].offset;
                    end = self.markers[..end].partition_point(|marker| marker.offset <= offset);
                }
                while first < end {
                    let offset = self.markers[end - 1].offset;
                    let group = first
                        + self.markers[first..end].partition_point(|marker| marker.offset < offset);
                    // Cross offsets in reverse, retaining source order within each one.
                    let next = emit(resume.take().unwrap_or(group), end, iteration, descending);
                    if next < end {
                        cursor.resume = Some(MarkerResume::Crossing { iteration, next });
                        return;
                    }
                    end = group;
                }
            } else {
                let next = emit(resume.take().unwrap_or(first), end, iteration, descending);
                if next < end {
                    cursor.resume = Some(MarkerResume::Crossing { iteration, next });
                    return;
                }
            }
            let next = iteration + if reversed { -1.0 } else { 1.0 };
            if next == iteration {
                break;
            }
            iteration = next;
        }
        cursor.through = after;
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use crate::{ClockDomain, CueId, EventKind, HapticKind, UiAction};

    use super::*;
    use crate::behaviors::{AnimationDirection, AnimationIterations};

    fn cue(name: &str) -> CueSpec {
        CueSpec {
            cue: CueId(name.into()),
            haptic: HapticKind::None,
            param: None,
        }
    }

    #[test]
    fn cues_report_real_subframe_time_for_delayed_scaled_and_reversed_playback() {
        let mut tree = UiTree::new();
        let id = tree.spawn(crate::NodeKind::Box, Default::default());
        tree.set_motion_clock_domain(id, ClockDomain::Sim);
        tree.set_cue_capacity(4);
        tree.set_cue(id, CueTrigger::Click, Some(cue("immediate")));
        assert!(tree.emit_cue(
            id,
            CueTrigger::Click,
            ChangeSource::Programmatic,
            SeatId::PRIMARY,
            [0.0; 2]
        ));
        assert_eq!(tree.drain_cues().next().unwrap().subframe_offset_s, 0.0);

        let animation = Animation {
            delay: 0.125,
            duration: 0.5,
            markers: vec![
                AnimationMarker {
                    offset: 0.25,
                    event: MarkerEvent::Cue(cue("quarter")),
                },
                AnimationMarker {
                    offset: 1.0,
                    event: MarkerEvent::Cue(cue("end")),
                },
            ],
            ..Animation::default()
        };
        tree.set_animation(id, Some(animation.clone()));
        assert!(tree.set_animation_playback_rate(id, None, 2.0));
        assert!(tree.tick_animations_domains(0.25, 0.0));
        assert!(tree.drain_cues().next().is_none());
        assert!(!tree.tick_animations_domains(0.25, 0.5));
        let offsets: Vec<_> = tree.drain_cues().map(|cue| cue.subframe_offset_s).collect();
        assert_eq!(offsets, [0.0625, 0.15625]);

        tree.restart_animation_track(
            id,
            None,
            animation,
            ChangeSource::Programmatic,
            SeatId::PRIMARY,
            false,
        );
        assert!(tree.seek_animation(id, None, 0.375));
        assert!(tree.set_animation_playback_rate(id, None, -2.0));
        let _ = tree.tick_animations_domains(0.125, 0.25);
        let mut cues = tree.drain_cues();
        let cue = cues.next().unwrap();
        assert_eq!(cue.cue.0.as_str(), "quarter");
        assert_eq!(cue.subframe_offset_s, 0.0625);
        assert!(cues.next().is_none());
    }

    #[test]
    fn a_retried_cue_uses_zero_when_its_crossing_is_in_an_earlier_frame() {
        let mut tree = UiTree::new();
        let id = tree.spawn(crate::NodeKind::Box, Default::default());
        tree.set_cue_capacity(1);
        tree.set_animation(
            id,
            Some(Animation {
                markers: vec![
                    AnimationMarker {
                        offset: 0.25,
                        event: MarkerEvent::Cue(cue("first")),
                    },
                    AnimationMarker {
                        offset: 0.5,
                        event: MarkerEvent::Cue(cue("second")),
                    },
                ],
                ..Animation::default()
            }),
        );
        assert!(tree.tick_animations(0.75));
        assert_eq!(tree.drain_cues().next().unwrap().subframe_offset_s, 0.25);
        assert!(tree.tick_animations(0.125));
        let retried = tree.drain_cues().next().unwrap();
        assert_eq!(retried.cue.0.as_str(), "second");
        assert_eq!(retried.subframe_offset_s, 0.0);
    }

    #[test]
    fn invalid_subframe_offsets_use_zero() {
        let mut tree = UiTree::new();
        let id = tree.spawn(crate::NodeKind::Box, Default::default());
        tree.set_cue_capacity(1);
        let marker = MarkerEvent::Cue(cue("marker"));
        for offset in [f32::NAN, f32::INFINITY, -0.125] {
            assert!(tree.emit_motion_marker_at(
                id,
                (ChangeSource::Programmatic, SeatId::PRIMARY),
                &marker,
                offset,
            ));
            assert_eq!(tree.drain_cues().next().unwrap().subframe_offset_s, 0.0);
        }
    }

    #[test]
    fn reduced_motion_delivers_only_the_last_pending_terminal_crossing() {
        use AnimationDirection::*;

        for (direction, iterations, elapsed, pending) in [
            (Normal, u32::MAX, 0.25, true),
            (Reverse, 1, 0.25, false),
            (Alternate, 2, 0.75, true),
            (Alternate, 2, 1.25, false),
            (AlternateReverse, 2, 1.25, true),
        ] {
            let mut tree = UiTree::new();
            let id = tree.spawn(crate::NodeKind::Box, Default::default());
            let terminal = ActionId(2);
            tree.set_animation(
                id,
                Some(Animation {
                    direction,
                    iterations: AnimationIterations::Count(NonZeroU32::new(iterations).unwrap()),
                    markers: vec![
                        AnimationMarker {
                            offset: 0.5,
                            event: MarkerEvent::Emit(ActionId(1)),
                        },
                        AnimationMarker {
                            offset: 1.0,
                            event: MarkerEvent::Emit(terminal),
                        },
                    ],
                    ..Animation::default()
                }),
            );
            let _ = tree.tick_animations(elapsed);
            drop(tree.drain_actions());

            tree.set_reduced_motion(true);
            let actions = tree.drain_actions().collect::<Vec<_>>();
            assert_eq!(actions.len(), usize::from(pending), "{direction:?}");
            if pending {
                assert!(
                    matches!(actions[0], UiAction::Trigger { action, .. } if action == terminal)
                );
            }
            assert!(!tree.animation_running(id));
        }
    }

    #[test]
    fn a_snap_resumes_terminal_emits_in_source_order_with_the_existing_budget() {
        let mut tree = UiTree::new();
        let id = tree.spawn(crate::NodeKind::Box, Default::default());
        let seat = SeatId(7);
        let end = ActionId(1);
        tree.set_event_actions(id, &[(EventKind::AnimationEnd, end)]);
        tree.set_cue_capacity(1);
        let expected = (0..2 * MARKER_BUDGET as u32 + 2)
            .map(|index| ActionId(index + 10))
            .collect::<Vec<_>>();
        let mut markers = expected
            .iter()
            .map(|&action| AnimationMarker {
                offset: 1.0,
                event: MarkerEvent::Emit(action),
            })
            .collect::<Vec<_>>();
        markers.insert(
            MARKER_BUDGET,
            AnimationMarker {
                offset: 1.0,
                event: MarkerEvent::Cue(CueSpec {
                    cue: CueId("terminal".into()),
                    haptic: HapticKind::Light,
                    param: None,
                }),
            },
        );
        tree.set_animation_for_seat(
            id,
            Some(Animation {
                markers,
                ..Animation::default()
            }),
            ChangeSource::Gamepad,
            seat,
        );
        let delivered = |tree: &mut UiTree| {
            tree.drain_actions()
                .map(|event| match event {
                    UiAction::Trigger {
                        source,
                        action,
                        payload: None,
                        source_kind: ChangeSource::Gamepad,
                        seat: origin,
                        ..
                    } if source == id && origin == seat => action,
                    _ => panic!("unexpected action {event:?}"),
                })
                .collect::<Vec<_>>()
        };

        assert!(tree.tick_animations(1.0));
        assert_eq!(delivered(&mut tree), expected[..MARKER_BUDGET]);

        tree.set_reduced_motion(true);
        let delivered_before_resume = 2 * MARKER_BUDGET - 1;
        assert_eq!(
            delivered(&mut tree),
            expected[MARKER_BUDGET..delivered_before_resume]
        );
        assert!(tree.has_active_animations());

        tree.set_reduced_motion(false);
        assert!(
            delivered(&mut tree)
                .into_iter()
                .eq(expected[delivered_before_resume..]
                    .iter()
                    .copied()
                    .chain([end]))
        );
        assert!(tree.drain_cues().next().is_none());
        assert!(!tree.animation_running(id));
    }

    #[test]
    fn retiring_an_occupant_discards_queued_and_pending_snap_emits() {
        let mut tree = UiTree::new();
        let id = tree.spawn(crate::NodeKind::Box, Default::default());
        tree.set_reduced_motion(true);
        tree.set_animation(
            id,
            Some(Animation {
                markers: vec![
                    AnimationMarker {
                        offset: 1.0,
                        event: MarkerEvent::Emit(ActionId(1)),
                    };
                    MARKER_BUDGET + 1
                ],
                ..Animation::default()
            }),
        );
        assert_eq!(tree.pending_actions().len(), MARKER_BUDGET);
        assert!(tree.animation_running(id));

        assert!(tree.retire_occupant(id).is_some());
        let _ = tree.tick_animations(0.0);
        assert!(tree.pending_actions().is_empty());
        assert!(!tree.animation_running(id));
    }

    #[test]
    fn large_steps_through_short_infinite_timelines_keep_marker_work_bounded() {
        for dt in [5.0, 60.0] {
            let mut tree = UiTree::new();
            let id = tree.spawn(crate::NodeKind::Box, Default::default());
            tree.set_animation(
                id,
                Some(Animation {
                    duration: 0.000001,
                    iterations: AnimationIterations::Infinite,
                    direction: AnimationDirection::Alternate,
                    markers: vec![AnimationMarker {
                        offset: 0.0,
                        event: MarkerEvent::Emit(ActionId(7)),
                    }],
                    ..Animation::default()
                }),
            );
            assert_eq!(tree.drain_actions().len(), 1);
            assert!(tree.tick_animations(dt));
            assert_eq!(tree.drain_actions().len(), MARKER_BUDGET);
            assert!(tree.tick_animations(0.0));
            assert_eq!(tree.drain_actions().len(), MARKER_BUDGET);
        }
    }

    #[test]
    fn exhausted_budget_resumes_equal_offset_markers_before_animation_end() {
        let mut tree = UiTree::new();
        let id = tree.spawn(crate::NodeKind::Box, Default::default());
        let (turn, end, zero) = (ActionId(1), ActionId(2), ActionId(3));
        tree.set_event_actions(id, &[(EventKind::AnimationEnd, end)]);
        let coincident: Vec<_> = (0..MARKER_BUDGET as u32 + 2)
            .map(|i| ActionId(i + 10))
            .collect();
        let markers = std::iter::once((0.0, zero))
            .chain(coincident.iter().map(|&action| (0.5, action)))
            .chain(std::iter::once((1.0, turn)))
            .map(|(offset, action)| AnimationMarker {
                offset,
                event: MarkerEvent::Emit(action),
            })
            .collect();
        tree.set_animation(
            id,
            Some(Animation {
                iterations: AnimationIterations::Count(NonZeroU32::new(2).unwrap()),
                direction: AnimationDirection::Alternate,
                markers,
                ..Animation::default()
            }),
        );
        assert_eq!(tree.drain_actions().len(), 1);

        let expected = coincident
            .iter()
            .copied()
            .chain([turn])
            .chain(coincident.iter().copied())
            .chain([zero, end])
            .collect::<Vec<_>>();
        for (frame, chunk) in expected.chunks(MARKER_BUDGET).enumerate() {
            let _ = tree.tick_animations(if frame == 0 { 2.0 } else { 0.0 });
            let actions = tree
                .drain_actions()
                .map(|action| match action {
                    UiAction::Trigger { action, .. } => action,
                    _ => panic!("unexpected action {action:?}"),
                })
                .collect::<Vec<_>>();
            assert_eq!(actions.len(), chunk.len());
            assert_eq!(actions, chunk);
            assert_eq!(
                tree.has_active_animations(),
                (frame + 1) * MARKER_BUDGET < expected.len()
            );
        }
    }

    #[test]
    fn a_full_cue_queue_defers_timeline_markers_and_their_following_actions() {
        let mut tree = UiTree::new();
        let id = tree.spawn(crate::NodeKind::Box, Default::default());
        let seat = SeatId(1);
        let marker_action = ActionId(1);
        let end_action = ActionId(2);
        tree.set_event_actions(id, &[(EventKind::AnimationEnd, end_action)]);
        tree.set_cue_capacity(MARKER_BUDGET);
        tree.set_cue(
            id,
            CueTrigger::AnimationStart,
            Some(CueSpec {
                cue: CueId("start".into()),
                haptic: HapticKind::None,
                param: None,
            }),
        );
        let markers = (0..MARKER_BUDGET)
            .map(|index| AnimationMarker {
                offset: 0.5,
                event: MarkerEvent::Cue(CueSpec {
                    cue: CueId("marker".into()),
                    haptic: HapticKind::Light,
                    param: Some(index as f32),
                }),
            })
            .chain([AnimationMarker {
                offset: 0.5,
                event: MarkerEvent::Emit(marker_action),
            }])
            .collect();
        tree.set_animation_for_seat(
            id,
            Some(Animation {
                markers,
                ..Animation::default()
            }),
            ChangeSource::Gamepad,
            seat,
        );

        assert!(tree.tick_animations(1.0));
        assert!(tree.has_active_animations());
        assert!(tree.pending_actions().is_empty());
        {
            let mut cues = tree.drain_cues();
            assert_eq!(cues.len(), MARKER_BUDGET);
            assert_eq!(cues.next().unwrap().trigger, CueTrigger::AnimationStart);
            for (index, cue) in cues.enumerate() {
                assert_eq!(cue.trigger, CueTrigger::AnimationMarker);
                assert_eq!(cue.param, Some(index as f32));
                assert_eq!(cue.seat, seat);
            }
        }

        let _ = tree.tick_animations(0.0);
        assert!(!tree.has_active_animations());
        let [cue] = tree.drain_cues().collect::<Vec<_>>().try_into().unwrap();
        assert_eq!(cue.param, Some((MARKER_BUDGET - 1) as f32));
        assert_eq!(cue.seat, seat);
        let actions = tree.drain_actions().map(|action| match action {
            UiAction::Trigger { action, .. } => action,
            _ => panic!("unexpected action {action:?}"),
        });
        assert!(actions.eq([marker_action, end_action]));
    }

    #[test]
    fn a_backlogged_infinite_timeline_yields_to_later_players() {
        let mut tree = UiTree::new();
        let infinite = tree.spawn(crate::NodeKind::Box, Default::default());
        let later = [(ActionId(2), SeatId(1)), (ActionId(3), SeatId(2))].map(|(action, seat)| {
            (
                tree.spawn(crate::NodeKind::Box, Default::default()),
                action,
                seat,
            )
        });
        assert!(infinite < later[0].0 && later[0].0 < later[1].0);
        tree.set_animation(
            infinite,
            Some(Animation {
                duration: 0.000001,
                iterations: AnimationIterations::Infinite,
                markers: vec![AnimationMarker {
                    offset: 0.5,
                    event: MarkerEvent::Emit(ActionId(1)),
                }],
                ..Animation::default()
            }),
        );
        for (id, action, seat) in later {
            tree.set_animation_for_seat(
                id,
                Some(Animation {
                    markers: vec![AnimationMarker {
                        offset: 1.0,
                        event: MarkerEvent::Emit(action),
                    }],
                    ..Animation::default()
                }),
                ChangeSource::Gamepad,
                seat,
            );
        }

        assert!(tree.tick_animations(1.0));
        assert_eq!(tree.drain_actions().len(), MARKER_BUDGET);
        assert!(tree.tick_animations(0.0));
        let mut actions = tree.drain_actions();
        assert_eq!(actions.len(), MARKER_BUDGET);
        for (id, expected, seat) in later {
            assert!(matches!(actions.next(), Some(UiAction::Trigger {
                source, action, seat: origin, ..
            }) if source == id && action == expected && origin == seat));
        }
    }
}
