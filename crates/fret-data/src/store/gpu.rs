use super::*;

type Surface = (TreeId, NodeId);

impl DataStore {
    /// Sets the shared GPU ceiling for restricted mounts in this store.
    /// The host supplies their available capacity after accounting for its other leases.
    pub fn set_gpu_device_limits(
        &mut self,
        limits: GpuAdmissionLimits,
    ) -> Result<(), ValidationIssue> {
        self.reap_dropped_mounts();
        self.gpu_total(None)?.check(limits, SourceSpan::default())?;
        self.gpu_device_limits = Some(limits);
        Ok(())
    }

    /// Sets an additional aggregate ceiling for one presenting surface.
    pub fn set_gpu_surface_limits(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        limits: GpuAdmissionLimits,
    ) -> Result<(), ValidationIssue> {
        self.reap_dropped_mounts();
        let surface = (tree.id(), tree.interaction_root(surface));
        self.gpu_total(Some(surface))?
            .check(limits, SourceSpan::default())?;
        self.gpu_surface_limits.insert(surface, limits);
        Ok(())
    }

    fn gpu_reservations(&self) -> impl Iterator<Item = (Surface, GpuAdmissionBudget)> + '_ {
        self.gpu_reservations_except(None)
    }

    fn gpu_reservations_except(
        &self,
        except: Option<MountToken>,
    ) -> impl Iterator<Item = (Surface, GpuAdmissionBudget)> + '_ {
        let staged = self.batch.as_ref().map(|batch| &batch.gpu);
        self.mounts.iter().filter_map(move |(&token, mount)| {
            if Some(token) == except {
                return None;
            }
            let (surface, budget) = staged
                .and_then(|gpu| gpu.get(&token))
                .copied()
                .unwrap_or(mount.gpu);
            Some(((mount.tree, surface), budget))
        })
    }

    pub(crate) fn admit_bundle_gpu(
        &mut self,
        token: MountToken,
        surface: (TreeId, NodeId),
        budget: GpuAdmissionBudget,
    ) -> Checked<()> {
        if self.gpu_device_limits.is_none() && self.gpu_surface_limits.is_empty() {
            return Ok(());
        }
        if let Some(batch) = &mut self.batch
            && batch.stage == PublicationStage::PhaseAStaging
        {
            batch.gpu.insert(token, (surface.1, budget));
            return Ok(());
        }
        check_totals(
            self.gpu_reservations_except(Some(token))
                .chain(std::iter::once((surface, budget))),
            self.gpu_device_limits,
            &self.gpu_surface_limits,
        )
    }

    fn gpu_total(&self, surface: Option<Surface>) -> Checked<GpuAdmissionBudget> {
        self.gpu_reservations()
            .filter_map(|(key, budget)| {
                surface
                    .is_none_or(|surface| key == surface)
                    .then_some(budget)
            })
            .try_fold(GpuAdmissionBudget::default(), |total, budget| {
                total.combine(budget, SourceSpan::default())
            })
    }

    pub(crate) fn stage_gpu_reservation(
        &mut self,
        token: MountToken,
        surface: NodeId,
        candidate: GpuAdmissionBudget,
    ) {
        if self.gpu_device_limits.is_some() || !self.gpu_surface_limits.is_empty() {
            self.batch
                .as_mut()
                .expect("staged publication")
                .gpu
                .insert(token, (surface, candidate));
        }
    }

    pub(crate) fn validate_gpu_reservations(&self) -> Checked<()> {
        if self.gpu_device_limits.is_none() && self.gpu_surface_limits.is_empty() {
            return Ok(());
        }
        check_totals(
            self.gpu_reservations(),
            self.gpu_device_limits,
            &self.gpu_surface_limits,
        )
    }

    pub(crate) fn publish_gpu_reservation(
        &mut self,
        token: MountToken,
        surface: NodeId,
        budget: GpuAdmissionBudget,
    ) {
        self.mounts.get_mut(&token).expect("active mount").gpu = (surface, budget);
    }
}

fn check_totals(
    reservations: impl Iterator<Item = (Surface, GpuAdmissionBudget)>,
    device_limits: Option<GpuAdmissionLimits>,
    surface_limits: &FxHashMap<Surface, GpuAdmissionLimits>,
) -> Checked<()> {
    let span = SourceSpan::default();
    let mut device = GpuAdmissionBudget::default();
    let mut surfaces = FxHashMap::<_, GpuAdmissionBudget>::default();
    for (surface, budget) in reservations {
        if device_limits.is_some() {
            device = device.combine(budget, span)?;
        }
        if surface_limits.contains_key(&surface) {
            let total = surfaces.entry(surface).or_default();
            *total = total.combine(budget, span)?;
        }
    }
    if let Some(limits) = device_limits {
        device.check(limits, span)?;
    }
    for (surface, total) in surfaces {
        total.check(surface_limits[&surface], span)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_validation_visits_each_mount_once_with_many_surface_limits() {
        let mut tree = UiTree::new();
        let limits = GpuAdmissionLimits {
            max_backdrop_blurs: 2,
            max_blur_radius: 5,
            ..Default::default()
        };
        let surface_limits: FxHashMap<_, _> = (0..128)
            .map(|_| {
                (
                    (tree.id(), tree.spawn(NodeKind::Box, Default::default())),
                    limits,
                )
            })
            .collect();
        let reservations = surface_limits.keys().take(8).flat_map(|&surface| {
            [3, 5].map(move |blur_radius| {
                (
                    surface,
                    GpuAdmissionBudget {
                        backdrop_blurs: 1,
                        blur_radius,
                        ..Default::default()
                    },
                )
            })
        });
        let mut visits = 0;
        check_totals(
            reservations.inspect(|_| visits += 1),
            Some(GpuAdmissionLimits {
                max_backdrop_blurs: 16,
                ..limits
            }),
            &surface_limits,
        )
        .unwrap();
        assert_eq!(visits, 16);
    }
}
