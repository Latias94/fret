use std::{
    collections::HashMap,
    iter::successors,
    sync::{Arc, Mutex},
    time::Duration,
};

use fret_core::{
    DirtyFlags, NodeId, PointerButton, PointerId, PseudoState, UiTree,
    input::PointerPhase,
    layout::{Size, ViewportMetrics, layout_tree},
    observe::{CoreFrameStats, SnapshotMode, SnapshotNode, UiObserver, UiSnapshot},
    paint::extract_draw_list,
    semantics::{SemanticsActions, SemanticsFlags, SemanticsRole},
    text::{Blob, GenericFamily, GlyphFont, TextLayoutCache},
};
use fret_render::{DrawList, Rect};

#[derive(Debug, Clone, Copy)]
pub(super) struct Frame {
    pub(super) elapsed: Duration,
    pub(super) stats: CoreFrameStats,
    pub(super) repainted: bool,
    motion_busy: bool,
}

#[derive(Debug)]
struct FrameObserver(Arc<Mutex<Option<CoreFrameStats>>>);

impl UiObserver for FrameObserver {
    fn on_frame(&self, stats: CoreFrameStats) {
        *self.0.lock().unwrap() = Some(stats);
    }
}

#[derive(Debug)]
pub(super) struct Headless {
    pub(super) tree: UiTree,
    root: NodeId,
    viewport: ViewportMetrics,
    elapsed: Duration,
    text: TextLayoutCache,
    draw_list: DrawList,
    observed: Arc<Mutex<Option<CoreFrameStats>>>,
    painted: bool,
}

impl Headless {
    pub(super) fn new(mut tree: UiTree, root: NodeId, size: (f32, f32)) -> Self {
        let observed = Arc::new(Mutex::new(None));
        tree.set_observer(Some(Arc::new(FrameObserver(Arc::clone(&observed)))));
        let mut text = TextLayoutCache::new();
        let fonts = text.font_collection_mut();
        for (family, bytes) in [
            (GenericFamily::SansSerif, ttf_noto_sans::REGULAR),
            (GenericFamily::Monospace, font_test_data::AHEM),
        ] {
            let registered = fonts.register_fonts(Blob::new(Arc::new(bytes)), None);
            fonts.set_generic_families(family, registered.into_iter().map(|(id, _)| id));
        }
        Self {
            tree,
            root,
            viewport: ViewportMetrics::new(size),
            elapsed: Duration::ZERO,
            text,
            draw_list: DrawList::new(),
            observed,
            painted: false,
        }
    }

    pub(super) fn snapshot(&self) -> UiSnapshot {
        self.tree.snapshot(SnapshotMode::Public)
    }

    pub(super) fn draw_list(&self) -> &DrawList {
        &self.draw_list
    }

    pub(super) fn font(&self, id: u32) -> Option<&GlyphFont> {
        self.text.font(id)
    }

    /// Clicks the matched center in the current layout. A checked miss returns an error before dispatch.
    pub(super) fn click(
        &mut self,
        finder: &Finder<'_>,
        warn_if_missed: bool,
    ) -> Result<(), String> {
        self.pointer_gesture(finder, None, warn_if_missed)
    }

    /// Drags from the matched center by a surface-local offset, with the same start check as a click.
    pub(super) fn drag(
        &mut self,
        finder: &Finder<'_>,
        delta: [f32; 2],
        warn_if_missed: bool,
    ) -> Result<(), String> {
        self.pointer_gesture(finder, Some(delta), warn_if_missed)
    }

    fn pointer_gesture(
        &mut self,
        finder: &Finder<'_>,
        delta: Option<[f32; 2]>,
        warn_if_missed: bool,
    ) -> Result<(), String> {
        let matches = finder.find(&self.snapshot());
        let [target] = matches.as_slice() else {
            return Err(format!(
                "{finder:?} needs one match, found {}",
                matches.len()
            ));
        };
        let bounds = self
            .tree
            .visual_bounds(*target)
            .ok_or_else(|| format!("{finder:?} ({target:?}) has no visual bounds"))?;
        let start = [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ];
        if warn_if_missed {
            let [x, y] = start;
            let (width, height) = self.viewport.size;
            if !(0.0..width).contains(&x) || !(0.0..height).contains(&y) {
                return Err(format!(
                    "{finder:?} ({target:?}) missed at {start:?} outside the viewport"
                ));
            }
            let hit = self.tree.hit_test(self.root, x, y);
            let mut path = successors(hit, |&id| {
                self.tree
                    .parent(id)
                    .filter(|_| id != self.root && !self.tree.layers().is_layer_root(id))
            });
            if !path.any(|id| id == *target) {
                return Err(format!(
                    "{finder:?} ({target:?}) missed at {start:?}, hit {hit:?}"
                ));
            }
        }

        let button = PointerButton::Primary;
        let mut send = |phase: PointerPhase, point| {
            let _ = self
                .tree
                .dispatch_input(self.root, phase.at(PointerId::Mouse, point));
        };
        send(PointerPhase::Down(button), start);
        let end = if let Some(delta) = delta {
            let end = std::array::from_fn(|i| start[i] + delta[i]);
            send(PointerPhase::Move(delta), end);
            end
        } else {
            start
        };
        send(PointerPhase::Up(button), end);
        Ok(())
    }

