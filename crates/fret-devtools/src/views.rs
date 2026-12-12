use fret_base::WriteRejection;
use fret_core::{
    NodeId, NodeKind, PathId, PseudoState, UiAction, UiTree,
    layout::Length,
    paint::{FullDamageReason, ScrollPaintFallback, SubtreeMissReason},
    semantics::SemanticsFlags,
};
use fret_data::{
    DataStore, UiValue, ValueKind,
    patch::MountedBlueprint,
    store::{InspectedValue, InspectionWriteError, PathInspection, StoreId},
};
use fret_render::{Color, TextureId};
use smol_str::SmolStr;
use std::iter::successors;

use crate::{
    ActionKind, EventRecord, EventTrace, FastPathAttribution, FrameCounters, InputDiagnostic,
    Invalidation, LayoutBlame, NodeDependencyTrace, PerfHistory, ReactiveEdgeDiagnostic,
    ReactivePath, RendererPrepareFallback, Session,
    elements::{ElementRow, node_label},
    skin::{count, list, object},
};

const PAGE_SIZE: usize = 128;

pub(crate) fn elements(session: &Session, tree: &UiTree, can_reset_state: bool) -> UiValue {
    let overlays = session.overlays.toggles;
    let forced = session.preview_mask(tree);
    let selected = session.selected_subject(tree);
    object([
        ("count", count(session.elements.rows().len())),
        ("selected", node_value(selected)),
        ("can_reset_state", can_reset_state.into()),
        (
            "selected_label",
            session
                .elements
                .rows()
                .iter()
                .find(|row| Some(row.node) == selected)
                .map_or(UiValue::Null, |row: &ElementRow| row.label.clone().into()),
        ),
        ("hover", forced.contains(PseudoState::HOVERED).into()),
        (
            "focus_visible",
            forced.contains(PseudoState::FOCUS_VISIBLE).into(),
        ),
        ("active", forced.contains(PseudoState::ACTIVE).into()),
        ("disabled", forced.contains(PseudoState::DISABLED).into()),
        (
            "accessibility",
            selected
                .filter(|_| {
                    session.panel.accessibility_details.is_some_and(|details| {
                        successors(Some(details), |&node| tree.parent(node))
                            .all(|node| tree.eligibility(node).is_painted())
                    })
                })
                .map_or(UiValue::Null, |node| accessibility(tree, node)),
        ),
        ("box_model", overlays.box_model.into()),
        ("clips", overlays.clips.into()),
        ("dirty", overlays.dirty.into()),
        ("batches", overlays.batches.into()),
    ])
}

fn accessibility(tree: &UiTree, node: NodeId) -> UiValue {
    let Some(semantics) = tree.semantics_projection().node(node) else {
        return UiValue::Null;
    };
    let redacted = semantics.flags.contains(SemanticsFlags::SECRET);
    let value = if redacted {
        UiValue::Null
    } else {
        semantics.value.map_or(UiValue::Null, UiValue::from)
    };
    let numeric = semantics
        .numeric
        .filter(|_| !redacted)
        .map_or(UiValue::Null, |numeric| {
            object([
                ("value", numeric.value.into()),
                ("min", numeric.min.into()),
                ("max", numeric.max.into()),
                ("step", numeric.step.into()),
            ])
        });
    object([
        ("role", format!("{:?}", semantics.role).into()),
        (
            "label",
            semantics.label.map_or(UiValue::Null, UiValue::from),
        ),
        (
            "description",
            semantics.description.map_or(UiValue::Null, UiValue::from),
        ),
        (
            "flags",
            names(semantics.flags.iter_names().map(|(name, _)| name)),
        ),
        (
            "actions",
            names(semantics.actions.iter_names().map(|(name, _)| name)),
        ),
        ("value", value),
        ("numeric", numeric),
        ("redacted", redacted.into()),
    ])
}

fn names(names: impl Iterator<Item = &'static str>) -> UiValue {
    let names = names.collect::<Vec<_>>().join(" | ");
    if names.is_empty() {
        UiValue::Null
    } else {
        names.into()
    }
}

