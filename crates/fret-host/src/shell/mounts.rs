use std::time::Duration;

use fret_core::{FrameClockSample, FrameStage, text::TextLayoutCache};
use fret_data::{
    frame::{EditSettlement, PublishedBatch, SurfaceFrameInput},
    runtime::{BundleError, MountedBundle},
};

use super::{HostApp, HostError, HostedSurface, UiSurfaceRuntime};
use crate::{SurfaceId, driver_core::admit_publication};

impl HostedSurface {
    pub(super) fn flush_mounts_with_app(
        &mut self,
        surface: SurfaceId,
        input: Option<SurfaceFrameInput>,
        text: &mut TextLayoutCache,
        app: &mut impl HostApp,
    ) -> Result<(), HostError> {
        if self.store.has_pending_publication(&self.tree) {
            return Ok(());
        }
        let epoch = self.next_native_frame_epoch();
        let mut runtime = self.control_frame(text);
        let result = flush_app_mounts(&mut runtime, app, surface, input);
        runtime
            .frame
            .tree
            .flush_diagnostics(epoch, FrameStage::Publication);
        result?;
        runtime.refresh_input_state();
        self.retry_bundle_receipts(app, surface);
        Ok(())
    }

    pub(super) fn publish_mounts_with_app(
        &mut self,
        surface: SurfaceId,
        text: &mut TextLayoutCache,
        app: &mut impl HostApp,
        frame: Option<(SurfaceFrameInput, FrameClockSample)>,
    ) -> Result<(PublishedBatch, Option<HostError>), HostError> {
        let mut runtime = self.control_frame(text);
        if let Some((input, clock)) = frame {
            runtime.set_frame_metrics(input.with_wall_clock(clock));
            runtime.advance(Duration::ZERO);
        }
        flush_bundles(
            &mut runtime,
            app.frame_bundles(surface),
            frame.map(|(input, _)| input),
        )?;
        let revision = runtime.frame.store.value_revision();
        let (batch, hook_error) = admit_publication(
            runtime,
            None,
            app,
            |app, runtime| app.flush_surface_mounts(surface, runtime),
            |app, runtime| runtime.publish(app.frame_mounts(surface), |_, _, _, _| {}),
        )?;

        // Reconcile committed values before acknowledging receipts, so controllers
        // read the same canonical values as the rest of the surface.
        let changed = revision != self.store.value_revision();
        let mut error = hook_error.map(HostError::from);
        if changed || !batch.settlements.is_empty() || !self.bundle_receipts.is_empty() {
            let mut mounts = app.frame_bundles(surface).peekable();
            if mounts.peek().is_some() {
                for mount in mounts {
                    if changed
                        && let Err(cause) =
                            self.controls
                                .flush_bundle(&mut self.tree, &mut self.store, mount)
                    {
                        self.bundle_receipts.extend(
                            batch
                                .settlements
                                .iter()
                                .copied()
                                .filter(|receipt| mount.is_live_node(receipt.occupant.node)),
                        );
                        error.get_or_insert(cause.into());
                        continue;
                    }
                    self.settle_bundle_edits(mount, &batch.settlements);
                }
                text.prune_removed(&self.tree);
                self.control_frame(text).refresh_input_state();
            }
            self.prune_bundle_receipts();
        }
        Ok((batch, error))
    }

    pub(super) fn retry_bundle_receipts(&mut self, app: &mut impl HostApp, surface: SurfaceId) {
        if self.bundle_receipts.is_empty() {
            return;
        }
        self.prune_bundle_receipts();
        for mount in app.frame_bundles(surface) {
            self.settle_bundle_edits(mount, &[]);
        }
        self.prune_bundle_receipts();
    }

    fn settle_bundle_edits(&mut self, mount: &MountedBundle, settlements: &[EditSettlement]) {
        self.controls
            .settle_bundle_edits(&mut self.tree, &mut self.store, mount, settlements);
        self.prune_bundle_receipts();
        if !self.bundle_receipts.is_empty() {
            self.controls.settle_bundle_edits(
                &mut self.tree,
                &mut self.store,
                mount,
                &self.bundle_receipts,
            );
        }
    }

    fn prune_bundle_receipts(&mut self) {
        self.bundle_receipts.retain(|receipt| {
            receipt.occupant.is_live_in(&self.tree)
                && self.store.edit_settlement_for(receipt.occupant, receipt.tx) == Some(*receipt)
        });
    }
}

pub(super) fn flush_app_mounts(
    runtime: &mut UiSurfaceRuntime<'_>,
    app: &mut impl HostApp,
    surface: SurfaceId,
    input: Option<SurfaceFrameInput>,
) -> Result<(), HostError> {
    flush_bundles(runtime, app.frame_bundles(surface), input)?;
    let revision = runtime.frame.store.value_revision();
    app.flush_surface_mounts(surface, runtime)?;
    if revision != runtime.frame.store.value_revision() {
        flush_bundles(runtime, app.frame_bundles(surface), None)?;
    }
    Ok(())
}

fn flush_bundles<'mount>(
    runtime: &mut UiSurfaceRuntime<'_>,
    mounts: impl Iterator<Item = &'mount mut MountedBundle>,
    mut input: Option<SurfaceFrameInput>,
) -> Result<(), BundleError> {
    let tree = &mut *runtime.frame.tree;
    let store = &mut *runtime.frame.store;
    for mount in mounts {
        if let Some(input) = input.take() {
            mount.check_control_owner(tree, store)?;
            input.publish_metrics(tree, store);
        }
        runtime.controls.flush_bundle(tree, store, mount)?;
    }
    Ok(())
}
