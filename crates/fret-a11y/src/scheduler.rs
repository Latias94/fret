use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use accesskit::{Node, Role};
use fret_core::{
    NodeId,
    semantics::{LiveAnnouncement, LiveRegion},
};

use crate::{ExposureIdentity, VirtualLive};

const SCROLL_INTERVAL: Duration = Duration::from_millis(100);
const VALUE_INTERVAL: Duration = Duration::from_millis(250);
const VALUE_STEP: f64 = 0.05;
const POLITE_INTERVAL: Duration = Duration::from_millis(1000);
const ASSERTIVE_INTERVAL: Duration = Duration::from_millis(400);

/// Publication policy for a controller's high-frequency semantic value.
/// Ordinary changes to the tree keep their discrete publication behavior.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum A11yValueUpdate {
    /// Withhold telemetry value changes until the target receives accessibility focus.
    #[default]
    OnFocusOnly,
    /// Publish a progress or scrub value every 250ms or after a change of 5% of its range.
    Progress,
    /// Publish the exact value the controller committed in the retained tree.
    Commit,
    /// Publish the exact value the controller restored in the retained tree.
    Cancel,
}

impl A11yValueUpdate {
    fn exact(self) -> bool {
        matches!(self, Self::Commit | Self::Cancel)
    }
}

/// Timing and intent for one call to [`crate::Accessibility::update_with_dt`].
#[derive(Debug, Default, Clone, Copy)]
pub struct A11yFrame<'a> {
    /// Elapsed time since the last timed call for this consumer and surface.
    pub dt: Duration,
    /// Report true during scroll motion and false on the settle frame.
    pub scrolling: bool,
    /// Scroll containers whose controllers move rows through retained transforms.
    /// Native retained scroll offset changes are detected directly.
    pub scroll_containers: &'a [NodeId],
    /// Opts a target's semantic value into a policy for its published incarnation.
    /// Commit and Cancel end that policy. Pass an empty slice when there are no new intents.
    pub values: &'a [(NodeId, A11yValueUpdate)],
}

/// Scroll timing for a native adapter's on-demand projection.
#[derive(Debug, Default, Clone, Copy)]
pub struct A11yScrollFrame {
    /// Elapsed time since the last tick for this consumer and surface.
    pub dt: Duration,
    /// Report true during scroll motion and false on its final settle.
    pub scrolling: bool,
}

#[derive(Debug)]
struct ValueState {
    identity: ExposureIdentity,
    policy: A11yValueUpdate,
    sent_at: Duration,
    pending: bool,
}

impl ValueState {
    fn ready(&self, now: Duration, focused: bool) -> bool {
        match self.policy {
            A11yValueUpdate::OnFocusOnly => focused && self.pending,
            A11yValueUpdate::Progress => self.pending && now - self.sent_at >= VALUE_INTERVAL,
            A11yValueUpdate::Commit | A11yValueUpdate::Cancel => true,
        }
    }
}

#[derive(Debug)]
pub(super) struct ScheduledAnnouncement {
    pub(super) message: LiveAnnouncement,
    pub(super) origin: Option<VirtualLive>,
}

impl From<LiveAnnouncement> for ScheduledAnnouncement {
    fn from(message: LiveAnnouncement) -> Self {
        Self {
            message,
            origin: None,
        }
    }
}

#[derive(Debug)]
struct PendingAnnouncement {
    due: Duration,
    announcement: ScheduledAnnouncement,
}

/// Holds intent and dirty addresses. Deferred values and geometry are read from the retained
/// tree at publication time, so a pending lane never replays an old node or topology.
#[derive(Debug, Default)]
pub(super) struct A11yThrottleScheduler {
    now: Duration,
    next_scroll: Option<Duration>,
    scroll: HashSet<NodeId>,
    values: HashMap<NodeId, ValueState>,
    polite: Option<PendingAnnouncement>,
    assertive: Option<PendingAnnouncement>,
}

impl A11yThrottleScheduler {
    fn scroll_clock(&self, frame: Option<A11yScrollFrame>) -> (Duration, Option<Duration>) {
        frame.map_or((self.now, None), |frame| {
            let now = self.now.saturating_add(frame.dt);
            let next = frame.scrolling.then(|| {
                self.next_scroll
                    .unwrap_or_else(|| self.now.saturating_add(SCROLL_INTERVAL))
            });
            (now, next)
        })
    }

    pub(super) fn scroll_due(&self, frame: Option<A11yScrollFrame>) -> bool {
        let (now, next) = self.scroll_clock(frame);
        next.is_none_or(|deadline| now >= deadline)
    }

    pub(super) fn advance(&mut self, frame: Option<A11yScrollFrame>, accepted: bool) -> bool {
        let (now, next) = self.scroll_clock(frame);
        self.now = now;
        let due = next.is_none_or(|deadline| now >= deadline);
        self.next_scroll = next.map(|deadline| {
            if due && accepted {
                now.saturating_add(SCROLL_INTERVAL)
            } else {
                deadline
            }
        });
        due
    }

    pub(super) fn next_scroll_update_after(&self) -> Option<Duration> {
        (!self.scroll.is_empty()).then(|| {
            self.next_scroll
                .map_or(Duration::ZERO, |next| next.saturating_sub(self.now))
        })
    }

    pub(super) fn value_intent(
        &mut self,
        id: NodeId,
        identity: ExposureIdentity,
        policy: A11yValueUpdate,
        dt: Duration,
    ) {
        let value = self.values.entry(id).or_insert(ValueState {
            identity,
            policy,
            sent_at: self.now.saturating_sub(dt),
            pending: false,
        });
        if value.identity != identity {
            *value = ValueState {
                identity,
                policy,
                sent_at: self.now.saturating_sub(dt),
                pending: false,
            };
        }
        value.policy = policy;
    }