impl Session {
    pub(crate) fn project_style(
        &self,
        tree: &UiTree,
        store: &DataStore,
        mounts: &[&mut MountedBlueprint],
    ) -> UiValue {
        let selected = self.selected_subject(tree);
        let properties = selected.and_then(|node| {
            mounts
                .iter()
                .find_map(|mount| mount.style_trace(tree, store, node))
        });
        object([
            ("selected", node_value(selected)),
            ("available", properties.is_some().into()),
            (
                "properties",
                list(properties.into_iter().flatten().map(
                    |(name, value, origin, dependencies)| {
                        object([
                            ("property", name.into()),
                            ("value", value.cloned().unwrap_or(UiValue::Null)),
                            ("origin", origin.into()),
                            (
                                "dependencies",
                                list(dependencies.into_iter().map(|path| path_edge(store, path))),
                            ),
                        ])
                    },
                )),
            ),
        ])
    }
}

pub(crate) fn events(
    session: &Session,
    tree: &UiTree,
    store: &DataStore,
    mounts: &[&mut MountedBlueprint],
) -> UiValue {
    let tap = &session.events;
    let filter = session.event_filter;
    let containers: Vec<_> = session
        .container_diagnostics(tree)
        .map(LayoutBlame::model)
        .collect();
    object([
        (
            "rows",
            list(tap.records(filter).map(|record| event(*record, store))),
        ),
        ("paused", tap.is_paused().into()),
        ("filter", filter.name().into()),
        ("dropped", count(tap.dropped())),
        (
            "input_trace",
            list(
                session
                    .input_trace
                    .diagnostics(tree)
                    .map(InputDiagnostic::model),
            ),
        ),
        (
            "layout_blame",
            containers.first().cloned().unwrap_or(UiValue::Null),
        ),
        ("container_diagnostics", UiValue::List(containers.into())),
        (
            "node_dependencies",
            session
                .node_dependencies(tree, store, mounts.iter().map(|mount| &**mount))
                .as_ref()
                .map_or(UiValue::Null, NodeDependencyTrace::model),
        ),
        (
            "wake",
            session
                .wake_diagnostics(tree, tree.frame_monotonic_ns())
                .as_ref()
                .map_or(UiValue::Null, |wake| wake.model()),
        ),
    ])
}

fn event(record: EventRecord, store: &DataStore) -> UiValue {
    fn action_kind(kind: ActionKind) -> &'static str {
        match kind {
            ActionKind::Trigger(_) => "Trigger",
            ActionKind::Edit { .. } => "SetPath",
            ActionKind::DragDrop => "DragDrop",
            ActionKind::DragEnd => "DragEnd",
            ActionKind::DragCancel => "DragCancel",
            ActionKind::ExternalFileDrop => "ExternalFileDrop",
            ActionKind::Other => "Other",
        }
    }

    let (category, kind, detail) = match record.trace {
        EventTrace::Input {
            kind,
            target,
            seat,
            consumed,
        } => (
            "input",
            enum_name(kind),
            object([
                ("target", node_value(target)),
                ("seat", seat.0.into()),
                ("consumed", consumed.into()),
            ]),
        ),
        EventTrace::Route(route) => (
            "routing",
            enum_name(route.kind),
            object([
                ("target", node_value(route.target)),
                ("seat", route.seat.0.into()),
                ("consumed", route.consumed.into()),
            ]),
        ),
        EventTrace::Action {
            kind,
            source,
            destination,
            source_kind,
            seat,
            transaction,
        } => {
            let (category, id, phase, path, redacted) = match kind {
                ActionKind::Trigger(id) => {
                    ("action", id.0.into(), UiValue::Null, UiValue::Null, false)
                }
                ActionKind::Edit { path, phase } => {
                    let path = path.filter(|&path| !store.is_diagnostic_redacted(path));
                    (
                        "edit",
                        UiValue::Null,
                        enum_name(phase),
                        path.map_or(UiValue::Null, |path| path.0.into()),
                        path.is_none(),
                    )
                }
                _ => ("action", UiValue::Null, UiValue::Null, UiValue::Null, false),
            };
            (
                category,
                action_kind(kind).into(),
                object([
                    ("source", node_value(source)),
                    ("target", node_value(destination)),
                    ("action_id", id),
                    ("provenance", source_kind.map_or(UiValue::Null, enum_name)),
                    ("seat", seat.map_or(UiValue::Null, |seat| seat.0.into())),
                    (
                        "transaction",
                        transaction.map_or(UiValue::Null, |id| count(id.0)),
                    ),
                    ("phase", phase),
                    ("path", path),
                    ("redacted", redacted.into()),
                ]),
            )
        }
        EventTrace::Cue {
            source,
            trigger,
            haptic,
            source_kind,
            seat,
        } => (
            "cue",
            enum_name(trigger),
            object([
                ("source", node_value(Some(source))),
                ("haptic", enum_name(haptic)),
                ("provenance", enum_name(source_kind)),
                ("seat", seat.0.into()),
            ]),
        ),
    };
    object([
        ("id", count(record.sequence)),
        ("category", category.into()),
        ("kind", kind),
        ("surface", node_value(Some(record.surface.root))),
        ("detail", detail),
    ])
}

