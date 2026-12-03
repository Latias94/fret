use std::sync::Arc;

use fret_core::observe::{CoreFrameStats, InvalidationCause, UiObserver};
use fret_core::text::TextLayoutCache;
use fret_core::{DirtyFlags, InputEvent, KeyCode, Modifiers, NodeId};
use fret_data::{frame::SurfaceFrameInput, patch::MountedBlueprint};
use fret_widgets::devtools::{
    VisualAction, VisualBatchTrace, VisualInspector, VisualInspectorError,
};

use super::{HostApp, HostedSurface, app_measure};
use crate::dock::SurfaceId;

pub(super) struct HostInspector {
    panel: VisualInspector,
    observation: Arc<InspectorObserver>,
}

impl std::fmt::Debug for HostInspector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostInspector")
            .field("panel", &self.panel)
            .finish_non_exhaustive()
    }
}

struct InspectorObserver {
    app: Option<Arc<dyn UiObserver>>,
    panel: Arc<dyn UiObserver>,
}

impl UiObserver for InspectorObserver {
    fn on_frame(&self, stats: CoreFrameStats) {
        self.panel.on_frame(stats);
        if let Some(app) = &self.app {
            app.on_frame(stats);
        }
    }

    fn on_invalidation(&self, node: NodeId, flags: DirtyFlags, cause: InvalidationCause) {
        self.panel.on_invalidation(node, flags, cause);
        if let Some(app) = &self.app {
            app.on_invalidation(node, flags, cause);
        }
    }

    fn wants_semantics_fingerprint(&self) -> bool {
        self.panel.wants_semantics_fingerprint()
            || self
                .app
                .as_ref()
                .is_some_and(|app| app.wants_semantics_fingerprint())
    }
}

impl HostedSurface {
    pub(super) fn inspector_input(
        &mut self,
        surface: SurfaceId,
        app: &mut impl HostApp,
        enabled: bool,
        event: &InputEvent,
        text: &mut TextLayoutCache,
    ) -> Result<bool, VisualInspectorError> {
        if enabled
            && matches!(event,
                InputEvent::KeyDown { stroke, .. } | InputEvent::KeyUp { stroke }
                    if stroke.key == KeyCode::Function(12) && stroke.modifiers.without_locks() == Modifiers::default())
        {
            if matches!(event, InputEvent::KeyDown { repeat: false, .. }) {
                if self.inspector.is_some() {
                    self.close_inspector(&mut app.frame_mounts(surface).collect::<Vec<_>>(), text)?;
                } else {
                    let panel = VisualInspector::mount(&mut self.tree, self.root, &mut self.store)?;
                    let observation = Arc::new(InspectorObserver {
                        app: self.tree.observer().cloned(),
                        panel: panel.observer(),
                    });
                    self.tree.set_observer(Some(observation.clone()));
                    self.inspector = Some(HostInspector { panel, observation });
                }
            }
            return Ok(true);
        }
        let Some(inspector) = &mut self.inspector else {
            return Ok(false);
        };
        inspector.panel.pick_input(
            &mut self.tree,
            &mut self.store,
            &mut app.frame_mounts(surface).collect::<Vec<_>>(),
            self.root,
            event,
        )
    }

    pub(super) fn inspector_actions(
        &mut self,
        surface: SurfaceId,
        app: &mut impl HostApp,
        text: &mut TextLayoutCache,
    ) -> Result<(), VisualInspectorError> {
        if self.inspector.is_none() || self.tree.pending_actions().is_empty() {
            return Ok(());
        }
        let mut mounts: Vec<_> = app.frame_mounts(surface).collect();
        let actions: Vec<_> = self.tree.drain_actions().collect();
        let mut result = Ok(());
        for action in actions {
            let response = self
                .inspector
                .as_mut()
                .map_or(Ok(VisualAction::Forward), |inspector| {
                    inspector.panel.handle_action(
                        &mut self.tree,
                        &mut self.store,
                        &mut mounts,
                        &action,
                    )
                });
            match response {
                Ok(VisualAction::Handled) => {}
                Ok(VisualAction::Close) => {
                    let close = self.close_inspector(&mut mounts, text);
                    result = result.and(close);
                }
                Ok(_) => self.tree.emit_action(action),
                Err(error) => result = result.and(Err(error)),
            }
        }
        result
    }

    fn close_inspector(
        &mut self,
        mounts: &mut [&mut MountedBlueprint],
        text: &mut TextLayoutCache,
    ) -> Result<(), VisualInspectorError> {
        if let Some(HostInspector { panel, observation }) = self.inspector.take() {
            let current: Arc<dyn UiObserver> = observation.clone();
            if self
                .tree
                .observer()
                .is_some_and(|registered| Arc::ptr_eq(registered, &current))
            {
                self.tree.set_observer(observation.app.clone());
            }
            panel.close(&mut self.tree, &mut self.store, mounts, text)?;
        }
        Ok(())
    }

    pub(super) fn sync_inspector(
        &mut self,
        surface: SurfaceId,
        input: SurfaceFrameInput,
        text: &mut TextLayoutCache,
        app: &mut impl HostApp,
    ) -> Result<(), VisualInspectorError> {
        if let Some(inspector) = &mut self.inspector {
            input.layout_with_measure(&mut self.tree, text, app_measure(app, surface));
            let panel = &mut inspector.panel;
            panel.set_stats(
                &mut self.store,
                panel.frame_stats(),
                self.frame_stats.batch_breaks,
            );
            if panel.sync(&mut self.tree, &mut self.store)? {
                self.tree.request_anim_frame(self.root);
            }
        }
        Ok(())
    }

    pub(super) fn inspector_wants_batch_trace(&self) -> bool {
        self.inspector
            .as_ref()
            .is_some_and(|inspector| inspector.panel.wants_batch_trace())
    }

    pub(super) fn inspector_batch_trace(
        &mut self,
        trace: impl Iterator<Item = fret_wgpu::BatchBreak>,
    ) {
        if let Some(inspector) = &mut self.inspector {
            inspector
                .panel
                .set_batch_trace(trace.map(|batch| VisualBatchTrace {
                    rect: batch.bounds,
                    instance_start: batch.instance_start,
                    reason: batch.reason,
                }));
            self.tree.request_anim_frame(self.root);
        }
    }
}
