use crate::{
    ActionId, ChangeSource, NodeId, SeatId, UiTree,
    input::{CueSpec, CueTrigger},
};

use super::{Animation, AnimationDirection, AnimationIterations};

/// A cue or action emitted when the playhead crosses a normalized keyframe offset.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationMarker {
    pub offset: f32,
    pub event: MarkerEvent,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MarkerEvent {
    Cue(CueSpec),
    Emit(ActionId),
}

// Bound catch-up work across all active timelines, including very short infinite animations.
const MARKER_BUDGET: usize = 1024;

pub(super) struct MarkerBudget {
    remaining: usize,
    first: Option<NodeId>,
    cue_blocked: bool,
}

impl Default for MarkerBudget {
    fn default() -> Self {
        Self {
            remaining: MARKER_BUDGET,
            first: None,
            cue_blocked: false,
        }
    }
}

impl MarkerBudget {
    pub(super) fn saturated(&self) -> bool {
        self.remaining == 0 || self.cue_blocked
    }

    pub(super) fn rotate_after(&self) -> Option<NodeId> {
        // Move the first contender to the end after a saturated frame.
        self.first.filter(|_| self.saturated())
    }
}

#[derive(Debug)]
pub(super) struct MarkerCursor {
    through: f64,
    resume: Option<(f64, usize)>,
    reversed: bool,
}

impl MarkerCursor {
    pub(super) fn new(elapsed: f64, duration: f32) -> Self {
        Self {
            // At a zero start time the markers at offset zero have not fired yet.
            through: if elapsed == 0.0 {
                -1.0
            } else {
                elapsed / f64::from(duration)
            },
            resume: None,
            reversed: false,
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.resume.is_some()
    }

    pub(super) fn reposition(&mut self, elapsed: f64, duration: f32, reversed: bool) {
        self.through = elapsed / f64::from(duration);
        self.resume = None;
        self.reversed = reversed;
    }

    pub(super) fn set_direction(&mut self, elapsed: f64, duration: f32, reversed: bool) {
        if self.reversed != reversed {
            self.reposition(elapsed, duration, reversed);
        }
    }
}

impl Animation {
    pub(super) fn valid_markers(&self) -> bool {
        self.markers.iter().all(|m| (0.0..=1.0).contains(&m.offset))
            && self
                .markers
                .windows(2)
                .all(|pair| pair[0].offset <= pair[1].offset)
    }

    pub(super) fn queue_markers(
        &self,
        tree: &mut UiTree,
        id: NodeId,
        (source_kind, seat): (ChangeSource, SeatId),
        elapsed: f64,
        cursor: &mut MarkerCursor,
        budget: &mut MarkerBudget,
    ) {
        let before = cursor.through;
        let after = elapsed / f64::from(self.duration);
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
        let count = match self.iterations {
            AnimationIterations::Count(count) => f64::from(count.get()),
            AnimationIterations::Infinite => f64::INFINITY,
        };
        let alternate = self.direction == AnimationDirection::Alternate;
        let first_iteration = before.max(0.0).floor().min(count - 1.0);
        let (mut iteration, mut resume) = cursor
            .resume
            .take()
            .map_or((first_iteration, None), |(iteration, index)| {
                (iteration, Some(index))
            });
        let mut point = None;
        let mut emit = |first: usize, end: usize| {
            if first >= end {
                return first;
            }
            budget.first.get_or_insert(id);
            let next = first + (end - first).min(budget.remaining);
            for (index, marker) in self.markers[first..next].iter().enumerate() {
                let queued = match &marker.event {
                    MarkerEvent::Cue(cue) => {
                        let point = *point.get_or_insert_with(|| tree.center(id));
                        tree.try_emit_cue_spec(
                            id,
                            CueTrigger::AnimationMarker,
                            source_kind,
                            seat,
                            point,
                            cue,
                        )
                    }
                    MarkerEvent::Emit(action) => {
                        tree.emit_trigger(id, *action, None, source_kind, seat);
                        true
                    }
                };
                if !queued {
                    budget.cue_blocked = true;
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
            let descending = alternate && iteration % 2.0 >= 1.0;
            let time = |marker: &AnimationMarker| {
                let offset = f64::from(marker.offset);
                iteration + if descending { 1.0 - offset } else { offset }
            };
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
                    let next = emit(resume.take().unwrap_or(group), end);
                    if next < end {
                        cursor.resume = Some((iteration, next));
                        return;
                    }
                    end = group;
                }
            } else {
                let next = emit(resume.take().unwrap_or(first), end);
                if next < end {
                    cursor.resume = Some((iteration, next));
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

    use crate::{CueId, EventKind, HapticKind, UiAction};

    use super::*;

    #[test]
    fn large_steps_through_short_infinite_timelines_keep_marker_work_bounded() {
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
        assert!(tree.tick_animations(60.0));
        assert_eq!(tree.drain_actions().len(), MARKER_BUDGET);
        assert!(tree.tick_animations(0.0));
        assert_eq!(tree.drain_actions().len(), MARKER_BUDGET);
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