pub(crate) fn perf(history: &PerfHistory, counters: Option<FrameCounters>) -> UiValue {
    object([
        ("available", history.is_available().into()),
        ("frames", count(history.frames().len())),
        ("fast_paths", fast_paths(history.attribution())),
        (
            "series",
            list(history.series().into_iter().map(|series| {
                object([
                    (
                        "id",
                        format!("{:?}-{:?}", series.stage, series.device).into(),
                    ),
                    ("stage", enum_name(series.stage)),
                    ("device", enum_name(series.device)),
                    (
                        "latest_ms",
                        history
                            .latest(series)
                            .map_or(UiValue::Null, |time| (time.as_secs_f64() * 1000.0).into()),
                    ),
                ])
            })),
        ),
        (
            "counters",
            counters.map_or(UiValue::Null, |stats| {
                object([
                    ("live_nodes", count(stats.live_nodes)),
                    ("spawned", count(stats.spawned)),
                    ("removed", count(stats.removed)),
                    ("invalidations", count(stats.invalidations)),
                    ("layout_passes", count(stats.layout_passes)),
                    ("affine_refreshes", count(stats.affine_refreshes)),
                    ("input_events", count(stats.input_events)),
                    ("draw_commands", count(stats.draw_commands)),
                    ("glyphs", count(stats.glyphs)),
                ])
            }),
        ),
    ])
}

fn fast_paths(stats: &FastPathAttribution) -> UiValue {
    let paint = stats.paint_sampled().then_some(stats);
    let renderer = stats.renderer_prepare_sampled().then_some(stats);
    object([
        (
            "subtree_hits",
            paint.map_or(UiValue::Null, |stats| count(stats.subtree_hits)),
        ),
        (
            "subtree_misses",
            paint.map_or(UiValue::Null, |stats| {
                reasons(SubtreeMissReason::ALL, |reason| {
                    stats.subtree_misses(reason)
                })
            }),
        ),
        (
            "scroll_hits",
            paint.map_or(UiValue::Null, |stats| count(stats.scroll_hits)),
        ),
        (
            "scroll_rebuilds",
            paint.map_or(UiValue::Null, |stats| count(stats.scroll_rebuilds)),
        ),
        (
            "scroll_visible",
            paint.map_or(UiValue::Null, |stats| count(stats.scroll_visible)),
        ),
        (
            "scroll_fallbacks",
            paint.map_or(UiValue::Null, |stats| {
                reasons(ScrollPaintFallback::ALL, |reason| {
                    stats.scroll_fallbacks(reason)
                })
            }),
        ),
        (
            "damage_incremental",
            paint.map_or(UiValue::Null, |stats| count(stats.damage_incremental)),
        ),
        (
            "damage_full",
            paint.map_or(UiValue::Null, |stats| {
                reasons(FullDamageReason::ALL, |reason| stats.damage_full(reason))
            }),
        ),
        (
            "renderer_prepare_hits",
            renderer.map_or(UiValue::Null, |stats| count(stats.renderer_prepare_hits)),
        ),
        (
            "renderer_prepare_fallbacks",
            renderer.map_or(UiValue::Null, |stats| {
                reasons(RendererPrepareFallback::ALL, |reason| {
                    stats.renderer_prepare_fallbacks(reason)
                })
            }),
        ),
    ])
}

