//! Hostless frame processing shared by embedded surfaces and headless harnesses.

use fret_core::{
    ActionId, AuthoredEvent, ChangeReason, CoreEditProposal, EditMode, EditPhase, NodeId, NodeKind,
    OccupantId, SurfaceMapping, TransactionId, UiAction, UiTree, WriterAuthority,
    input::AuthoredActionStamp,
    layout::{AvailableSpace, LayoutPass, RootSizing, Size, ViewportMetrics},
    paint::{PaintCache, PaintOverlay, extract_draw_list, extract_draw_list_with_overlay},
    text::{ResolvedTextStyle, TextLayoutCache},
};
use fret_render::{DrawList, UiSurface};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    BlueprintError, DataStore, SurfaceEnvironment,
    patch::{MountedBlueprint, PublicationStage, PublishBatchId},
};

/// Actions ready for host delivery after a successful atomic publication.
#[derive(Debug)]
pub struct PublishedBatch {
    /// Identity of the published batch.
    pub id: PublishBatchId,
    /// Action intents in publication order.
    pub actions: Vec<PublishedAction>,
    /// Requests waiting for host confirmation.
    pub confirmations: Vec<ConfirmationRequest>,
    /// Terminal edit outcomes published by settlement.
    pub settlements: Vec<EditSettlement>,
}

impl PublishedBatch {
    /// Returns the stage assigned to a published batch.
    pub const fn stage(&self) -> PublicationStage {
        PublicationStage::PostPublishHostEffects
    }

    /// Consumes the batch and yields only its actions in order.
    pub fn into_actions(self) -> impl Iterator<Item = UiAction> {
        self.actions.into_iter().map(|action| action.action)
    }
}

/// An edit carried by a controller's authored event, independent of its authored payload.
#[derive(Debug, Clone, PartialEq)]
pub struct AuthoredEdit {
    /// Absolute or relative edit to apply.
    pub mode: EditMode,
    /// Lifecycle phase of the proposed edit.
    pub phase: EditPhase,
    /// Input or host reason for the proposal.
    pub reason: ChangeReason,
    /// Transaction shared by the edit session.
    pub tx: TransactionId,
}

impl From<&CoreEditProposal> for AuthoredEdit {
    fn from(proposal: &CoreEditProposal) -> Self {
        Self {
            mode: proposal.mode.clone(),
            phase: proposal.phase,
            reason: proposal.reason,
            tx: proposal.tx,
        }
    }
}

/// A deferred authored event whose entire handler awaits a host decision.
#[derive(Debug, Clone)]
pub struct ConfirmationRequest {
    pub(crate) event: AuthoredEvent,
    pub(crate) actions: SmallVec<[(ActionId, SmolStr); 2]>,
}

impl ConfirmationRequest {
    /// Returns the authored event awaiting confirmation.
    pub fn event(&self) -> &AuthoredEvent {
        &self.event
    }

    /// Returns the action IDs and names awaiting confirmation.
    pub fn actions(&self) -> &[(ActionId, SmolStr)] {
        &self.actions
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Terminal status of a published edit transaction.
pub enum SettlementOutcome {
    /// The authoritative writer accepted the edit.
    Applied {
        /// Revision of the accepted value.
        revision: u64,
    },
    /// The writer rejected the proposal.
    Rejected,
    /// A newer value replaced the edit's base revision.
    Superseded,
    /// The edit's target no longer owns its live identity.
    Retired,
}

/// Terminal result for an edit settled by the local publication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditSettlement {
    /// Transaction whose edit was settled.
    pub tx: TransactionId,
    /// Generation-sensitive identity of the edited occupant.
    pub occupant: OccupantId,
    /// Result of settling the transaction.
    pub outcome: SettlementOutcome,
}

/// An action and the authored event edit that caused it, when present.
#[derive(Debug, Clone, PartialEq)]
pub struct PublishedAction {
    /// Action queued for application dispatch.
    pub action: UiAction,
    /// Original edit metadata for an authored action, when applicable.
    pub edit: Option<AuthoredEdit>,
    /// Authority of the write route, if this action carries an edit.
    pub writer: Option<WriterAuthority>,
    /// Live occupant identity associated with the proposal.
    pub occupant: Option<OccupantId>,
    pub(crate) stamp: Option<AuthoredActionStamp>,
    pub(crate) target: Option<OccupantId>,
    pub(crate) surface: Option<OccupantId>,
    pub(crate) missing_occupant: bool,
}

impl PublishedAction {
    /// Returns the edit phase stored in the action or its authored metadata.
    pub fn edit_phase(&self) -> Option<EditPhase> {
        self.edit
            .as_ref()
            .map(|edit| edit.phase)
            .or(match self.action {
                UiAction::SetPath { phase, .. } => Some(phase),
                _ => None,
            })
    }

