mod bundle;

use std::sync::Arc;
use std::time::{Duration, Instant};

use fret_core::{
    DirtyFlags, EditPhase, InputDeviceId, InputEvent, InputResponse, KeyCode, Modifiers, NodeId,
    OccupantId, TreeError, UiCue, UiTree,
    behaviors::{Layer, LayerKind},
    observe::UiObserver,
};
use fret_data::{DataStore, frame::PublishedAction, store::StoreId};
use fret_devtools::{
    BatchTrace, DevTools, DevToolsAction, DevToolsError, DevToolsView, FrameTiming,
    OverlayDescriptor, StageTiming, TimingStage,
};

use self::bundle::BundleInspection;
use super::{HostApp, HostError, HostedSurface, devtools_skin};
use crate::SurfaceId;

#[derive(Debug, Default)]
pub(super) struct HostInspector {
    tools: DevTools,
    appearance: devtools_skin::Appearance,
    bundle: BundleInspection,
    owner: Option<InspectorOwner>,
    pub marks: Vec<OverlayDescriptor>,
    batches: Vec<BatchTrace>,
}

struct InspectorOwner {
    root: OccupantId,
    store: StoreId,
    previous: Option<Arc<dyn UiObserver>>,
    installed: Option<Arc<dyn UiObserver>>,
}

