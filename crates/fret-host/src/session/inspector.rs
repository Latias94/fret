use std::sync::Arc;
use std::time::{Duration, Instant};

use fret_core::{
    DirtyFlags, InputEvent, InputResponse, KeyCode, Modifiers, NodeId, TreeId, UiCue, UiTree,
    behaviors::{Layer, LayerKind},
    observe::UiObserver,
};
use fret_data::{DataStore, store::StoreId};
use fret_devtools::{
    BatchTrace, DevTools, DevToolsAction, DevToolsError, FrameTiming, OverlayDescriptor,
    StageTiming, TimingStage,
};

use super::{HostApp, HostedSurface, devtools_skin};
use crate::dock::SurfaceId;

#[derive(Debug, Default)]
pub(super) struct HostInspector {
    tools: DevTools,
    owner: Option<InspectorOwner>,
    pub marks: Vec<OverlayDescriptor>,
    batches: Vec<BatchTrace>,
}

struct InspectorOwner {
    tree: TreeId,
    store: StoreId,
    previous: Option<Arc<dyn UiObserver>>,
    installed: Option<Arc<dyn UiObserver>>,
}

impl std::fmt::Debug for InspectorOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InspectorOwner")
            .field("tree", &self.tree)
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl HostedSurface {
    pub(super) fn inspector_input(
        &mut self,
        surface: SurfaceId,
        app: &mut impl HostApp,
        enabled: bool,
        event: &InputEvent,
    ) -> Result<bool, DevToolsError> {
        let detached = self
            .inspector
            .detach_if_foreign(&mut self.tree, &self.store);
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
        let consumed = self.inspector.tools.pick_input(
            &mut self.tree,
            &mut self.store,
            &mut mounts,
            self.root,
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
    ) -> Result<(), DevToolsError> {
        self.inspector
            .detach_if_foreign(&mut self.tree, &self.store);
        let origin = self.surface_origin();
        let Some(tap) = self.inspector.tools.event_tap() else {
            return Ok(());
        };
        if let Some(event) = event {
            tap.record_input(origin, event, response);
        }
        if self.tree.pending_actions().is_empty() {
            return Ok(());
        }
        let mut mounts: Vec<_> = app.frame_mounts(surface).collect();
        let actions: Vec<_> = self.tree.drain_actions().collect();
        let mut result = Ok(());
        for action in actions {
            if let Some(tap) = self.inspector.tools.event_tap() {
                tap.record_action(&self.store, &action);
            }
            match self.inspector.tools.handle_action(
                &mut self.tree,
                &mut self.store,
                &mut mounts,
                &action,
            ) {
                Ok(DevToolsAction::Forward) => self.tree.emit_action(action),
                Ok(DevToolsAction::Closed) => self.inspector.clear(),
                Ok(_) => {}
                Err(error) => {
                    result = result.and(Err(error));
                }
            }
        }
        self.tree.request_anim_frame(self.root);
        result
    }

    pub(super) fn inspector_cues(&mut self, cues: &[UiCue]) {
        let origin = self.surface_origin();
        if let Some(tap) = self.inspector.tools.event_tap() {
            for cue in cues {
                tap.record_cue(origin, cue);
            }
        }
    }

    pub(super) fn inspector_wants_batch_trace(&self) -> bool {
        self.inspector.tools.wants_batch_trace()
    }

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
        let previous = tree.observer().cloned();
        self.tools
            .open(tree, store, root, root, &devtools_skin::skin()?)?;
        self.owner = Some(InspectorOwner {
            tree: tree.id(),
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

    pub(super) fn detach_if_foreign(&mut self, tree: &mut UiTree, store: &DataStore) -> bool {
        let Some(owner) = self.owner.as_ref() else {
            return false;
        };
        let same_tree = owner.tree == tree.id();
        if same_tree && owner.store == store.id() {
            return false;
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
        mounts: &mut [&mut fret_data::patch::MountedBlueprint],
        bindings: Duration,
        layout_start: Instant,
    ) -> Result<(), DevToolsError> {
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