    /// Checks an action delayed across further publications. A cancel closes the edit
    /// named by its transaction and original occupant, including after retirement.
    pub fn is_deliverable_in(&self, tree: &UiTree) -> bool {
        if self.edit_phase() == Some(EditPhase::Cancel) {
            return self.action.surface().tree == tree.id();
        }
        self.is_live(tree)
    }
}

/// Layout and time inputs for one surface frame.
#[derive(Debug, Clone, Copy)]
pub struct SurfaceFrameInput {
    /// Root to lay out and extract.
    pub root: NodeId,
    /// Logical viewport used by layout.
    pub viewport: ViewportMetrics,
    surface: UiSurface,
    mapping: Option<SurfaceMapping>,
    frame_epoch: Option<u64>,
    monotonic_ns: Option<u64>,
    wall_clock_motion: bool,
    /// Elapsed time supplied by the host, in seconds.
    pub delta_seconds: f32,
    /// Sizing strategy used by the surface root.
    pub root_sizing: RootSizing,
    /// Whether to extract a fresh draw list even when paint is clean.
    pub force_extract: bool,
}

impl SurfaceFrameInput {
    /// Creates frame input from logical metrics, scale, and elapsed seconds.
    pub fn new(root: NodeId, viewport: ViewportMetrics, scale: f32, delta_seconds: f32) -> Self {
        let [width, height] = viewport.size;
        Self {
            root,
            viewport,
            surface: UiSurface::ScreenOverlay {
                width,
                height,
                scale_factor: scale,
            },
            mapping: None,
            frame_epoch: None,
            monotonic_ns: None,
            wall_clock_motion: false,
            delta_seconds,
            root_sizing: RootSizing::Surface,
            force_extract: false,
        }
    }

    /// Identifies a logical frame shared by several presenting roots in one tree.
    /// Pass the same epoch to each root and advance it on each new frame. Without an
    /// explicit epoch, each surface step advances its tree, suitable for a single root.
    #[must_use]
    pub fn with_frame_epoch(mut self, epoch: u64) -> Self {
        self.frame_epoch = Some(epoch);
        self
    }

    /// Supplies the monotonic clock used for this frame's wake decision.
    #[must_use]
    pub fn with_clock(mut self, clock: fret_core::FrameClockSample) -> Self {
        self.frame_epoch = Some(clock.frame_epoch);
        self.monotonic_ns = Some(clock.monotonic_ns);
        self.delta_seconds = clock.dt_seconds;
        self
    }

    /// Uses successive monotonic timestamps for Real motion and the supplied step for Sim.
    #[must_use]
    pub fn with_wall_clock(self, clock: fret_core::FrameClockSample) -> Self {
        Self {
            wall_clock_motion: true,
            ..self.with_clock(clock)
        }
    }

