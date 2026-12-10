use std::{convert::Infallible, mem};

use crate::{
    NodeId, TreeError, UiTree,
    runtime::{
        ModBlurBreach, ModRuntimeDiagnostic, ModRuntimeLedger, ModRuntimeState, ModRuntimeUsage,
    },
};

/// Identity of one admitted Mod in a retained tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ModRuntimeId(u64);

/// Live resource accounting at the Mod mount's frame preparation boundary.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ModFrameUsage {
    /// Resource counts, including resources still held by exiting snapshots.
    pub resources: ModRuntimeUsage,
    /// Largest live blur radius in density-independent pixels.
    pub blur_radius_dp: f32,
}

/// A quota rollback for one Mod, including optional details about a blur breach.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModFrameDiagnostic {
    /// Mod whose owned presentation was removed.
    pub mod_id: ModRuntimeId,
    /// First sampled breach and the resource ceilings in force.
    pub diagnostic: ModRuntimeDiagnostic,
    /// The out-of-range radius, if the first breach exceeded the blur limit.
    pub blur: Option<ModBlurBreach>,
}

#[derive(Debug)]
struct ModMount {
    id: ModRuntimeId,
    root: Option<NodeId>,
    ledger: ModRuntimeLedger,
    blur_limit_dp: f32,
}

#[derive(Debug, Default)]
pub(super) struct ModRuntime {
    mounts: Vec<ModMount>,
    diagnostics: Vec<ModFrameDiagnostic>,
}

impl UiTree {
    /// Registers the live quota ceilings for an admitted Mod.
    pub fn register_mod_runtime(&mut self, limits: ModFrameUsage) -> ModRuntimeId {
        let id = ModRuntimeId(super::next_identity());
        self.mod_runtime.mounts.push(ModMount {
            id,
            root: None,
            ledger: ModRuntimeLedger::new(limits.resources),
            blur_limit_dp: limits.blur_radius_dp,
        });
        id
    }

    /// Assigns an exclusive presentation subtree to an active Mod. The subtree is removed
    /// on rollback. Mounts must be disjoint in the lexical tree.
    pub fn mount_mod_runtime(&mut self, id: ModRuntimeId, root: NodeId) -> bool {
        if self.kind(root).is_none()
            || self.is_exiting_snapshot(root)
            || self.mod_runtime.mounts.iter().any(|mount| {
                mount.root.is_some_and(|owned| {
                    self.is_lexically_within(root, owned) || self.is_lexically_within(owned, root)
                })
            })
        {
            return false;
        }
        let Some(mount) = self
            .mod_runtime
            .mounts
            .iter_mut()
            .find(|mount| mount.id == id)
        else {
            return false;
        };
        if mount.root.is_some() || mount.ledger.state() != ModRuntimeState::Active {
            return false;
        }
        mount.root = Some(root);
        true
    }

    pub(super) fn check_mod_reparent(
        &self,
        child: NodeId,
        parent: NodeId,
    ) -> Result<(), TreeError> {
        let mut roots = self
            .mod_runtime
            .mounts
            .iter()
            .filter_map(|mount| mount.root);
        let Some(destination) = roots
            .clone()
            .find(|&root| self.is_lexically_within(parent, root))
        else {
            return Ok(());
        };
        if roots.any(|root| {
            root != destination
                && (self.is_lexically_within(root, child) || self.is_lexically_within(child, root))
        }) {
            return Err(TreeError::ModOwnershipConflict);
        }
        Ok(())
    }

    /// Records live resources as the mount realizes them. The first breach latches quarantine
    /// without changing the presentation tree during updates or layout.
    pub fn record_mod_runtime_usage(
        &mut self,
        id: ModRuntimeId,
        usage: ModFrameUsage,
    ) -> Option<ModRuntimeState> {
        let mount = self
            .mod_runtime
            .mounts
            .iter_mut()
            .find(|mount| mount.id == id)?;
        Some(mount.ledger.record_usage_with_blur(
            usage.resources,
            usage.blur_radius_dp,
            mount.blur_limit_dp,
        ))
    }

    /// Reads the current admission state of a registered mount.
    pub fn mod_runtime_state(&self, id: ModRuntimeId) -> Option<ModRuntimeState> {
        self.mod_runtime
            .mounts
            .iter()
            .find(|mount| mount.id == id)
            .map(|mount| mount.ledger.state())
    }

    /// Rolls back an explicitly unmounted Mod and removes its owned subtree.
    pub fn rollback_mod_runtime(&mut self, id: ModRuntimeId) -> bool {
        let Some(mount) = self
            .mod_runtime
            .mounts
            .iter_mut()
            .find(|mount| mount.id == id)
        else {
            return false;
        };
        if mount.ledger.state() == ModRuntimeState::RolledBack {
            return false;
        }
        mount.ledger.mark_rolled_back();
        if let Some(root) = mount.root.take() {
            let _ = self.remove_subtree(root);
        }
        true
    }

    /// Settles all quarantined Mods before frame preparation and borrows the resulting
    /// W603 diagnostics in registration order. Call after recording frame usage.
    pub fn check_mod_frame_quotas(&mut self) -> &[ModFrameDiagnostic] {
        let mut mounts = mem::take(&mut self.mod_runtime.mounts);
        self.mod_runtime.diagnostics.clear();
        for ModMount {
            id, root, ledger, ..
        } in &mut mounts
        {
            let Ok(Some(diagnostic)) = ledger.prepare_frame(|| {
                if let Some(root) = root.take() {
                    let _ = self.remove_subtree(root);
                }
                Ok::<_, Infallible>(())
            }) else {
                continue;
            };
            self.mod_runtime.diagnostics.push(ModFrameDiagnostic {
                mod_id: *id,
                diagnostic,
                blur: ledger.blur_breach(),
            });
        }
        self.mod_runtime.mounts = mounts;
        &self.mod_runtime.diagnostics
    }

    /// Borrows the quota diagnostics emitted at the last frame boundary.
    pub fn last_mod_frame_diagnostics(&self) -> &[ModFrameDiagnostic] {
        &self.mod_runtime.diagnostics
    }
}