    /// Advances virtual time, runs incremental layout, and extracts paint when invalidated.
    pub(super) fn pump(&mut self, dt: Duration) -> Frame {
        self.elapsed += dt;
        let motion_busy = self.tree.tick_animations(dt.as_secs_f32());
        layout_tree(
            &mut self.tree,
            self.viewport,
            |id, kind, style, known, space| {
                let (width, height) = kind.text_content().map_or((0.0, 0.0), |content| {
                    self.text
                        .measure_intrinsic(id, content, style, space.width, 1.0)
                });
                Size {
                    width: known.width.unwrap_or(width),
                    height: known.height.unwrap_or(height),
                }
            },
        );
        let repainted = !self.painted
            || self.tree.dirty_nodes().iter().any(|&id| {
                self.tree
                    .dirty_flags(id)
                    .intersects(DirtyFlags::LAYOUT | DirtyFlags::PAINT)
            })
            || (self.tree.kind(self.root).is_none() && !self.draw_list.commands().is_empty());
        let stats = if repainted {
            extract_draw_list(
                &self.tree,
                self.root,
                &mut self.text,
                1.0,
                &mut self.draw_list,
            );
            self.painted = true;
            self.take_observation()
        } else {
            self.observe_cached_frame()
        };
        self.tree.clear_dirty();
        Frame {
            elapsed: self.elapsed,
            stats,
            repainted,
            motion_busy,
        }
    }

    /// Returns the number of frames pumped through the first quiet animation tick.
    pub(super) fn pump_until_settled(
        &mut self,
        step: Duration,
        max_frames: usize,
    ) -> Result<usize, String> {
        assert!(
            !step.is_zero() && max_frames > 0,
            "settling needs a positive step and frame limit"
        );
        for frames in 1..=max_frames {
            if !self.pump(step).motion_busy {
                return Ok(frames);
            }
        }
        Err(format!(
            "motion did not settle after {max_frames} frames of {step:?}"
        ))
    }

    /// Observes the retained list without consuming pending paint invalidations.
    pub(super) fn observe_cached_frame(&self) -> CoreFrameStats {
        self.tree.observe_frame(&self.draw_list);
        self.take_observation()
    }

    fn take_observation(&self) -> CoreFrameStats {
        self.observed
            .lock()
            .unwrap()
            .take()
            .expect("observed frame")
    }
}

/// Compares a presented frame with a fresh extraction of the same UI state.
pub(super) fn check_stale_paint(
    presented: CoreFrameStats,
    fresh: CoreFrameStats,
) -> Result<(), String> {
    if presented.semantics_fingerprint != fresh.semantics_fingerprint {
        return Err("presented and fresh frames have different semantics".into());
    }
    if presented.draw_list_fingerprint != fresh.draw_list_fingerprint {
        return Err(format!(
            "stale paint ({:016x} presented, {:016x} expected)",
            presented.draw_list_fingerprint, fresh.draw_list_fingerprint
        ));
    }
    Ok(())
}

#[track_caller]
pub(super) fn assert_idle(previous: Frame, idle: Frame) {
    assert!(!idle.repainted, "idle frame extracted paint");
    assert!(!idle.motion_busy, "idle frame reported motion work");
    assert_eq!(
        idle.stats,
        CoreFrameStats::default().with(|stats| {
            stats.live_nodes = previous.stats.live_nodes;
            stats.draw_commands = previous.stats.draw_commands;
            stats.glyphs = previous.stats.glyphs;
            stats.semantics_fingerprint = previous.stats.semantics_fingerprint;
            stats.draw_list_fingerprint = previous.stats.draw_list_fingerprint;
        }),
        "idle frame must reuse its output with zero structural work"
    );
}