    /// Samples the frame's chosen clock before publishing new motion targets.
    pub fn catch_up_motion(self, tree: &mut UiTree) {
        if let Some(clock) = self.clock() {
            if self.wall_clock_motion {
                tree.catch_up_frame_clock(clock);
            } else {
                tree.catch_up_frame_step(clock);
            }
        }
    }

    /// Returns the injected frame clock, when present.
    pub fn clock(self) -> Option<fret_core::FrameClockSample> {
        Some(fret_core::FrameClockSample {
            frame_epoch: self.frame_epoch?,
            dt_seconds: self.delta_seconds,
            monotonic_ns: self.monotonic_ns?,
        })
    }

    /// Matches geometry and glyph density to the actual render surface.
    #[must_use]
    pub fn for_surface(mut self, surface: UiSurface) -> Self {
        self.surface = surface;
        self.mapping = None;
        self
    }

    /// Uses one mapping for the input extent, draw stream and target.
    #[must_use]
    pub fn with_mapping(mut self, mapping: SurfaceMapping) -> Self {
        let root_font_size = self.viewport.root_font_size;
        self.viewport = mapping.into();
        self.viewport.root_font_size = root_font_size;
        self.surface = mapping.render_surface();
        self.mapping = Some(mapping);
        self
    }

    /// Returns the host's frame epoch, when present.
    pub fn frame_epoch(self) -> Option<u64> {
        self.frame_epoch
    }

    /// Returns the explicit logical-to-physical mapping, when supplied.
    pub fn mapping(self) -> Option<SurfaceMapping> {
        self.mapping
    }

    /// Returns the surface geometry used for rendering.
    pub fn render_surface(self) -> UiSurface {
        self.surface
    }

    /// Returns the physical scale used by rendering and layout.
    pub fn scale_factor(self) -> f32 {
        self.surface.scale_factor()
    }

    /// Publishes layout dimensions before flushing surface bindings.
    pub fn publish_metrics(self, tree: &UiTree, store: &mut DataStore) {
        let (dpi, scale) = if let Some(mapping) = self.mapping {
            (mapping.dpi(), mapping.scale())
        } else if matches!(self.surface, UiSurface::WorldSpace3D { .. }) {
            (1.0, 1.0)
        } else {
            (self.scale_factor(), self.scale_factor())
        };
        store.set_surface_metrics(
            tree,
            self.root,
            SurfaceEnvironment::new(self.viewport, dpi, scale),
        );
    }

    /// Resolves layout without advancing the frame clock or extracting paint.
    pub fn layout(self, tree: &mut UiTree, text: &mut TextLayoutCache) {
        self.layout_with_measure(tree, text, |_, _, _, _, _| Size::ZERO);
    }

    /// Resolves layout using caller-provided intrinsic sizes for non-text leaves.
    pub fn layout_with_measure(
        self,
        tree: &mut UiTree,
        text: &mut TextLayoutCache,
        mut measure: impl FnMut(
            NodeId,
            &NodeKind,
            ResolvedTextStyle<'_>,
            Size<Option<f32>>,
            Size<AvailableSpace>,
        ) -> Size<f32>,
    ) {
        let mut pass = LayoutPass::new(self.viewport)
            .for_surface(self.surface)
            .for_root(self.root, self.root_sizing)
            .with_text(text, self.surface.scale_factor())
            .with_measure(&mut measure);
        if let Some(mapping) = self.mapping {
            pass = pass.with_mapping(mapping);
        }
        tree.layout(pass);
    }
}

/// Resolves a frame's layout and its container corrections before overlay paint.
#[derive(Debug)]
pub struct SurfaceFrameLayout<'a> {
    /// Layout and time parameters for this frame.
    pub input: SurfaceFrameInput,
    store: &'a mut DataStore,
    settled: &'a mut bool,
}

