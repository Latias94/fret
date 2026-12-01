use fret_core::{
    NodeId, NodeKind, UiTree,
    layout::{AvailableSpace, Size},
    paint::PaintOverlay,
    text::{ResolvedTextStyle, TextLayoutCache},
};
use fret_data::{
    BlueprintError, DataStore,
    frame::{SurfaceFrame, SurfaceFrameInput, SurfaceFrameResult},
    patch::{MountDelta, MountedBlueprint},
};

use crate::Widgets;

/// Runs a hostless retained surface frame with the built-in widget controllers.
#[derive(Debug)]
pub struct UiSurfaceRuntime<'a> {
    pub frame: SurfaceFrame<'a>,
    pub widgets: &'a mut Widgets,
}

impl UiSurfaceRuntime<'_> {
    pub fn step<'mount>(
        self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.step_with_measure(input, mounts, |_, _, _, _, _| Size::ZERO)
    }

    /// Runs the default embedded frame and includes application paint in its retained draw stream.
    pub fn step_with_overlay<'mount>(
        self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        overlay: &mut dyn PaintOverlay,
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.step_with_layout(
            input,
            |runtime| runtime.flush(mounts),
            |input, tree, text| {
                input.layout(tree, text);
                Some(overlay)
            },
        )
    }

    /// Flushes mounted controls and retained values before layout and paint.
    pub fn step_with_measure<'mount>(
        self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        measure: impl FnMut(
            NodeId,
            &NodeKind,
            ResolvedTextStyle<'_>,
            Size<Option<f32>>,
            Size<AvailableSpace>,
        ) -> Size<f32>,
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.step_with_layout(
            input,
            |runtime| runtime.flush(mounts),
            |input, tree, text| {
                input.layout_with_measure(tree, text, measure);
                None
            },
        )
    }

    fn step_with_layout<'overlay>(
        mut self,
        input: SurfaceFrameInput,
        flush: impl FnOnce(&mut Self) -> Result<(), BlueprintError>,
        layout: impl FnOnce(
            SurfaceFrameInput,
            &mut UiTree,
            &mut TextLayoutCache,
        ) -> Option<&'overlay mut dyn PaintOverlay>,
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        input.publish_metrics(self.frame.tree, self.frame.store);
        flush(&mut self)?;
        Ok(self.finish(input, layout))
    }

    /// Runs an embedded frame and dispatches tracked changes before layout.
    pub fn step_with_mount_deltas<'mount>(
        self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.step_with_layout(
            input,
            |runtime| runtime.flush_with_mount_deltas(mounts, receive),
            |input, tree, text| {
                input.layout(tree, text);
                None
            },
        )
    }

    /// Runs an embedded frame with tracked changes and an application paint overlay.
    pub fn step_with_overlay_and_mount_deltas<'mount>(
        self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        overlay: &mut dyn PaintOverlay,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.step_with_layout(
            input,
            |runtime| runtime.flush_with_mount_deltas(mounts, receive),
            |input, tree, text| {
                input.layout(tree, text);
                Some(overlay)
            },
        )
    }

    /// Synchronizes mounts and widget models before an input-frame layout or paint.
    pub fn flush<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<(), BlueprintError> {
        self.flush_mounts(
            mounts,
            None::<fn(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta)>,
        )
    }

    /// Broadcasts tracked, nonempty mount changes to an external controller before layout.
    /// A mount whose root was removed also delivers its final delta.
    pub fn flush_with_mount_deltas<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
    ) -> Result<(), BlueprintError> {
        self.flush_mounts(mounts, Some(receive))
    }

    fn flush_mounts<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        mut receive: Option<impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta)>,
    ) -> Result<(), BlueprintError> {
        let SurfaceFrame {
            tree, store, text, ..
        } = &mut self.frame;
        text.prune_removed(tree);
        self.widgets.sync_range_focus(tree);
        let mut dispatch = |tree: &mut UiTree,
                            store: &mut DataStore,
                            mount: &MountedBlueprint,
                            retired: Option<MountDelta>,
                            sync_deferred: bool| {
            let attaches = Widgets::attaches_mount(mount);
            if !attaches && receive.is_none() {
                return false;
            }
            let delta = retired.unwrap_or_else(|| mount.take_delta(store));
            let changed = delta != MountDelta::default();
            // Previously deferred range attachments can settle on a clean mount.
            if attaches && (changed || sync_deferred) {
                self.widgets.sync_mount(tree, store, mount, &delta);
            }
            if changed && let Some(receive) = &mut receive {
                receive(tree, store, mount, &delta);
            }
            attaches
                && (!delta.spawned.is_empty()
                    || !delta.props_changed.is_empty()
                    || !delta.sessions_reset.is_empty())
        };
        // Keep the common single-mount frame allocation-free while retaining every mount.
        let mut mounts = mounts.into_iter();
        let mut first = mounts.next();
        let mut remaining: Vec<_> = mounts.collect();
        for mount in first.iter_mut().chain(&mut remaining) {
            let retired = flush_mount(tree, store, mount)?;
            if dispatch(tree, store, mount, retired, true) {
                let retired = flush_mount(tree, store, mount)?;
                dispatch(tree, store, mount, retired, false);
            }
        }
        store.flush(tree);
        // A later mount can reveal or remove nodes in a mount already visited above.
        for mount in first.into_iter().chain(remaining) {
            let retired = retire_missing(tree, store, mount);
            dispatch(tree, store, mount, retired, false);
        }
        self.widgets.prune(tree);
        self.widgets.sync_store(tree, store);
        Ok(())
    }

    /// Advances time and presents a frame after the caller has flushed its mounts.
    pub fn finish<'overlay>(
        self,
        input: SurfaceFrameInput,
        layout: impl FnOnce(
            SurfaceFrameInput,
            &mut UiTree,
            &mut TextLayoutCache,
        ) -> Option<&'overlay mut dyn PaintOverlay>,
    ) -> SurfaceFrameResult {
        let mut fading = false;
        let mut result = self.frame.finish(input, |input, tree, text| {
            let overlay = layout(input, tree, text);
            tree.reconcile_active_pointer_hover();
            fading = self.widgets.tick_scroll_overlays(tree, input.delta_seconds);
            self.widgets.sync_layout(tree);
            overlay
        });
        result.motion_busy |= fading;
        result
    }
}

fn flush_mount(
    tree: &mut UiTree,
    store: &mut DataStore,
    mount: &mut MountedBlueprint,
) -> Result<Option<MountDelta>, BlueprintError> {
    match mount.flush(tree, store) {
        Ok(_) => Ok(None),
        Err(error) => retire_missing(tree, store, mount).map(Some).ok_or(error),
    }
}

fn retire_missing(
    tree: &mut UiTree,
    store: &mut DataStore,
    mount: &mut MountedBlueprint,
) -> Option<MountDelta> {
    let root = mount.root();
    if root == NodeId::default() || mount.tree_id() != tree.id() {
        return None;
    }
    let surface = mount.presenting_surface();
    let missing = tree.kind(root).is_none()
        || (surface != root && surface != NodeId::default() && tree.kind(surface).is_none());
    if missing {
        let delta = mount.unmount(tree, store);
        if mount.root() == NodeId::default() {
            return Some(delta);
        }
    }
    None
}