impl std::fmt::Debug for InspectorOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InspectorOwner")
            .field("root", &self.root)
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl HostedSurface {
    pub(super) fn capture_inspector_input(
        &self,
        event: &InputEvent,
    ) -> Option<fret_base::ControlInputSnapshot> {
        let owner = self.inspector.owner.as_ref()?;
        if owner.store != self.store.id() || self.tree.occupant_id(self.root) != Some(owner.root) {
            return None;
        }
        self.inspector.tools.capture_input(&self.tree, event)
    }

    pub(super) fn route_inspector_input(
        &mut self,
        event: &InputEvent,
        snapshot: fret_base::ControlInputSnapshot,
        mut response: InputResponse,
    ) -> InputResponse {
        if self
            .inspector
            .tools
            .route_input(
                &mut self.tree,
                &mut self.store,
                event,
                snapshot,
                &mut response,
            )
            .is_err()
        {
            response.suppressed = true;
        }
        response
    }

    pub(super) fn inspector_input(
        &mut self,
        surface: SurfaceId,
        app: &mut impl HostApp,
        enabled: bool,
        device: InputDeviceId,
        event: &InputEvent,
    ) -> Result<bool, HostError> {
        let detached = self.inspector.detach_if_foreign(
            &mut self.tree,
            &mut self.store,
            self.root,
            app,
            surface,
        );
        if enabled
            && matches!(event,
                InputEvent::KeyDown { stroke, .. } | InputEvent::KeyUp { stroke }
                    if stroke.key == KeyCode::Function(12) && stroke.modifiers.without_locks() == Modifiers::default())
        {
            if !detached && matches!(event, InputEvent::KeyDown { repeat: false, .. }) {
                if self.inspector.tools.is_open() {
                    let mut mounts: Vec<_> = app.frame_mounts(surface).collect();
                    self.inspector
                        .tools
                        .close(&mut self.tree, &mut self.store, &mut mounts)?;
                    self.inspector.clear();
                    self.inspector.bundle.sync(
                        &mut self.tree,
                        &mut self.store,
                        self.root,
                        app.frame_bundles(surface),
                        None,
                    )?;
                } else {
                    self.inspector
                        .open(&mut self.tree, &mut self.store, self.root)?;
                }
            }
            return Ok(true);
        }
        // DevTools owns the matched release even if F12 closed the panel between press and release.
        let mut mounts = Vec::new();
        if self.inspector.tools.is_open() {
            mounts.extend(app.frame_mounts(surface));
        }
        let consumed = self.inspector.tools.pick_input_for_device(
            &mut self.tree,
            &mut self.store,
            &mut mounts,
            self.root,
            device,
            event,
        )?;
        self.inspector.present(&mut self.tree, self.root)?;
        Ok(consumed)
    }

    pub(super) fn inspector_actions(
        &mut self,
        surface: SurfaceId,
        app: &mut impl HostApp,
        event: Option<&InputEvent>,
        response: &InputResponse,
        actions: &mut Vec<PublishedAction>,
    ) -> Result<(), HostError> {
        self.inspector
            .detach_if_foreign(&mut self.tree, &mut self.store, self.root, app, surface);
        let origin = self.surface_origin();
        let Some(tap) = self.inspector.tools.event_tap() else {
            return Ok(());
        };
        if let Some(event) = event {
            tap.record_input(origin, event, response);
        }
        if actions.is_empty() {
            return Ok(());
        }
        let mut mounts: Vec<_> = app.frame_mounts(surface).collect();
        let mut result = Ok(());
        let mut resets = Vec::new();
        actions.retain(|item| {
            if let Some(tap) = self.inspector.tools.event_tap() {
                tap.record_action(&self.store, &item.action);
            }
            let action = self.inspector.tools.handle_action(
                &mut self.tree,
                &mut self.store,
                &mut mounts,
                &item.action,
            );
            match action {
                Ok(DevToolsAction::Forward) => return true,
                Ok(DevToolsAction::Closed) => self.inspector.clear(),
                Ok(DevToolsAction::HardResetState { mount }) => resets.push(mount),
                Ok(_) => {}
                Err(error) => {
                    if result.is_ok() {
                        result = Err(error);
                    }
                }
            }
            false
        });
        for root in resets {
            let Some(mount) = mounts
                .iter_mut()
                .find(|mount| mount.root() == root && mount.tree_id() == origin.tree)
            else {
                result = result.and(Err(DevToolsError::MissingSubjectMount));
                continue;
            };
            let reset = self.inspector.tools.hard_reset_state(
                &mut self.tree,
                &mut self.store,
                &mut self.controls,
                mount,
            );
            if reset.is_ok() {
                actions.retain(|item| {
                    item.edit_phase()
                        .is_none_or(|phase| phase == EditPhase::Cancel)
                        || item.occupant.is_none_or(|source| {
                            source.node != root && !mount.is_live_node(source.node)
                        })
                });
            }
            result = result.and(reset);
        }
        self.tree.request_anim_frame(self.root);
        let result = result.map_err(HostError::from);
        if self.inspector.is_open() {
            return result;
        }
        let cleanup = self.inspector.bundle.sync(
            &mut self.tree,
            &mut self.store,
            self.root,
            app.frame_bundles(surface),
            None,
        );
        result.and(cleanup.map_err(HostError::from))
    }

    pub(super) fn inspector_cues(&mut self, cues: &[UiCue]) {
        let origin = self.surface_origin();
        if let Some(tap) = self.inspector.tools.event_tap() {
            for cue in cues {
                tap.record_cue(origin, cue);
            }
        }
    }

    #[cfg(feature = "backend-wgpu")]
    pub(super) fn inspector_wants_batch_trace(&self) -> bool {
        self.inspector.tools.wants_batch_trace()
    }

    #[cfg(feature = "backend-wgpu")]
    pub(super) fn inspector_batch_trace(
        &mut self,
        trace: impl Iterator<Item = fret_wgpu::BatchBreak>,
    ) {
        let batches: Vec<_> = trace
            .take(512)
            .map(|batch| BatchTrace {
                rect: batch.bounds,
                instance_start: batch.instance_start,
                reason: batch.reason,
            })
            .collect();
        if self.inspector.batches != batches {
            self.inspector.tools.record_batches(batches.iter().copied());
            self.inspector.batches = batches;
            self.tree.request_anim_frame(self.root);
        }
    }
}