impl SurfaceFrameLayout<'_> {
    /// Resolves the frame with the default leaf measurement.
    pub fn layout(self, tree: &mut UiTree, text: &mut TextLayoutCache) {
        self.layout_with_measure(tree, text, |_, _, _, _, _| Size::ZERO);
    }

    /// Uses the same non-text leaf measurement for the initial layout and every correction.
    pub fn layout_with_measure(
        self,
        tree: &mut UiTree,
        text: &mut TextLayoutCache,
        mut measure: impl FnMut(
            NodeId,
            &NodeKind,
            ResolvedTextStyle<'_>,
            Size<Option<f32>>,
            Size<AvailableSpace>,
        ) -> Size<f32>,
    ) {
        self.input.layout_with_measure(tree, text, &mut measure);
        settle_container_metrics(tree, self.store, text, self.input, |input, tree, text| {
            input.layout_with_measure(tree, text, &mut measure);
        });
        *self.settled = true;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Update and extraction status for a completed surface frame.
pub struct SurfaceFrameResult {
    /// Whether the frame rebuilt its draw list.
    pub repainted: bool,
    /// Whether the surface needs continuous frames.
    pub motion_busy: bool,
    /// Complete scheduling demand, including a future one-shot deadline.
    pub wake: fret_core::WakeDemand,
}

/// Borrows the state shared by frames with or without a widget controller.
#[derive(Debug)]
pub struct SurfaceFrame<'a> {
    /// Retained UI tree that owns the surface root.
    pub tree: &'a mut UiTree,
    /// Data store containing the mounted bindings.
    pub store: &'a mut DataStore,
    /// Text shaping and glyph layout cache.
    pub text: &'a mut TextLayoutCache,
    /// Retained paint extraction cache.
    pub paint_cache: &'a mut PaintCache,
    /// Destination for the extracted render commands.
    pub draw_list: &'a mut DrawList,
}

