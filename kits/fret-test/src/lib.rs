//! Deterministic input, semantics, output, and frame budgets for testing retained Fret UIs.

use std::{
    iter::successors,
    sync::{Arc, Mutex},
    time::Duration,
};

use fret_core::{
    InputEvent, InputResponse, NodeId, PointerButton, PointerId, UiAction, UiTree,
    input::{PointerPhase, UiCue},
    layout::{LayoutPass, ViewportMetrics},
    observe::{CoreFrameStats, SnapshotMode, UiObserver, UiSnapshot},
    paint::{PaintCache, extract_draw_list_unobserved},
    text::{Blob, GenericFamily, TextLayoutCache},
};
use fret_data::{
    BlueprintError, DataStore, UiBlueprint,
    frame::{SurfaceFrame, SurfaceFrameInput},
    patch::{CustomTagSpec, MountDelta, MountOptions, MountedBlueprint, patch_blueprint},
};
use fret_render::DrawList;
#[cfg(feature = "widgets")]
use fret_widgets::primitives::Widgets;
use thiserror::Error;

#[cfg(feature = "golden")]
pub mod golden;
mod semantics;

pub use semantics::{Finder, check_a11y_invariants};

#[derive(Debug, Error)]
pub enum TestError {
    #[error(transparent)]
    Blueprint(#[from] BlueprintError),
    #[error("{finder} matched {matches} nodes, expected one")]
    Ambiguous { finder: String, matches: usize },
    #[error("{node:?} missed at {point:?}, hit {hit:?}")]
    Missed {
        node: NodeId,
        point: [f32; 2],
        hit: Option<NodeId>,
    },
    #[error("mount a blueprint before reloading")]
    Unmounted,
    #[error("the test clock needs a positive step and frame limit")]
    Clock,
    #[error("UI motion did not settle within {0} frames")]
    Unsettled(usize),
    #[error("retained and freshly extracted draw lists differ")]
    StalePaint,
    #[error("{metric} used {actual} with a limit of {limit}")]
    Budget {
        metric: &'static str,
        actual: u64,
        limit: u64,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct Frame {
    pub elapsed: Duration,
    pub stats: CoreFrameStats,
    pub repainted: bool,
    pub motion_busy: bool,
}

#[derive(Debug, Default)]
pub struct Output {
    pub actions: Vec<UiAction>,
    pub cues: Vec<UiCue>,
}

#[derive(Debug)]
struct Observer(Arc<Mutex<CoreFrameStats>>);

impl UiObserver for Observer {
    fn on_frame(&self, stats: CoreFrameStats) {
        *self.0.lock().expect("test observer") = stats;
    }

    fn wants_semantics_fingerprint(&self) -> bool {
        true
    }
}

/// Owns a retained tree and drives host-neutral input, layout, and paint.
#[derive(Debug)]
pub struct FretTester {
    pub tree: UiTree,
    pub store: DataStore,
    #[cfg(feature = "widgets")]
    pub widgets: Widgets,
    root: NodeId,
    viewport: ViewportMetrics,
    elapsed: Duration,
    text: TextLayoutCache,
    paint_cache: PaintCache,
    list: DrawList,
    observed: Arc<Mutex<CoreFrameStats>>,
    mounted: Option<MountedBlueprint>,
    output: Output,
    needs_paint: bool,
}

impl FretTester {
    pub fn new(mut tree: UiTree, store: DataStore, root: NodeId, size: (f32, f32)) -> Self {
        let observed = Arc::new(Mutex::new(CoreFrameStats::default()));
        tree.set_observer(Some(Arc::new(Observer(Arc::clone(&observed)))));
        tree.set_cue_capacity(256);
        let mut text = TextLayoutCache::new();
        let fonts = text.font_collection_mut();
        let registered = fonts.register_fonts(Blob::new(Arc::new(ttf_noto_sans::REGULAR)), None);
        fonts.set_generic_families(
            GenericFamily::SansSerif,
            registered.into_iter().map(|(id, _)| id),
        );
        Self {
            tree,
            store,
            #[cfg(feature = "widgets")]
            widgets: Widgets::default(),
            root,
            viewport: ViewportMetrics::new(size.into()),
            elapsed: Duration::ZERO,
            text,
            paint_cache: PaintCache::new(),
            list: DrawList::new(),
            observed,
            mounted: None,
            output: Output::default(),
            needs_paint: true,
        }
    }

    pub fn mount(
        blueprint: UiBlueprint,
        template: &str,
        size: (f32, f32),
        tags: &[CustomTagSpec],
    ) -> Result<Self, TestError> {
        Self::mount_with_store(blueprint, template, size, tags, DataStore::new())
    }

    /// Mounts with preconfigured host paths, asset handles, and locale metadata without tracking deltas.
    pub fn mount_with_store(
        blueprint: UiBlueprint,
        template: &str,
        size: (f32, f32),
        tags: &[CustomTagSpec],
        store: DataStore,
    ) -> Result<Self, TestError> {
        Self::mount_with_options(
            blueprint,
            template,
            size,
            tags,
            store,
            MountOptions::default(),
        )
    }

    /// Mounts with explicit options. Set `track_changes` to use deltas in [`Self::sync_mount`].
    pub fn mount_with_options(
        blueprint: UiBlueprint,
        template: &str,
        size: (f32, f32),
        tags: &[CustomTagSpec],
        mut store: DataStore,
        options: MountOptions,
    ) -> Result<Self, TestError> {
        let mut tree = UiTree::new();
        let mounted = blueprint
            .compile(tags)?
            .mount(&mut tree, &mut store, template, options)?;
        let mut tester = Self::new(tree, store, mounted.root(), size);
        tester.mounted = Some(mounted);
        Ok(tester)
    }

    pub fn reload(&mut self, blueprint: UiBlueprint) -> Result<(), TestError> {
        let mounted = self.mounted.as_mut().ok_or(TestError::Unmounted)?;
        patch_blueprint(&mut self.tree, &mut self.store, mounted, blueprint)?;
        self.root = mounted.root();
        Ok(())
    }

    pub fn root(&self) -> NodeId {
        self.root
    }
    /// Time advanced by `pump`, suitable for timing gestures deterministically.
    pub fn elapsed(&self) -> Duration {
        self.elapsed
    }
    pub fn mounted(&self) -> Option<&MountedBlueprint> {
        self.mounted.as_ref()
    }
    /// Drains the mount's delta, which is empty unless change tracking was enabled.
    pub fn take_delta(&mut self) -> Option<MountDelta> {
        self.mounted
            .as_ref()
            .map(|mount| mount.take_delta(&mut self.store))
    }

    /// Passes current mount changes to an external widget without exposing the harness internals.
    pub fn sync_mount<R>(
        &mut self,
        sync: impl FnOnce(&mut UiTree, &DataStore, &MountedBlueprint, MountDelta) -> R,
    ) -> Result<R, TestError> {
        let mounted = self.mounted.as_mut().ok_or(TestError::Unmounted)?;
        let delta = mounted.take_delta(&mut self.store);
        Ok(sync(&mut self.tree, &self.store, mounted, delta))
    }
    pub fn ime_query(&mut self) -> Option<fret_core::ImeQuery> {
        self.tree.ime_query(self.root, &mut self.text)
    }

    /// Resolves geometry without advancing time or reporting a frame.
    pub fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(self.viewport).with_text(&mut self.text, 1.0));
    }

    pub fn text_cache(&mut self) -> &mut TextLayoutCache {
        self.needs_paint = true;
        &mut self.text
    }
    pub fn set_viewport(&mut self, viewport: ViewportMetrics) {
        if self.viewport != viewport {
            self.viewport = viewport;
            self.needs_paint = true;
        }
    }
    pub fn snapshot(&self) -> UiSnapshot {
        self.tree.snapshot(SnapshotMode::Public)
    }
    pub fn draw_list(&self) -> &DrawList {
        &self.list
    }

    pub fn take_output(&mut self) -> Output {
        self.collect_output();
        std::mem::take(&mut self.output)
    }

    fn collect_output(&mut self) {
        let tree = self.tree.id();
        for action in self.tree.drain_actions() {
            self.store.route_action(tree, action.clone());
            self.output.actions.push(action);
        }
        self.output.cues.extend(self.tree.drain_cues());
    }

    /// Feeds any core input including mouse, touch, gamepad, IME, or projected 3D ray coordinates.
    pub fn dispatch(&mut self, event: InputEvent) -> InputResponse {
        let response = self.dispatch_tree(event);
        self.collect_output();
        response
    }

    /// Runs the normal input dispatch once, then lets external controllers handle the resolved event.
    /// Controller actions, cues, and pointer lock requests are collected before returning.
    pub fn dispatch_with(
        &mut self,
        event: InputEvent,
        route: impl FnOnce(&mut UiTree, &InputEvent, &mut InputResponse),
    ) -> InputResponse {
        let mut response = self.dispatch_tree(event.clone());
        route(&mut self.tree, &event, &mut response);
        response.pointer_lock = self
            .tree
            .take_pointer_lock_request()
            .or(response.pointer_lock);
        self.collect_output();
        response
    }

    fn dispatch_tree(&mut self, event: InputEvent) -> InputResponse {
        #[cfg(feature = "widgets")]
        let response = self
            .widgets
            .dispatch(&mut self.tree, self.root, event, Default::default());
        #[cfg(not(feature = "widgets"))]
        let response = self.tree.dispatch(self.root, event, Default::default());
        response
    }

    pub fn click(&mut self, finder: &Finder<'_>, warn_if_missed: bool) -> Result<(), TestError> {
        self.gesture(finder, None, warn_if_missed)
    }

    pub fn drag(
        &mut self,
        finder: &Finder<'_>,
        delta: [f32; 2],
        warn_if_missed: bool,
    ) -> Result<(), TestError> {
        self.gesture(finder, Some(delta), warn_if_missed)
    }

    fn gesture(
        &mut self,
        finder: &Finder<'_>,
        delta: Option<[f32; 2]>,
        check: bool,
    ) -> Result<(), TestError> {
        let matches = finder.find(&self.snapshot());
        let [target] = matches.as_slice() else {
            return Err(TestError::Ambiguous {
                finder: format!("{finder:?}"),
                matches: matches.len(),
            });
        };
        let bounds = self.tree.visual_bounds(*target).unwrap_or_default();
        let [x, y] = [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ];
        let start = [x, y];
        if check {
            // An active drag keeps routing mouse events after it releases pointer capture.
            if self
                .tree
                .drag_session()
                .is_some_and(|drag| drag.pointer() == PointerId::Mouse)
            {
                return Err(TestError::Missed {
                    node: *target,
                    point: start,
                    hit: self.tree.drag_over().map(|(node, _)| node),
                });
            }
            // A new press cannot take over an existing gesture, even on the same node.
            if let Some(capture) = self.tree.pointer_capture(PointerId::Mouse) {
                return Err(TestError::Missed {
                    node: *target,
                    point: start,
                    hit: Some(capture.target),
                });
            }
            let [width, height] = self.viewport.size;
            let hit = ((0.0..width).contains(&x) && (0.0..height).contains(&y))
                .then(|| self.tree.hit_test(self.root, [x, y]))
                .flatten();
            let hits_target = successors(hit, |&id| {
                self.tree
                    .parent(id)
                    .filter(|_| id != self.root && !self.tree.layers().is_layer_root(id))
            })
            .any(|id| id == *target);
            if bounds.width <= 0.0 || bounds.height <= 0.0 || !hits_target {
                return Err(TestError::Missed {
                    node: *target,
                    point: start,
                    hit,
                });
            }
        }
        let button = PointerButton::Primary;
        self.dispatch(PointerPhase::Down(button).at(PointerId::Mouse, start));
        let end = delta.map_or(start, |delta| {
            let end = [x + delta[0], y + delta[1]];
            self.dispatch(PointerPhase::Move(delta).at(PointerId::Mouse, end));
            end
        });
        self.dispatch(PointerPhase::Up(button).at(PointerId::Mouse, end));
        Ok(())
    }

    /// Applies pending updates, advances virtual time, and presents the retained draw list.
    pub fn pump(&mut self, dt: Duration) -> Result<Frame, TestError> {
        self.collect_output();
        self.elapsed = self.elapsed.saturating_add(dt);
        let _ = self.tree.tick_caret(dt.as_secs_f32());
        let mut input = SurfaceFrameInput::new(self.root, self.viewport, 1.0, dt.as_secs_f32());
        input.force_extract = self.needs_paint;
        let frame = SurfaceFrame {
            tree: &mut self.tree,
            store: &mut self.store,
            text: &mut self.text,
            paint_cache: &mut self.paint_cache,
            draw_list: &mut self.list,
        };
        #[cfg(feature = "widgets")]
        let result = fret_widgets::UiSurfaceRuntime {
            frame,
            widgets: &mut self.widgets,
        }
        .step(input, self.mounted.iter_mut())?;
        #[cfg(not(feature = "widgets"))]
        let result = frame.step(input, self.mounted.iter_mut(), |_| {})?;
        self.needs_paint = false;
        let stats = *self.observed.lock().expect("test observer");
        Ok(Frame {
            elapsed: self.elapsed,
            stats,
            repainted: result.repainted,
            motion_busy: result.motion_busy,
        })
    }

    /// Advances at 60 Hz for up to ten seconds of virtual time.
    pub fn pump_until_settled(&mut self) -> Result<Frame, TestError> {
        self.settle(Duration::from_secs_f64(1.0 / 60.0), 600)
    }

    pub fn settle(&mut self, step: Duration, max_frames: usize) -> Result<Frame, TestError> {
        if step.is_zero() || max_frames == 0 {
            return Err(TestError::Clock);
        }
        for _ in 0..max_frames {
            let frame = self.pump(step)?;
            if !frame.motion_busy {
                return Ok(frame);
            }
        }
        Err(TestError::Unsettled(max_frames))
    }

    /// Re-extracts the current UI to catch a stale retained paint stream after a pump.
    pub fn check_retained_paint(&mut self) -> Result<(), TestError> {
        let mut fresh = DrawList::new();
        extract_draw_list_unobserved(
            &self.tree,
            self.root,
            &mut self.text,
            &mut self.paint_cache,
            1.0,
            &mut fresh,
        );
        (fresh.fingerprint() == self.list.fingerprint())
            .then_some(())
            .ok_or(TestError::StalePaint)
    }
}

/// Checks a measured phase, including CPU-only work and independently captured GPU counters.
#[derive(Debug, Clone, Copy, Default)]
pub struct Budget {
    pub spawned: Option<usize>,
    pub layout_passes: Option<usize>,
    pub allocations: Option<u64>,
    pub draw_calls: Option<u32>,
    pub uploaded_bytes: Option<u64>,
}

impl Budget {
    pub fn check(
        self,
        frame: Frame,
        allocations: u64,
        draws: u32,
        uploaded: u64,
    ) -> Result<(), TestError> {
        for (metric, actual, limit) in [
            (
                "spawned nodes",
                frame.stats.spawned as u64,
                self.spawned.map(|n| n as u64),
            ),
            (
                "layout passes",
                frame.stats.layout_passes as u64,
                self.layout_passes.map(|n| n as u64),
            ),
            ("heap allocations", allocations, self.allocations),
            (
                "GPU draw calls",
                u64::from(draws),
                self.draw_calls.map(u64::from),
            ),
            ("uploaded bytes", uploaded, self.uploaded_bytes),
        ] {
            if let Some(limit) = limit.filter(|&limit| actual > limit) {
                return Err(TestError::Budget {
                    metric,
                    actual,
                    limit,
                });
            }
        }
        Ok(())
    }
}

/// Counts Rust allocations on the current thread, using the optional instrumented allocator.
#[cfg(feature = "allocations")]
pub fn measure_allocations<T>(operation: impl FnOnce() -> T) -> (T, u64) {
    let mut output = None;
    let allocation = allocation_counter::measure(|| output = Some(operation()));
    (
        output.expect("the allocator measurement ran its operation"),
        allocation.count_total,
    )
}

/// Minimizes a failing operation sequence using deterministic contiguous removals.
pub fn ddmin<T: Clone>(input: &[T], mut fails: impl FnMut(&[T]) -> bool) -> Option<Vec<T>> {
    if !fails(input) {
        return None;
    }
    if fails(&[]) {
        return Some(Vec::new());
    }
    let mut current = input.to_vec();
    let mut granularity = 2;
    while current.len() > 1 {
        let chunk = current.len().div_ceil(granularity);
        let reduced = (0..current.len()).step_by(chunk).find_map(|start| {
            let end = (start + chunk).min(current.len());
            let candidate: Vec<_> = current[..start]
                .iter()
                .chain(&current[end..])
                .cloned()
                .collect();
            fails(&candidate).then_some(candidate)
        });
        if let Some(candidate) = reduced {
            current = candidate;
            granularity = granularity.saturating_sub(1).max(2);
        } else if granularity >= current.len() {
            break;
        } else {
            granularity = granularity.saturating_mul(2).min(current.len());
        }
    }
    Some(current)
}