#[derive(Debug)]
pub(super) enum Finder<'a> {
    Key(&'a str),
    TestId(&'a str),
    Label(&'a str),
    Role(SemanticsRole),
    And(Box<Self>, Box<Self>),
    Within(Box<Self>, Box<Self>),
}

impl Finder<'_> {
    pub(super) fn and(self, other: Self) -> Self {
        Self::And(Box::new(self), Box::new(other))
    }

    /// Restricts matches to strict descendants of nodes matching `ancestor`.
    pub(super) fn within(self, ancestor: Self) -> Self {
        Self::Within(Box::new(self), Box::new(ancestor))
    }

    pub(super) fn find(&self, snapshot: &UiSnapshot) -> Vec<NodeId> {
        let nodes = snapshot.nodes.iter().map(|node| (node.id, node)).collect();
        snapshot
            .nodes
            .iter()
            .filter(|node| self.matches(node, &nodes))
            .map(|node| node.id)
            .collect()
    }

    fn matches(&self, node: &SnapshotNode, nodes: &HashMap<NodeId, &SnapshotNode>) -> bool {
        match self {
            Self::Key(key) => node.key.as_deref() == Some(*key),
            Self::TestId(id) => node.semantics.test_id.as_deref() == Some(*id),
            Self::Label(label) => node.semantics.label.as_deref() == Some(*label),
            Self::Role(role) => node.semantics.role == *role,
            Self::And(a, b) => a.matches(node, nodes) && b.matches(node, nodes),
            Self::Within(matching, ancestor) => {
                let parent = |id| nodes.get(&id).copied();
                matching.matches(node, nodes)
                    && successors(node.parent.and_then(parent), |node| {
                        node.parent.and_then(parent)
                    })
                    .take(nodes.len())
                    .any(|node| ancestor.matches(node, nodes))
            }
        }
    }
}

/// Checks structure, focus, action targets and secret redaction in a public semantic snapshot.
pub(super) fn check_a11y_invariants(snapshot: &UiSnapshot) -> Result<(), Vec<String>> {
    use {SemanticsActions as A, SemanticsFlags as F};
    let mut errors = Vec::new();
    let mut nodes = HashMap::with_capacity(snapshot.nodes.len());
    for node in &snapshot.nodes {
        if node.parent.is_some_and(|id| !nodes.contains_key(&id)) {
            errors.push(format!(
                "{:?} must follow its parent in the snapshot",
                node.id
            ));
        }
        if nodes.insert(node.id, node).is_some() {
            errors.push(format!("{:?} occurs twice in the snapshot", node.id));
        }
    }
    if snapshot.focused.is_some_and(|id| !nodes.contains_key(&id)) {
        errors.push(format!("focused node {:?} is missing", snapshot.focused));
    }

    let labelled = |node: &SnapshotNode| {
        node.semantics
            .label
            .as_deref()
            .is_some_and(|label| !label.trim().is_empty())
    };
    for node in &snapshot.nodes {
        let mut issue = |message| errors.push(format!("{:?} {message}", node.id));
        let sem = &node.semantics;
        let Rect {
            x,
            y,
            width,
            height,
        } = node.bounds;
        if ![x, y, width, height].into_iter().all(f32::is_finite) || width < 0.0 || height < 0.0 {
            issue("has invalid bounds");
        }
        if sem
            .flags
            .intersects(F::HIDDEN | F::DEBUG_OVERLAY | F::AGENT_HIDDEN)
        {
            issue("is excluded from public semantics");
        }
        if sem.flags.contains(F::DISABLED) && !sem.actions.is_empty() {
            issue("is disabled and exposes actions");
        }
        if sem.flags.contains(F::SECRET)
            && (node.key.is_some()
                || sem.label.is_some()
                || sem.value.is_some()
                || sem.description.is_some()
                || sem.test_id.is_some()
                || sem.numeric.is_some()
                || sem.labelled_by.is_some()
                || sem
                    .actions
                    .intersects(A::EDIT_TEXT | A::SET_VALUE | A::INCREMENT | A::DECREMENT))
        {
            issue("exposes unredacted SECRET semantics");
        }
        let focused = snapshot.focused == Some(node.id);
        if focused != node.state.contains(PseudoState::FOCUSED)
            || (focused && (!sem.flags.contains(F::FOCUSABLE) || !sem.actions.contains(A::FOCUS)))
        {
            issue("has inconsistent focus semantics");
        }
        let label = sem.labelled_by.and_then(|id| {
            nodes
                .get(&id)
                .copied()
                .filter(|target| id != node.id && !target.semantics.flags.contains(F::SECRET))
        });
        if sem.labelled_by.is_some() && label.is_none() {
            issue("has an invalid labelled_by target");
        }
        if !sem.actions.difference(A::FOCUS).is_empty()
            && !sem.flags.contains(F::SECRET)
            && !labelled(node)
            && !label.is_some_and(labelled)
        {
            issue("has actions that need an accessible label");
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}
