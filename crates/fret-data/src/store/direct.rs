use super::*;

impl DataStore {
    /// Certifies the queued work and upstream sources for a journal-free publication.
    pub(crate) fn can_publish_layout_directly(
        &self,
        tree: &UiTree,
        owner: Option<MountToken>,
        input: bool,
    ) -> bool {
        if self.has_pending_ingress()
            || !self.state.derived_work.is_empty()
            || self.state.localizer.is_some()
            || self.state.environment.locale_revision != Some(None)
            || self
                .mounts
                .values()
                .any(|mount| mount.tree == tree.id() && mount.input.is_some())
        {
            return false;
        }
        let safe_binding = |binding: &Binding| {
            !binding.is_presence
                && binding.effect.is_none()
                && self.mounts.get(&binding.owner).is_none_or(|mount| {
                    !mount.changes.drives_selector(&binding.prop)
                        && mount.changes.presence_default_property(binding.node)
                            != Some(binding.prop.as_str())
                })
                && (is_direct_property(&binding.prop)
                    || binding.prop == "value"
                        && matches!(binding.expr, BindingExpr::Direct(path) if self.is_direct_scalar(path)))
        };
        if let Some(tree) = self.trees.get(&tree.id()) {
            let subs = &tree.subs;
            let matches_owner =
                |binding: &Binding| owner.is_none_or(|owner| owner == binding.owner);
            if !subs.selected_before.is_empty()
                || subs
                    .layout
                    .keys()
                    .any(|token| owner.is_none_or(|owner| owner == *token))
                || subs
                    .work
                    .iter()
                    .filter(|(token, _)| owner.is_none_or(|owner| owner == **token))
                    .flat_map(|(_, work)| work)
                    .any(|&id| {
                        subs.bindings
                            .get(id)
                            .is_some_and(|binding| !safe_binding(binding))
                    })
                || self.staged_paths_since(0).any(|path| {
                    subs.paths.get(&path).is_some_and(|readers| {
                        !readers.selectors.is_empty()
                            || readers.direct.iter().any(|&(id, _)| {
                                let binding = &subs.bindings[id];
                                matches_owner(binding) && !safe_binding(binding)
                            })
                    })
                })
            {
                return false;
            }
        }
        if !input {
            return true;
        }
        let (events, stamps) = tree.queued_authored_input();
        events.is_empty()
            && !self
                .confirmation_decisions
                .iter()
                .any(|(request, _)| request.event.source_occupant().tree == tree.id())
            && tree
                .pending_actions()
                .iter()
                .enumerate()
                .all(|(offset, action)| {
                    let stamp = stamps
                        .binary_search_by_key(&offset, |stamp| stamp.offset)
                        .ok()
                        .map(|index| &stamps[index]);
                    self.is_direct_live_edit(action, stamp, &safe_binding)
                })
    }

    fn is_direct_live_edit(
        &self,
        action: &UiAction,
        stamp: Option<&fret_core::input::AuthoredActionStamp>,
        safe_binding: &impl Fn(&Binding) -> bool,
    ) -> bool {
        let UiAction::SetPath {
            path,
            mode,
            phase: EditPhase::Live,
            channel: None,
            ..
        } = action
        else {
            return false;
        };
        let route_is_scalar = stamp.is_none_or(|stamp| {
            stamp.transition_epoch.is_none()
                && stamp.edit.as_ref().is_none_or(|edit| match edit.writer {
                    None | Some(WriterAuthority::ControlledRequest) => true,
                    Some(
                        WriterAuthority::HostPath(bound) | WriterAuthority::MountedLocalPath(bound),
                    ) => bound == *path,
                    _ => false,
                })
        });
        route_is_scalar
            && self.is_direct_scalar(*path)
            && !self.state.is_redacted(*path)
            && self.state.projection_parent(*path).is_none()
            && self.path_dependents(*path).next().is_none()
            && [&self.watches, &self.row_watches]
                .into_iter()
                .all(|watches| watches.get(path).is_none_or(FxHashSet::is_empty))
            && self.trees.values().all(|tree| {
                tree.subs.paths.get(path).is_none_or(|readers| {
                    readers.selectors.is_empty()
                        && readers
                            .direct
                            .iter()
                            .all(|&(id, _)| safe_binding(&tree.subs.bindings[id]))
                })
            })
            && match mode {
                EditMode::Absolute(value) => self.can_set_value(*path, value),
                EditMode::RelativeDelta(value) | EditMode::ScaleRatio(value) => value.is_finite(),
            }
    }

    fn is_direct_scalar(&self, path: PathId) -> bool {
        self.path_kind(path).is_some_and(|kind| {
            matches!(
                kind,
                ValueKind::F64
                    | ValueKind::I64
                    | ValueKind::Bool
                    | ValueKind::Color
                    | ValueKind::Length
            )
        })
    }

    pub(crate) fn surface_metrics_unchanged(
        &self,
        tree: &UiTree,
        input: crate::frame::SurfaceFrameInput,
    ) -> bool {
        let (dpi, scale) = if let Some(mapping) = input.mapping() {
            (mapping.dpi(), mapping.scale())
        } else if matches!(
            input.render_surface(),
            fret_render::UiSurface::WorldSpace3D { .. }
        ) {
            (1.0, 1.0)
        } else {
            (input.scale_factor(), input.scale_factor())
        };
        self.surface_env
            .get(&(tree.id(), input.root))
            .is_some_and(|surface| {
                surface.metrics_published
                    && surface.last.is_some_and(|last| {
                        last.viewport == input.viewport && last.dpi == dpi && last.scale == scale
                    })
            })
    }
}

fn is_direct_property(name: &str) -> bool {
    matches!(
        name,
        "width"
            | "height"
            | "min-width"
            | "min-height"
            | "max-width"
            | "max-height"
            | "flex-grow"
            | "flex-shrink"
            | "flex-basis"
            | "aspect-ratio"
            | "gap"
            | "row-gap"
            | "column-gap"
            | "top"
            | "right"
            | "bottom"
            | "left"
            | "text-color"
            | "border-color"
    ) || ["padding", "margin"].into_iter().any(|edge| {
        name.strip_prefix(edge)
            .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('-'))
    })
}