#[cfg(test)]
mod perf_tests {
    use super::*;
    use fret_core::paint::PaintExtractionStats;
    use std::num::NonZeroUsize;

    #[test]
    fn unsampled_fast_paths_are_distinct_from_measured_zero_hits() {
        let mut history = PerfHistory::new(NonZeroUsize::MIN);
        let paths =
            |history: &PerfHistory| perf(history, None).as_object().unwrap()["fast_paths"].clone();
        let view = paths(&history);
        assert!(
            view.as_object()
                .unwrap()
                .values()
                .all(|value| *value == UiValue::Null)
        );

        history
            .attribution_mut()
            .record_paint(PaintExtractionStats::default());
        let view = paths(&history);
        let view = view.as_object().unwrap();
        assert_eq!(view["subtree_hits"], count(0));
        assert_eq!(view["renderer_prepare_hits"], UiValue::Null);

        history
            .attribution_mut()
            .record_renderer_prepare(Err(RendererPrepareFallback::FirstFrame));
        let view = paths(&history);
        let view = view.as_object().unwrap();
        assert_eq!(view["renderer_prepare_hits"], count(0));
        assert_ne!(view["renderer_prepare_fallbacks"], UiValue::Null);
    }
}

fn reasons<Reason: std::fmt::Debug + Copy>(
    reasons: impl IntoIterator<Item = Reason>,
    missed: impl Fn(Reason) -> u64,
) -> UiValue {
    list(reasons.into_iter().map(|reason| {
        object([
            ("reason", enum_name(reason)),
            ("count", count(missed(reason))),
        ])
    }))
}

#[derive(Default)]
pub(crate) struct StoreView {
    selected: Option<PathId>,
    draft_seed: Option<DraftSeed>,
    paused_draft: Option<PausedDraft>,
    draft_redacted: bool,
    issue: Option<WriteRejection>,
    page: usize,
    query: SmolStr,
}

struct DraftSeed {
    store: StoreId,
    path: PathId,
    revision: u64,
    draft_revision: u64,
}

struct PausedDraft {
    value: UiValue,
    follows_seed: bool,
}

impl StoreView {
    pub fn page(&mut self, action: &str) {
        match action {
            "first" => self.page = 0,
            "previous" => self.page = self.page.saturating_sub(1),
            "next" => self.page = self.page.saturating_add(1),
            _ => {}
        }
    }

    fn sync_draft(
        &mut self,
        store: &mut DataStore,
        draft: PathId,
        has_live_draft: impl FnOnce() -> bool,
    ) {
        let Some(path) = self.selected else {
            return;
        };
        let Some(revision) = store.revision(path) else {
            return;
        };
        if self.draft_seed.as_ref().is_some_and(|seed| {
            seed.store != store.id()
                || seed.path != path
                || seed.revision == revision
                || store.revision(draft) != Some(seed.draft_revision)
                || has_live_draft()
        }) || self
            .issue
            .as_ref()
            .is_some_and(|issue| issue.code == InspectionWriteError::RevisionConflict.code())
        {
            return;
        }
        let Some(info) = store.inspect_path(path) else {
            return;
        };
        if !info.writable {
            return;
        }
        let value = match info.value {
            InspectedValue::Public(value) => format_draft(value),
            InspectedValue::Uninitialized => Some(String::new()),
            InspectedValue::Redacted => None,
        };
        let Some(value) = value else {
            return;
        };
        let _ = store.set(draft, value.into());
        self.draft_seed = store.revision(draft).map(|draft_revision| DraftSeed {
            store: store.id(),
            path,
            revision,
            draft_revision,
        });
    }