impl SurfaceFrame<'_> {
    /// Resolves mounts and runtime bindings while preserving queued actions and mount deltas.
    pub fn flush<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<(), BlueprintError> {
        self.text.prune_removed(self.tree);
        self.store.flush_mounts(self.tree, mounts)?;
        Ok(())
    }

    /// Publishes queued edits and mounts. The caller can deliver the returned actions to the host.
    pub fn publish<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<PublishedBatch, BlueprintError> {
        self.text.prune_removed(self.tree);
        self.store.publish_frame(self.tree, mounts)
    }

    /// Flushes bindings, runs controller cleanup, advances time, then lays out and paints.
    pub fn step<'mount>(
        self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        prune_controllers: impl FnOnce(&mut UiTree),
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.tree.admit_anim_frame_requests(input.root);
        self.text.prune_removed(self.tree);
        if input.clock().is_some() {
            input.catch_up_motion(self.tree);
            let _ = self.tree.resolve_keymap_deadlines();
        }
        let publication = self
            .store
            .publish_mount_group(self.tree, mounts, Some(input), false);
        if let Some(epoch) = input.frame_epoch {
            self.tree
                .flush_diagnostics(epoch, fret_core::FrameStage::Publication);
        }
        publication?;
        prune_controllers(self.tree);
        Ok(self.finish(input, |input, tree, text| {
            input.layout(tree, text);
            None
        }))
    }

    /// Presents an admitted frame with caller layout and an optional frame-local overlay.
    /// Resolve layout through [`SurfaceFrameLayout`] before returning the overlay.
    /// Use [`Self::finish_with_context`] for a layout procedure that manages its own passes.
    /// In a split frame, admit redraw requests before publication.
    /// Mark paint dirty when the overlay changes and the draw list would otherwise be reused.
    pub fn finish<'overlay>(
        self,
        input: SurfaceFrameInput,
        layout: impl FnOnce(
            SurfaceFrameLayout<'_>,
            &mut UiTree,
            &mut TextLayoutCache,
        ) -> Option<&'overlay mut dyn PaintOverlay>,
    ) -> SurfaceFrameResult {
        self.finish_with_layout(input, |frame| {
            let mut settled = false;
            let overlay = layout(
                SurfaceFrameLayout {
                    input,
                    store: frame.store,
                    settled: &mut settled,
                },
                frame.tree,
                frame.text,
            );
            if !settled {
                // Callers can run the initial layout directly on the tree.
                frame.settle_container_metrics(input, SurfaceFrameInput::layout);
            }
            overlay
        })
    }

    /// Reuses caller measurement when an admitted container needs a layout correction.
    /// Extracts the overlay from the shared context after layout and focus settle.
    pub fn finish_with_context<'overlay, T>(
        self,
        input: SurfaceFrameInput,
        mut context: T,
        mut layout: impl FnMut(&mut T, SurfaceFrameInput, &mut UiTree, &mut TextLayoutCache),
        overlay: impl FnOnce(T) -> Option<&'overlay mut dyn PaintOverlay>,
    ) -> SurfaceFrameResult {
        self.finish_with_layout(input, |frame| {
            layout(&mut context, input, frame.tree, frame.text);
            frame.settle_container_metrics(input, |input, tree, text| {
                layout(&mut context, input, tree, text);
            });
            overlay(context)
        })
    }

    fn finish_with_layout<'overlay>(
        mut self,
        input: SurfaceFrameInput,
        layout: impl FnOnce(&mut Self) -> Option<&'overlay mut dyn PaintOverlay>,
    ) -> SurfaceFrameResult {
        use fret_core::{FrameStage, WakeDemand};

        self.store.advance_frame(self.tree, input);
        let overlay = layout(&mut self);
        self.store.sync_material_paint(self.tree);
        self.tree.reconcile_active_pointer_hover();
        let now = self.tree.frame_monotonic_ns();
        let wake = if let Some(epoch) = input.frame_epoch
            && self.tree.diagnostic_sink().is_some()
        {
            let wake = self.tree.record_surface_wake(input.root, now);
            self.tree
                .flush_diagnostics(epoch, FrameStage::LayoutAndMotion);
            wake
        } else {
            self.tree.surface_wake_demand(input.root, now)
        };
        let repainted = input.force_extract
            || self.tree.has_dirty_surface_visuals(input.root)
            || self.draw_list.font_scope() != self.text.font_scope();
        if !repainted {
            self.tree.observe_frame(self.draw_list);
        } else if let Some(overlay) = overlay {
            extract_draw_list_with_overlay(
                self.tree,
                input.root,
                self.text,
                self.paint_cache,
                input.surface.scale_factor(),
                self.draw_list,
                overlay,
            );
        } else {
            extract_draw_list(
                self.tree,
                input.root,
                self.text,
                self.paint_cache,
                input.surface.scale_factor(),
                self.draw_list,
            );
        }
        self.tree.clear_surface_visuals(input.root);
        self.tree.clear_dirty();
        if let Some(epoch) = input.frame_epoch
            && self.tree.diagnostic_sink().is_some()
        {
            self.tree
                .flush_diagnostics(epoch, FrameStage::ProjectionAndPresent);
        }
        SurfaceFrameResult {
            repainted,
            motion_busy: wake.demand == WakeDemand::ContinuousFrame,
            wake: wake.demand,
        }
    }

    /// Settles proved layout dependencies, then delivers focus requests against the final geometry.
    /// Frame presentation does this before hover reconciliation and draw extraction.
    pub fn settle_container_metrics(
        &mut self,
        input: SurfaceFrameInput,
        layout: impl FnMut(SurfaceFrameInput, &mut UiTree, &mut TextLayoutCache),
    ) {
        settle_container_metrics(self.tree, self.store, self.text, input, layout);
    }
}