    pub(super) fn defer_transform(&mut self, id: NodeId) {
        self.scroll.insert(id);
    }

    pub(super) fn has_deferred_transform(&self, id: NodeId) -> bool {
        self.scroll.contains(&id)
    }

    pub(super) fn published(&mut self, id: NodeId) {
        self.scroll.remove(&id);
    }

    pub(super) fn retire(&mut self, id: NodeId) {
        self.scroll.remove(&id);
        self.values.remove(&id);
    }

    pub(super) fn clear_values(&mut self) {
        self.values.clear();
    }

    pub(super) fn clear_live(&mut self) {
        self.polite = None;
        self.assertive = None;
    }

    pub(super) fn has_work(&self, scroll_due: bool, focus: Option<NodeId>, timed: bool) -> bool {
        scroll_due && !self.scroll.is_empty()
            || self.ready_values(focus, timed).next().is_some()
            || [&self.polite, &self.assertive]
                .into_iter()
                .flatten()
                .any(|message| !timed || self.now >= message.due)
    }

    pub(super) fn take_scroll(&mut self, ready: bool) -> impl Iterator<Item = NodeId> + '_ {
        ready.then(|| self.scroll.drain()).into_iter().flatten()
    }

    pub(super) fn ready_values(
        &self,
        focus: Option<NodeId>,
        timed: bool,
    ) -> impl Iterator<Item = NodeId> + '_ {
        self.values.iter().filter_map(move |(&id, value)| {
            ((!timed && value.pending) || value.ready(self.now, focus == Some(id))).then_some(id)
        })
    }

    /// Masks a value-only change until its lane is due. Geometry, structure, and ordinary
    /// state changes keep their current payload, including any privacy revocation.
    pub(super) fn publish_value(
        &mut self,
        id: NodeId,
        identity: ExposureIdentity,
        node: &mut Node,
        previous: Option<&Node>,
        focused: bool,
    ) -> bool {
        if self
            .values
            .get(&id)
            .is_some_and(|value| value.identity != identity)
        {
            self.values.remove(&id);
        }
        if node.role() == Role::Meter && !self.values.contains_key(&id) {
            self.value_intent(id, identity, A11yValueUpdate::OnFocusOnly, Duration::ZERO);
        }
        let Some(value) = self.values.get_mut(&id) else {
            return true;
        };
        if value.policy.exact() {
            self.values.remove(&id);
            return previous.is_none_or(|previous| node != previous);
        }
        let Some(previous) = previous else {
            value.sent_at = self.now;
            value.pending = false;
            return true;
        };
        let numeric = node.numeric_value();
        let prior = previous.numeric_value();
        let changed = numeric != prior || node.value() != previous.value();
        // Withdrawal of a value is discrete, including non-finite range or privacy changes.
        let ready = value.ready(self.now, focused)
            || value.policy == A11yValueUpdate::OnFocusOnly && focused
            || numeric.is_some() != prior.is_some()
            || node.value().is_some() != previous.value().is_some()
            || node.min_numeric_value() != previous.min_numeric_value()
            || node.max_numeric_value() != previous.max_numeric_value()
            || value.policy == A11yValueUpdate::Progress
                && (self.now - value.sent_at >= VALUE_INTERVAL || crossed_step(node, prior));
        if !ready {
            if let Some(numeric) = prior {
                node.set_numeric_value(numeric);
            }
            if let Some(text) = previous.value() {
                node.set_value(text);
            }
            value.pending = changed;
        } else {
            if changed {
                value.sent_at = self.now;
            }
            value.pending = false;
        }
        node != previous
    }

    pub(super) fn live_messages(
        &mut self,
        incoming: Vec<ScheduledAnnouncement>,
        timed: bool,
        public: bool,
        is_current: impl Fn(VirtualLive) -> bool,
    ) -> Vec<LiveAnnouncement> {
        if !public {
            self.clear_live();
            return Vec::new();
        }
        let eligible =
            |announcement: &ScheduledAnnouncement| announcement.origin.is_none_or(&is_current);
        if !timed {
            return self
                .assertive
                .take()
                .into_iter()
                .chain(self.polite.take())
                .map(|pending| pending.announcement)
                .chain(incoming)
                .filter(eligible)
                .map(|announcement| announcement.message)
                .collect();
        }
        for announcement in incoming.into_iter().filter(eligible) {
            let (lane, interval) = match announcement.message.priority {
                LiveRegion::Polite => (&mut self.polite, POLITE_INTERVAL),
                LiveRegion::Assertive => (&mut self.assertive, ASSERTIVE_INTERVAL),
            };
            if let Some(pending) = lane
                .as_mut()
                .filter(|pending| eligible(&pending.announcement))
            {
                pending.announcement = announcement;
            } else {
                *lane = Some(PendingAnnouncement {
                    due: self.now.saturating_add(interval),
                    announcement,
                });
            }
        }
        for lane in [&mut self.assertive, &mut self.polite] {
            if lane
                .as_ref()
                .is_some_and(|pending| !eligible(&pending.announcement))
            {
                *lane = None;
            } else if lane.as_ref().is_some_and(|pending| self.now >= pending.due) {
                return lane
                    .take()
                    .into_iter()
                    .map(|pending| pending.announcement.message)
                    .collect();
            }
        }
        Vec::new()
    }
}

fn crossed_step(node: &Node, previous: Option<f64>) -> bool {
    let step = || {
        let distance = (node.numeric_value()? - previous?).abs();
        let range = node.max_numeric_value()? - node.min_numeric_value()?;
        Some(range.is_finite() && range > 0.0 && distance / range >= VALUE_STEP)
    };
    step().unwrap_or(false)
}