    fn write(&mut self, store: &mut DataStore, draft: PathId, input: Option<&UiValue>) {
        let Some(path) = self.selected else {
            return;
        };
        let result = (|| {
            let info = store
                .inspect_path(path)
                .ok_or_else(|| rejection(InspectionWriteError::UnknownPath))?;
            if matches!(info.value, InspectedValue::Redacted) {
                return Err(rejection(InspectionWriteError::Redacted));
            }
            let seed = self.draft_seed.as_ref();
            if seed.is_some_and(|seed| {
                seed.store != store.id()
                    || seed.path != path
                    || store.revision(path) != Some(seed.revision)
            }) {
                return Err(rejection(InspectionWriteError::RevisionConflict));
            }
            let value = match input {
                Some(input) => input.clone(),
                None => {
                    let text = store
                        .public_value(draft)
                        .and_then(UiValue::as_str)
                        .unwrap_or_default();
                    seed.and_then(|_| parse_draft(info.kind, text))
                        .ok_or_else(|| WriteRejection {
                            code: "invalid-draft".into(),
                            message: "The draft does not match the path's value type".into(),
                        })?
                }
            };
            match seed {
                Some(seed) => store.edit_inspected_path_if_revision(path, seed.revision, value),
                None => store.edit_inspected_path(path, value),
            }
            .map_err(rejection)
        })();
        match result {
            Ok(_) => {
                self.issue = None;
                self.draft_seed = None;
                self.sync_draft(store, draft, || false);
            }
            Err(issue) => self.issue = Some(issue),
        }
    }

    fn project(
        &mut self,
        store: &DataStore,
        query: &str,
        excluded_prefix: &str,
    ) -> StoreProjection {
        if self.query != query {
            self.query = query.into();
            self.page = 0;
        }
        let query = query.trim().to_lowercase();
        let includes = |name: &str, public: bool| {
            !name.starts_with(excluded_prefix)
                && (query.is_empty() || public && name.to_lowercase().contains(&query))
        };
        let total = store
            .inspect_paths(usize::MAX)
            .filter(|(_, name, value)| includes(name, value.is_some()))
            .count();
        let last = total.saturating_sub(1) / PAGE_SIZE;
        self.page = self.page.min(last);
        let rows = list(
            store
                .inspect_paths(usize::MAX)
                .filter(|(_, name, value)| includes(name, value.is_some()))
                .skip(self.page * PAGE_SIZE)
                .take(PAGE_SIZE)
                .map(|(id, name, value)| {
                    object([
                        ("id", id.0.into()),
                        ("name", value.map_or(UiValue::Null, |_| name.into())),
                        ("redacted", value.is_none().into()),
                        ("selected", (self.selected == Some(id)).into()),
                    ])
                }),
        );
        StoreProjection {
            rows,
            total,
            has_next: self.page < last,
        }
    }
}

struct StoreProjection {
    rows: UiValue,
    total: usize,
    has_next: bool,
}

impl Session {
    pub(crate) fn select_path(&mut self, tree: &mut UiTree, store: &mut DataStore, path: PathId) {
        let prefix = self.panel.mount.namespace().qualify("");
        if self.store_view.selected != Some(path)
            && store.inspect_path(path).is_some_and(|inspection| {
                inspection
                    .name
                    .is_none_or(|name| !name.starts_with(prefix.as_str()))
            })
        {
            if self.store_view.selected.is_some() {
                self.reset_store_draft(tree, store);
            }
            self.store_view.selected = Some(path);
            self.store_view.draft_redacted = false;
            self.store_view.issue = None;
            self.store_view
                .sync_draft(store, self.panel.ports.store_draft, || false);
        }
    }