fn settle_container_metrics(
    tree: &mut UiTree,
    store: &mut DataStore,
    text: &mut TextLayoutCache,
    input: SurfaceFrameInput,
    mut layout: impl FnMut(SurfaceFrameInput, &mut UiTree, &mut TextLayoutCache),
) {
    if store.pending_layout_feedback(tree, input.root, true) {
        // Each binding consumes an individual metric at most once per independent layout revision.
        // Restricted mounts have already reserved the paint demand of every possible declaration.
        for _ in 0..store.layout_feedback_bound(tree) {
            store.flush(tree);
            layout(input, tree, text);
            if !store.pending_layout_feedback(tree, input.root, true) {
                break;
            }
        }
    }
    store.settle_focus_requests(tree, Some(input.root));
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::{FrameClockSample, NodeStyle, WakeDemand};

    #[test]
    fn idle_wakeup_catches_up_real_tracks_before_a_new_target_and_caps_sim_independently() {
        use fret_core::{
            ClockDomain,
            behaviors::{Animation, KeyframeTrack, MotionProperty},
        };

        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let [real, sim, new] = [(); 3].map(|_| {
            tree.spawn_child(root, NodeKind::Box, NodeStyle::default())
                .unwrap()
        });
        let animation = |delay| Animation {
            delay,
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::Opacity,
                    vec![(0.0, 0.25.into()), (1.0, 1.0.into())],
                )
                .unwrap(),
            ],
            ..Animation::default()
        };
        let mut caches = (TextLayoutCache::new(), PaintCache::new(), DrawList::new());
        let mut step =
            |tree: &mut UiTree, store: &mut DataStore, clock, publish: fn(&mut UiTree, NodeId)| {
                SurfaceFrame {
                    tree,
                    store,
                    text: &mut caches.0,
                    paint_cache: &mut caches.1,
                    draw_list: &mut caches.2,
                }
                .step(
                    SurfaceFrameInput::new(root, ViewportMetrics::new([60.0, 30.0]), 1.0, 0.0)
                        .with_wall_clock(clock),
                    [],
                    |tree| publish(tree, new),
                )
                .unwrap()
            };
        tree.sample_frame_time(1_000_000_000);
        tree.set_animation(real, Some(animation(0.5)));
        let first = step(
            &mut tree,
            &mut store,
            FrameClockSample {
                frame_epoch: 1,
                monotonic_ns: 1_000_000_000,
                dt_seconds: 0.0,
            },
            |_, _| {},
        );
        assert_eq!(
            first.wake,
            WakeDemand::OneShotDeadline {
                deadline_ns: 1_500_000_000
            }
        );
        assert!(!first.motion_busy);
        tree.set_motion_clock_domain(sim, ClockDomain::Sim);
        tree.set_animation(sim, Some(animation(0.0)));
        let second = step(
            &mut tree,
            &mut store,
            FrameClockSample {
                frame_epoch: 2,
                monotonic_ns: 1_500_000_000,
                dt_seconds: 0.1,
            },
            |tree, new| {
                assert_eq!(tree.motion_time_in(ClockDomain::Real).as_secs_f32(), 0.5);
                assert_eq!(tree.motion_time_in(ClockDomain::Sim).as_secs_f32(), 0.1);
                tree.set_animation(
                    new,
                    Some(Animation {
                        duration: 0.05,
                        tracks: vec![
                            KeyframeTrack::new(
                                MotionProperty::Opacity,
                                vec![(0.0, 0.25.into()), (1.0, 1.0.into())],
                            )
                            .unwrap(),
                        ],
                        ..Animation::default()
                    }),
                );
            },
        );
        assert_eq!(second.wake, WakeDemand::ContinuousFrame);
        assert_eq!(tree.style(real).unwrap().opacity, 0.25);
        assert!((tree.style(sim).unwrap().opacity - 0.325).abs() < 1e-6);
        assert_eq!(tree.style(new).unwrap().opacity, 0.25);
    }

    #[test]
    fn frame_clock_advances_caret_and_publishes_expired_shortcut_prefixes() {
        use fret_core::{
            FocusMode, FrameDiagnosticRecord, FrameDiagnosticSink, FrameStage, InputEvent, KeyCode,
            KeyStroke, TreeId,
            input::{KeyBinding, KeyChord},
            text::TextEditConfig,
        };
        use std::sync::{Arc, Mutex};

        #[derive(Default)]
        struct PublicationStages(Mutex<Vec<(u64, FrameStage)>>);
        impl FrameDiagnosticSink for PublicationStages {
            fn on_stage_boundary(
                &self,
                _: TreeId,
                epoch: u64,
                stage: FrameStage,
                records: &[FrameDiagnosticRecord],
            ) {
                if records
                    .iter()
                    .any(|record| matches!(record, FrameDiagnosticRecord::PublicationBatch { .. }))
                {
                    self.0.lock().unwrap().push((epoch, stage));
                }
            }
        }

        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut text = TextLayoutCache::new();
        let mut paint_cache = PaintCache::default();
        let mut draw_list = DrawList::default();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let editor = tree
            .spawn_child(
                root,
                NodeKind::Text("Edit".into()),
                NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
            )
            .unwrap();
        tree.set_text_input(editor, Some(TextEditConfig::default()));
        tree.set_focus(Some(editor));
        tree.set_text_editing(editor, true);
        let stages = Arc::<PublicationStages>::default();
        tree.set_diagnostic_sink(Some(stages.clone()));
        let viewport = ViewportMetrics::new([120.0, 80.0]);
        let mut step =
            |tree: &mut UiTree, store: &mut DataStore, frame_epoch, dt_seconds, monotonic_ns| {
                let input =
                    SurfaceFrameInput::new(root, viewport, 1.0, 0.0).with_clock(FrameClockSample {
                        frame_epoch,
                        dt_seconds,
                        monotonic_ns,
                    });
                SurfaceFrame {
                    tree,
                    store,
                    text: &mut text,
                    paint_cache: &mut paint_cache,
                    draw_list: &mut draw_list,
                }
                .step(input, [], |_| {})
                .unwrap();
            };
        let now = 5_000_000_000;
        step(&mut tree, &mut store, 1, 0.0, now);
        let start = tree.caret_redraw_after(root).unwrap();
        let prefix = KeyStroke::logical(KeyCode::Function(2), Default::default());
        let second = KeyStroke::logical(KeyCode::Function(3), Default::default());
        let mut single = KeyBinding::new(KeyChord::single(prefix.clone()), ActionId(1));
        single.allow_in_text_input = true;
        let mut chord = KeyBinding::new(
            KeyChord::new([prefix.clone().into(), second.into()]).unwrap(),
            ActionId(2),
        );
        chord.allow_in_text_input = true;
        tree.keymap_mut().bind(single);
        tree.keymap_mut().bind(chord);
        assert!(
            tree.dispatch(
                root,
                InputEvent::KeyDown {
                    stroke: prefix,
                    repeat: false
                },
                Default::default()
            )
            .consumed
        );
        let deadline = u64::try_from(tree.key_chord_deadline().unwrap().as_nanos()).unwrap();
        assert!(deadline > now + 200_000_000);

        step(&mut tree, &mut store, 2, 0.1, now + 100_000_000);
        let after_frame = tree.caret_redraw_after(root).unwrap();
        assert!((after_frame - (start - 0.1)).abs() < 0.001);
        assert!(tree.pending_key_chord().is_some());

        // A native adapter may already have sampled this frame's input clock.
        let _ = tree.tick_caret(0.1);
        let after_input = tree.caret_redraw_after(root).unwrap();
        step(&mut tree, &mut store, 3, 0.1, now + 200_000_000);
        assert_eq!(tree.caret_redraw_after(root), Some(after_input));

        step(&mut tree, &mut store, 4, 0.0, deadline);
        assert!(tree.pending_key_chord().is_none());
        let batch = store.publish_frame(&mut tree, []).unwrap();
        assert!(matches!(
            batch.actions.as_slice(),
            [PublishedAction {
                action: UiAction::Trigger {
                    action: ActionId(1),
                    ..
                },
                ..
            }]
        ));
        assert!(
            stages
                .0
                .lock()
                .unwrap()
                .contains(&(4, FrameStage::Publication))
        );
        assert!(
            stages
                .0
                .lock()
                .unwrap()
                .iter()
                .all(|&(_, stage)| stage == FrameStage::Publication)
        );
    }

    #[test]
    fn frame_admission_keeps_requests_made_after_publication_and_on_other_surfaces() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut text = TextLayoutCache::new();
        let mut paint_cache = PaintCache::default();
        let mut draw_list = DrawList::default();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let other = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.request_anim_frame(root);
        tree.request_anim_frame(other);
        let viewport = ViewportMetrics::new([120.0, 80.0]);
        for frame_epoch in [1, 2] {
            let monotonic_ns = frame_epoch * 1_000_000_000;
            let input =
                SurfaceFrameInput::new(root, viewport, 1.0, 0.0).with_clock(FrameClockSample {
                    frame_epoch,
                    dt_seconds: 0.0,
                    monotonic_ns,
                });
            SurfaceFrame {
                tree: &mut tree,
                store: &mut store,
                text: &mut text,
                paint_cache: &mut paint_cache,
                draw_list: &mut draw_list,
            }
            .step(input, [], |tree| {
                assert_eq!(tree.frame_monotonic_ns(), monotonic_ns);
                assert_eq!(
                    tree.surface_wake_demand(root, monotonic_ns).demand,
                    WakeDemand::Parked
                );
                if frame_epoch == 1 {
                    tree.request_anim_frame(root);
                }
            })
            .unwrap();
            let requested = WakeDemand::OneShotDeadline {
                deadline_ns: monotonic_ns,
            };
            assert_eq!(
                tree.surface_wake_demand(other, monotonic_ns).demand,
                requested
            );
            assert_eq!(
                tree.surface_wake_demand(root, monotonic_ns).demand,
                if frame_epoch == 1 {
                    requested
                } else {
                    WakeDemand::Parked
                }
            );
        }
    }

    #[test]
    fn geometry_refresh_and_shared_surface_epochs_advance_time_once() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut text = TextLayoutCache::new();
        let mut paint_cache = PaintCache::default();
        let mut draw_list = DrawList::default();
        let roots = [(); 2].map(|_| tree.spawn(NodeKind::Box, NodeStyle::default()));
        let viewport = ViewportMetrics::new([120.0, 80.0]);
        let initial_time = tree.motion_time();
        for (index, root) in roots.into_iter().enumerate() {
            let input = SurfaceFrameInput::new(root, viewport, 1.0, 0.125).with_frame_epoch(1);
            let before = tree.motion_time();
            let mut frame = SurfaceFrame {
                tree: &mut tree,
                store: &mut store,
                text: &mut text,
                paint_cache: &mut paint_cache,
                draw_list: &mut draw_list,
            };
            frame.flush(std::iter::empty()).unwrap();
            input.layout(frame.tree, frame.text);
            assert_eq!(frame.tree.motion_time(), before);
            frame.step(input, std::iter::empty(), |_| {}).unwrap();
            assert_eq!(
                (tree.motion_time() - initial_time).as_millis(),
                125,
                "surface {index}"
            );
        }
        SurfaceFrame {
            tree: &mut tree,
            store: &mut store,
            text: &mut text,
            paint_cache: &mut paint_cache,
            draw_list: &mut draw_list,
        }
        .step(
            SurfaceFrameInput::new(roots[0], viewport, 1.0, 0.125).with_frame_epoch(2),
            std::iter::empty(),
            |_| {},
        )
        .unwrap();
        assert_eq!((tree.motion_time() - initial_time).as_millis(), 250);
    }
}