impl HostInspector {
    fn open(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        root: NodeId,
    ) -> Result<(), DevToolsError> {
        let occupant = tree.occupant_id(root).ok_or(TreeError::MissingNode)?;
        let previous = tree.observer().cloned();
        self.appearance
            .open(&mut self.tools, tree, store, root, root)?;
        self.owner = Some(InspectorOwner {
            root: occupant,
            store: store.id(),
            previous,
            installed: tree.observer().cloned(),
        });
        if let Err(error) = self.present(tree, root) {
            self.tools.close(tree, store, &mut [])?;
            self.clear();
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn present(&self, tree: &mut UiTree, root: NodeId) -> Result<(), DevToolsError> {
        if let Some(panel) = self.tools.root()
            && !self.tools.is_picking()
            && tree.layer_surface(panel).is_none()
        {
            tree.open_layer(root, Layer::new(panel, LayerKind::Persistent))?;
        }
        Ok(())
    }

    pub(super) fn detach_if_foreign(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        root: NodeId,
        app: &mut impl HostApp,
        surface: SurfaceId,
    ) -> bool {
        let Some(owner) = self.owner.as_ref() else {
            return false;
        };
        let same_tree = owner.root.tree == tree.id();
        if same_tree && owner.store == store.id() {
            if tree.occupant_id(root) == Some(owner.root) {
                return false;
            }
            let _ = self
                .bundle
                .sync(tree, store, root, app.frame_bundles(surface), None);
            let mut mounts: Vec<_> = app.frame_mounts(surface).collect();
            if self.tools.close(tree, store, &mut mounts).is_ok() {
                *self = Self::default();
                return true;
            }
        }
        if same_tree {
            if owner
                .installed
                .as_ref()
                .zip(tree.observer())
                .is_some_and(|(installed, current)| Arc::ptr_eq(installed, current))
            {
                tree.set_observer(owner.previous.clone());
            }
            if let Some(panel) = self.tools.root() {
                let _ = tree.remove_subtree(panel);
            }
        }
        *self = Self::default();
        true
    }

    fn clear(&mut self) {
        self.owner = None;
        self.marks.clear();
        self.batches.clear();
    }

    pub fn is_open(&self) -> bool {
        self.tools.is_open()
    }

    pub fn sync(
        &mut self,
        frame: &mut fret_data::frame::SurfaceFrame<'_>,
        root: fret_core::NodeId,
        app: &mut impl HostApp,
        surface: SurfaceId,
        bindings: Duration,
        layout_start: Instant,
    ) -> Result<(), HostError> {
        frame.tree.flush_observer_invalidations();
        let selected = if self.tools.view() == Some(DevToolsView::Style) && !self.tools.is_picking()
        {
            self.tools.selected()
        } else {
            None
        };
        self.bundle.sync(
            frame.tree,
            frame.store,
            root,
            app.frame_bundles(surface),
            selected,
        )?;
        let mounts = &mut app.frame_mounts(surface).collect::<Vec<_>>();
        if self.tools.is_open() {
            self.appearance
                .refresh(&mut self.tools, frame.tree, frame.store, root, mounts)?;
            self.present(frame.tree, root)?;
        }
        if let Some(tap) = self.tools.perf_tap() {
            let ordinal = tap.frames().next_back().map_or(0, |frame| frame.frame + 1);
            tap.record(FrameTiming {
                frame: ordinal,
                stages: [
                    (
                        TimingStage::Bindings,
                        StageTiming {
                            cpu: Some(bindings),
                            gpu: None,
                        },
                    ),
                    (
                        TimingStage::Layout,
                        StageTiming {
                            cpu: Some(layout_start.elapsed()),
                            gpu: None,
                        },
                    ),
                ]
                .into(),
            });
        }
        self.tools.sync(frame.tree, frame.store, mounts)?;
        if !self.tools.wants_batch_trace() {
            self.batches.clear();
        }
        let marks = self.tools.overlay_descriptors(frame.tree, frame.store);
        if marks != self.marks {
            frame.tree.mark_dirty(root, DirtyFlags::PAINT);
            self.marks = marks;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use fret_base::{CONTROL_TAGS, UiSurfaceRuntime};
    use fret_core::{
        ChangeSource, EditMode, EditPhase, EventKind, PointerButton, PointerId, SeatId, UiAction,
        input::PointerPhase, layout::ViewportMetrics, text::TextLayoutCache,
    };
    use fret_data::{
        BlueprintError, UiValue,
        frame::SurfaceFrameInput,
        parse_blueprint,
        patch::{MountOptions, MountedBlueprint},
    };

    use super::super::{ClipboardService, driver::drain_actions, input::surface_input};
    use super::*;
    use crate::HostWindowId;

    struct App {
        mount: MountedBlueprint,
        resets: Vec<NodeId>,
        actions: Vec<UiAction>,
    }

    impl HostApp for App {
        fn frame_mounts(&mut self, _: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
            std::iter::once(&mut self.mount)
        }

        fn flush_surface_mounts(
            &mut self,
            _: SurfaceId,
            runtime: &mut UiSurfaceRuntime<'_>,
        ) -> Result<(), BlueprintError> {
            runtime.flush_with_mount_deltas(std::iter::once(&mut self.mount), |_, _, _, delta| {
                self.resets.extend_from_slice(&delta.sessions_reset);
            })
        }

        fn unhandled_action(&mut self, _: SurfaceId, action: UiAction) {
            self.actions.push(action);
        }

        fn on_error(&mut self, _: HostWindowId, error: &str) {
            panic!("{error}");
        }
    }

    #[test]
    fn replacing_the_presenting_root_detaches_the_inspector_in_the_same_tree_and_store() {
        struct Observer;
        impl UiObserver for Observer {
            fn on_frame(&self, _: fret_core::observe::CoreFrameStats) {}
        }

        for remove_old_root in [false, true] {
            let mut tree = UiTree::new();
            let old_root = tree.spawn(fret_core::NodeKind::Box, Default::default());
            let new_root = tree.spawn(fret_core::NodeKind::Box, Default::default());
            let observer: Arc<dyn UiObserver> = Arc::new(Observer);
            tree.set_observer(Some(observer.clone()));
            let mut ui = HostedSurface::new(tree, DataStore::new(), Default::default(), old_root);
            ui.inspector
                .open(&mut ui.tree, &mut ui.store, old_root)
                .unwrap();
            let panel = ui.inspector.tools.root().unwrap();
            assert_eq!(ui.tree.layer_surface(panel), Some(old_root));

            ui.root = new_root;
            if remove_old_root {
                assert!(ui.tree.remove_subtree(old_root));
            }
            let mut text = TextLayoutCache::new();
            let input =
                SurfaceFrameInput::new(new_root, ViewportMetrics::new([640.0, 480.0]), 1.0, 0.0);
            ui.step_with_app(SurfaceId::ROOT, input, &mut text, &mut ())
                .unwrap();
            assert!(!ui.inspector.is_open());
            assert!(ui.tree.kind(panel).is_none());
            assert_eq!(ui.tree.kind(old_root).is_none(), remove_old_root);
            assert!(Arc::ptr_eq(ui.tree.observer().unwrap(), &observer));

            let toggle = InputEvent::KeyDown {
                stroke: fret_core::KeyStroke {
                    key: KeyCode::Function(12),
                    modifiers: Modifiers::default(),
                    physical_key: None,
                },
                repeat: false,
            };
            assert!(
                ui.inspector_input(
                    SurfaceId::ROOT,
                    &mut (),
                    true,
                    InputDeviceId::DEFAULT,
                    &toggle
                )
                .unwrap()
            );
            let panel = ui.inspector.tools.root().unwrap();
            assert_eq!(ui.tree.layer_surface(panel), Some(new_root));
        }
    }

    #[test]
    fn hard_reset_cancels_base_capture_and_discards_queued_writes() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let path = store.path("amount");
        assert!(store.set(path, 20.0.into()));
        let mount = parse_blueprint(
            r#"
            @fret(1)

            extern amount: Number = "amount"
            export component Scrubber() {
                drag_number &number(key: "number", value <=> amount, min: 0, max: 100, w: 120dp, h: 32dp) {
                    row {
                        frame &handle(key: "handle", w: 60dp, h: 32dp) as part handle
                        text_input(w: 60dp, h: 32dp) as part input
                    }
                }
            }
            "#,
        )
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Scrubber",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
        let root = mount.root();
        let mut ui = HostedSurface::new(tree, store, Default::default(), root);
        ui.controls
            .attach(&mut ui.tree, &mut ui.store, &mount)
            .unwrap();
        let mut app = App {
            mount,
            resets: Vec::new(),
            actions: Vec::new(),
        };
        let mut text = TextLayoutCache::new();
        let input = SurfaceFrameInput::new(root, ViewportMetrics::new([640.0, 480.0]), 1.0, 0.0);
        ui.step_with_app(SurfaceId::ROOT, input, &mut text, &mut app)
            .unwrap();

        let number = ui.tree.find_by_key(root, "number").unwrap();
        let control = ui.controls.control(number).unwrap();
        let handle = ui.tree.find_by_key(root, "handle").unwrap();
        assert_eq!(ui.controls.part_owner(handle).unwrap().control, control);
        let bounds = ui.tree.bounds(handle).unwrap();
        let point = [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ];
        assert_eq!(ui.tree.hit_test(root, point), Some(handle));
        let pointer = PointerId::Mouse;
        let press = PointerPhase::Down(PointerButton::Primary).at(pointer, point);
        let _ = surface_input(&mut ui, &press, |_| None);
        let drag = PointerPhase::Move([8.0, 0.0]).at(pointer, [point[0] + 8.0, point[1]]);
        let mut response = surface_input(&mut ui, &drag, |_| None);
        let capture = ui.tree.pointer_capture(pointer).expect("scrubber capture");
        assert_eq!(capture.target, handle);
        let mut clipboard = ClipboardService::default();
        let ids = (HostWindowId::PRIMARY, SurfaceId::ROOT);
        let _ = drain_actions(
            &mut app,
            &mut clipboard,
            ids,
            &mut ui,
            Some(&drag),
            &mut response,
            &mut text,
        );
        let [
            UiAction::SetPath {
                phase: EditPhase::Begin,
                tx,
                source,
                ..
            },
            UiAction::SetPath {
                phase: EditPhase::Live,
                tx: live_tx,
                source: live_source,
                ..
            },
        ] = app.actions.as_slice()
        else {
            panic!("expected Begin + Live Base edits, got {:?}", app.actions);
        };
        assert_eq!((*live_tx, *live_source), (*tx, *source));
        let tx = *tx;
        assert_eq!(*source, number);
        app.actions.clear();

        ui.inspector
            .open(&mut ui.tree, &mut ui.store, root)
            .unwrap();
        ui.inspector
            .tools
            .select(
                &mut ui.tree,
                &mut ui.store,
                &mut [&mut app.mount],
                Some(number),
            )
            .unwrap();
        ui.step_with_app(SurfaceId::ROOT, input, &mut text, &mut app)
            .unwrap();
        let reset = ui
            .tree
            .find_by_key(ui.inspector.tools.root().unwrap(), "reset_state")
            .unwrap();
        assert_eq!(
            ui.controls.state(control).unwrap().edit_key().unwrap().tx,
            tx.0
        );
        assert_eq!(ui.tree.pointer_capture(pointer), Some(capture));

        let revision = ui.store.value_revision();
        assert!(
            ui.tree
                .trigger(reset, &EventKind::Click, ChangeSource::Mouse)
        );
        ui.tree.emit_action(UiAction::SetPath {
            source: number,
            path,
            mode: EditMode::RelativeDelta(8.0),
            phase: EditPhase::Live,
            reason: fret_core::ChangeReason::Drag,
            source_kind: ChangeSource::Mouse,
            seat: SeatId::PRIMARY,
            surface: ui.surface_origin(),
            tx,
            channel: None,
        });
        let _ = drain_actions(
            &mut app,
            &mut clipboard,
            ids,
            &mut ui,
            None,
            &mut response,
            &mut text,
        );
        assert!(app.actions.is_empty());
        assert_eq!(response.pointer_lock, Some(false));
        let _ = drain_actions(
            &mut app,
            &mut clipboard,
            ids,
            &mut ui,
            None,
            &mut response,
            &mut text,
        );
        assert!(matches!(app.actions.as_slice(), [UiAction::SetPath {
            source, path: target, phase: EditPhase::Cancel, tx: cancelled, ..
        }] if (*source, *target, *cancelled) == (number, path, tx)));
        assert!(ui.tree.pointer_capture(pointer).is_none());
        assert!(ui.controls.state(control).unwrap().edit_key().is_none());
        assert_eq!(ui.store.get(path).and_then(UiValue::as_f64), Some(20.0));
        assert_eq!(ui.store.value_revision(), revision);

        ui.step_with_app(SurfaceId::ROOT, input, &mut text, &mut app)
            .unwrap();
        assert!(app.resets.contains(&number));
    }
}