    pub(crate) fn redact_store_draft(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        let redacted = self
            .store_view
            .selected
            .is_some_and(|path| store.is_diagnostic_redacted(path));
        let nonempty = store
            .public_value(self.panel.ports.store_draft)
            .and_then(UiValue::as_str)
            .is_some_and(|value| !value.is_empty());
        if redacted && (!self.store_view.draft_redacted || nonempty) {
            self.reset_store_draft(tree, store);
            self.store_view.issue = None;
        } else if self.picking && nonempty {
            self.clear_store_draft_port(tree, store);
        }
        self.store_view.draft_redacted = redacted;
    }

    fn reset_store_draft(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        self.store_view.draft_seed = None;
        self.store_view.paused_draft = None;
        self.clear_store_draft_port(tree, store);
    }

    pub(crate) fn pause_store_draft(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        let draft = self.panel.ports.store_draft;
        if let Some(value) = store
            .public_value(draft)
            .filter(|value| value.as_str().is_some_and(|text| !text.is_empty()))
        {
            self.store_view.paused_draft = Some(PausedDraft {
                value: value.clone(),
                follows_seed: self
                    .store_view
                    .draft_seed
                    .as_ref()
                    .is_some_and(|seed| store.revision(draft) == Some(seed.draft_revision)),
            });
            self.clear_store_draft_port(tree, store);
        }
    }

    pub(crate) fn resume_store_draft(&mut self, store: &mut DataStore) {
        if let Some(paused) = self.store_view.paused_draft.take() {
            let draft = self.panel.ports.store_draft;
            let _ = store.set(draft, paused.value);
            if paused.follows_seed
                && let Some(seed) = &mut self.store_view.draft_seed
                && let Some(revision) = store.revision(draft)
            {
                seed.draft_revision = revision;
            }
        }
    }

    fn clear_store_draft_port(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        let draft = self.panel.ports.store_draft;
        let mount = &self.panel.mount;
        let editors: Vec<_> = mount
            .live_nodes()
            .filter(|&node| {
                mount
                    .write_binding(node, "value")
                    .is_some_and(|binding| binding.path == draft)
            })
            .collect();
        tree.reset_interactive_subtrees(editors.iter().copied());
        for editor in editors {
            if matches!(tree.kind(editor), Some(NodeKind::Text(_)))
                && let Ok(mut node) = tree.node_mut(editor)
            {
                let _ = node.set_text("");
            }
        }
        // Advance the revision even if a live edit already cleared the text, so a queued
        // cancellation cannot restore the previously published draft as its baseline.
        if !store.set(draft, "".into()) {
            let _ = store.set(draft, " ".into());
            let _ = store.set(draft, "".into());
        }
    }

    pub(crate) fn apply_draft(&mut self, store: &mut DataStore, input: Option<&UiValue>) {
        self.store_view
            .write(store, self.panel.ports.store_draft, input);
    }

    pub(crate) fn project_store(&mut self, store: &mut DataStore, tree: &UiTree) -> UiValue {
        let draft = self.panel.ports.store_draft;
        self.store_view.sync_draft(store, draft, || {
            tree.pending_actions()
                .iter()
                .any(|action| matches!(action, UiAction::SetPath { path, .. } if *path == draft))
                || tree.focused_seats().any(|(_, node)| {
                    tree.is_text_editing(node)
                        && self
                            .panel
                            .mount
                            .write_binding(node, "value")
                            .is_some_and(|binding| binding.path == draft)
                })
        });
        let query = store
            .public_value(self.panel.ports.store_query)
            .and_then(UiValue::as_str)
            .unwrap_or_default();
        let prefix = self.panel.mount.namespace().qualify("");
        let StoreProjection {
            rows,
            total,
            has_next,
        } = self.store_view.project(store, query, &prefix);
        let selected = self
            .store_view
            .selected
            .and_then(|path| store.inspect_path_with_tree(path, tree))
            .map_or(UiValue::Null, |info| {
                let invalidation = |node| {
                    self.live_invalidation(tree, node)
                        .map_or(UiValue::Null, invalidation)
                };
                path_info(store, info, |subscriber| {
                    if subscriber.tree == tree.id() {
                        invalidation(subscriber.node)
                    } else {
                        UiValue::Null
                    }
                })
            });
        let issue = self
            .store_view
            .issue
            .as_ref()
            .map_or(UiValue::Null, |issue| {
                object([
                    ("code", issue.code.clone().into()),
                    ("message", issue.message.clone().into()),
                ])
            });
        object([
            ("rows", rows),
            ("count", count(total)),
            ("page", count(self.store_view.page + 1)),
            ("has_previous", (self.store_view.page > 0).into()),
            ("has_next", has_next.into()),
            ("selected", selected),
            (
                "reactive_edges",
                self.store_view
                    .selected
                    .and_then(|path| ReactiveEdgeDiagnostic::inspect(store, path))
                    .as_ref()
                    .map_or(UiValue::Null, ReactiveEdgeDiagnostic::model),
            ),
            ("issue", issue),
            (
                "last_invalidation",
                self.selected_subject(tree)
                    .and_then(|node| self.live_invalidation(tree, node))
                    .map_or(UiValue::Null, invalidation),
            ),
        ])
    }
}

fn path_info(
    store: &DataStore,
    info: PathInspection<'_>,
    invalidated: impl Fn(fret_data::store::BindingSubscriber<'_>) -> UiValue,
) -> UiValue {
    let (value, status, text_editable) = match info.value {
        InspectedValue::Public(value) => (value.clone(), "public", format_draft(value).is_some()),
        InspectedValue::Redacted => (UiValue::Null, "redacted", false),
        InspectedValue::Uninitialized => (UiValue::Null, "uninitialized", true),
    };
    object([
        ("id", info.id.0.into()),
        (
            "name",
            if matches!(info.value, InspectedValue::Redacted) {
                UiValue::Null
            } else {
                info.name.map_or(UiValue::Null, UiValue::from)
            },
        ),
        ("kind", info.kind.map_or(UiValue::Null, enum_name)),
        ("origin", enum_name(info.origin)),
        ("status", status.into()),
        ("value", value),
        ("revision", info.revision.map_or(UiValue::Null, count)),
        ("writable", info.writable.into()),
        ("text_editable", (text_editable && info.writable).into()),
        (
            "dependencies",
            list(
                info.dependencies
                    .into_iter()
                    .map(|path| path_edge(store, path)),
            ),
        ),
        (
            "dependents",
            list(
                info.dependents
                    .into_iter()
                    .map(|path| path_edge(store, path)),
            ),
        ),
        (
            "subscribers",
            list(info.subscribers.into_iter().map(|subscriber| {
                object([
                    ("node", node_value(Some(subscriber.node))),
                    ("tree", enum_name(subscriber.tree)),
                    ("property", subscriber.property.into()),
                    ("last_invalidation", invalidated(subscriber)),
                ])
            })),
        ),
    ])
}

fn path_edge(store: &DataStore, path: PathId) -> UiValue {
    ReactivePath::inspect(store, path).model()
}

fn rejection(error: InspectionWriteError) -> WriteRejection {
    WriteRejection {
        code: error.code().into(),
        message: error.to_string().into(),
    }
}

fn invalidation(invalidation: Invalidation) -> UiValue {
    object([
        ("node", node_value(Some(invalidation.node))),
        ("flags", i64::from(invalidation.flags.bits()).into()),
        ("cause", enum_name(invalidation.cause)),
    ])
}

pub(crate) fn payload_path(payload: Option<&UiValue>) -> Option<PathId> {
    let payload = payload?;
    let id = payload
        .as_i64()
        .and_then(|id| u32::try_from(id).ok())
        .or_else(|| payload.as_str()?.parse().ok())?;
    Some(PathId(id))
}

fn parse_draft(kind: Option<ValueKind>, text: &str) -> Option<UiValue> {
    let trimmed = text.trim();
    if kind != Some(ValueKind::Str) && trimmed == "null" {
        return Some(UiValue::Null);
    }
    Some(match kind {
        Some(ValueKind::Bool) => trimmed.parse::<bool>().ok()?.into(),
        Some(ValueKind::I64) => trimmed.parse::<i64>().ok()?.into(),
        Some(ValueKind::U64) => trimmed.parse::<u64>().ok()?.into(),
        Some(ValueKind::F64) => trimmed.parse::<f64>().ok()?.into(),
        Some(ValueKind::Vec2) => UiValue::Vec2(components(trimmed)?),
        Some(ValueKind::Vec3) => UiValue::Vec3(components(trimmed)?),
        Some(ValueKind::Vec4) => UiValue::Vec4(components(trimmed)?),
        Some(ValueKind::Color) => UiValue::Color(Color::from_hex(trimmed).or_else(|| {
            let [r, g, b, a] = components(trimmed)?;
            Some(Color::from_linear(r, g, b, a))
        })?),
        Some(ValueKind::Length) => parse_length(trimmed)?.into(),
        Some(ValueKind::Texture) => UiValue::Texture(TextureId(trimmed.parse().ok()?)),
        None | Some(ValueKind::Str) => text.into(),
        Some(ValueKind::Null | ValueKind::List | ValueKind::Object) => return None,
    })
}

fn components<const N: usize>(text: &str) -> Option<[f32; N]> {
    let mut values = text
        .split(|ch: char| ch == ',' || ch.is_ascii_whitespace())
        .filter(|part| !part.is_empty());
    let mut output = [0.0; N];
    for value in &mut output {
        *value = values.next()?.parse().ok()?;
    }
    values.next().is_none().then_some(output)
}

fn format_draft(value: &UiValue) -> Option<String> {
    Some(match value {
        UiValue::Null => "null".into(),
        UiValue::Bool(value) => value.to_string(),
        UiValue::I64(value) => value.to_string(),
        UiValue::U64(value) => value.to_string(),
        UiValue::F64(value) => value.to_string(),
        UiValue::Str(value) => value.to_string(),
        UiValue::Vec2(values) => format_components(*values),
        UiValue::Vec3(values) => format_components(*values),
        UiValue::Vec4(values) => format_components(*values),
        UiValue::Color(value) => format_components(value.to_array()),
        UiValue::Length(value) => format_length(*value)?,
        UiValue::Texture(value) => value.0.to_string(),
        UiValue::List(_) | UiValue::Object(_) => return None,
    })
}

fn format_components<const N: usize>(values: [f32; N]) -> String {
    values.map(|value| value.to_string()).join(", ")
}

type LengthUnit = (&'static str, fn(f32) -> Length);

const LENGTH_UNITS: [LengthUnit; 7] = [
    ("px", Length::Px),
    ("%", Length::Percent),
    ("vw", Length::Vw),
    ("vh", Length::Vh),
    ("vmin", Length::Vmin),
    ("vmax", Length::Vmax),
    ("rem", Length::Rem),
];

fn parse_length(value: &str) -> Option<Length> {
    match value {
        "auto" => Some(Length::Auto),
        "min-content" => Some(Length::MinContent),
        "max-content" => Some(Length::MaxContent),
        _ => LENGTH_UNITS
            .into_iter()
            .find_map(|(name, unit)| Some(unit(value.strip_suffix(name)?.parse().ok()?))),
    }
}

fn format_length(value: Length) -> Option<String> {
    Some(match value {
        Length::Auto => "auto".into(),
        Length::MinContent => "min-content".into(),
        Length::MaxContent => "max-content".into(),
        Length::Px(value) => format!("{value}px"),
        Length::Percent(value) => format!("{value}%"),
        Length::Vw(value) => format!("{value}vw"),
        Length::Vh(value) => format!("{value}vh"),
        Length::Vmin(value) => format!("{value}vmin"),
        Length::Vmax(value) => format!("{value}vmax"),
        Length::Rem(value) => format!("{value}rem"),
        Length::SafeInset(..) | Length::Calc(_) => return None,
    })
}

pub(crate) fn node_value(node: Option<NodeId>) -> UiValue {
    node.map_or(UiValue::Null, |node| node_label(node).into())
}

pub(crate) fn enum_name(value: impl std::fmt::Debug) -> UiValue {
    format!("{value:?}").into()
}
