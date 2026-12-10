mod structure;

pub(crate) use structure::kinds_compatible;

use std::collections::{BTreeMap, HashMap, HashSet};

use fret_canvas::CanvasGesture;
use fret_core::{
    CoreEditProposal, EditMode, EditPhase, NodeId, OccupantId, SeatId, SurfaceOrigin,
    TransactionId, UiAction, UiTree, input::ContextSlotValue, value::VectorChannel,
};
use fret_data::{FieldKind, UiValue, frame::PublishedAction, patch::MountedBlueprint};
use fret_render::Color;
use smol_str::SmolStr;

use crate::{
    Consensus, DocumentEdit, DocumentEditSink, DocumentId, EditReceipt, EditValue, FieldDraft,
    FieldView, FieldWidgetKind, FieldWidgetRegistry, GroupId, InspectorTargets, InspectorView,
    SchemaId, SectionFolds, SectionView, TargetEdit, TargetId, TargetRef, WriteRejection,
    collections::{MapDrafts, payload_kind},
    color::{ColorEdit, ColorEditKind},
    transaction::rejection,
    view::{FieldSnapshot, Sample, component},
    widgets::widget_gesture_conflict,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InspectorPin {
    #[default]
    FollowSelection,
    Pinned(TargetId),
}

/// One open color picker bound to a specific inspector row, mount, and surface.
#[derive(Debug)]
pub struct ColorEditTarget {
    path: SmolStr,
    generation: (u64, u64),
    mount: NodeId,
    source: NodeId,
    surface: SurfaceOrigin,
    floor: TransactionId,
}

impl ColorEditTarget {
    pub fn path(&self) -> &str {
        &self.path
    }

    fn owns(&self, origin: EditOrigin) -> bool {
        self.source == origin.source.node
            && self.surface == origin.surface
            && self.floor.0 < origin.tx.0
    }
}

/// Owns pane-local state, including drafts. Refresh from the host after applying a receipt,
/// changing the selection, or importing external writes. Edits address the captured targets.
#[derive(Debug, Default)]
pub struct InspectorController {
    selected_document: Option<DocumentId>,
    selection: Vec<TargetRef>,
    pin: InspectorPin,
    pinned: Option<TargetRef>,
    schema: Option<SchemaId>,
    favorites: BTreeMap<SchemaId, Vec<SmolStr>>,
    groups: Vec<(GroupId, Vec<SmolStr>)>,
    fields: HashMap<SmolStr, FieldSnapshot>,
    drafts: HashMap<(SmolStr, Option<VectorChannel>), DraftSession>,
    field_transactions: HashMap<(SmolStr, Option<VectorChannel>), TransactionId>,
    widget_edits: HashMap<SmolStr, (CanvasGesture, FieldBaseline)>,
    driven: HashSet<SmolStr>,
    map: MapDrafts,
    generation: u64,
    structure_revision: u64,
    list_revisions: BTreeMap<SmolStr, u64>,
    pub folds: SectionFolds,
    pub widgets: FieldWidgetRegistry,
    query: SmolStr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EditOrigin {
    source: OccupantId,
    surface: SurfaceOrigin,
    seat: SeatId,
    tx: TransactionId,
}

#[derive(Debug)]
struct DraftSession {
    baseline: FieldBaseline,
    origin: Option<EditOrigin>,
    rgb_only: bool,
    draft: FieldDraft,
}

impl DraftSession {
    fn owner(&self) -> Option<EditOrigin> {
        self.origin.filter(|_| self.draft.issue.is_none())
    }
}

#[derive(Debug)]
struct FieldBaseline {
    generation: (u64, u64),
    samples: Vec<DraftSample>,
}

#[derive(Debug)]
struct DraftSample {
    target: TargetRef,
    value: Option<UiValue>,
    local_override: Option<Option<UiValue>>,
}

impl InspectorController {
    pub fn set_selection(
        &mut self,
        document: DocumentId,
        selection: impl IntoIterator<Item = TargetId>,
    ) {
        let mut unique = HashSet::new();
        let next: Vec<_> = selection
            .into_iter()
            .filter(|&id| unique.insert(id))
            .map(|target| TargetRef { document, target })
            .collect();
        if self.pin == InspectorPin::FollowSelection && self.selection != next {
            self.retire_selection();
        }
        self.selected_document = Some(document);
        self.selection = next;
    }

    pub fn clear_selection(&mut self) {
        if self.pin == InspectorPin::FollowSelection && !self.selection.is_empty() {
            self.retire_selection();
        }
        self.selection.clear();
        self.selected_document = None;
    }

    pub fn pin(&self) -> InspectorPin {
        self.pin
    }

    /// Pins within the current selection's document. The document is captured at this call.
    pub fn set_pin(&mut self, pin: InspectorPin) {
        if self.pin == pin {
            return;
        }
        match pin {
            InspectorPin::FollowSelection => self.change_pin(pin, None),
            InspectorPin::Pinned(target) => {
                let pinned = self
                    .selected_document
                    .map(|document| TargetRef { document, target });
                self.change_pin(pin, pinned);
            }
        }
    }

    pub fn pin_target(&mut self, target: TargetRef) {
        self.change_pin(InspectorPin::Pinned(target.target), Some(target));
    }

    fn change_pin(&mut self, pin: InspectorPin, pinned: Option<TargetRef>) {
        if (self.pin, self.pinned) != (pin, pinned) {
            self.retire_selection();
            self.pin = pin;
            self.pinned = pinned;
        }
    }

    fn retire_selection(&mut self) {
        self.generation += 1;
        self.schema = None;
        self.groups.clear();
        self.fields.clear();
        self.drafts.clear();
        self.field_transactions.clear();
        self.widget_edits.clear();
        self.driven.clear();
        self.map.rows.clear();
        self.list_revisions.clear();
    }

    pub fn targets(&self) -> &[TargetRef] {
        match self.pin {
            InspectorPin::FollowSelection => &self.selection,
            InspectorPin::Pinned(_) => self.pinned.as_slice(),
        }
    }

    /// Refresh these reserved pane slots on selection changes and immediately on document close.
    /// A closed pin masks both keys, including when the context has a foreign fallback.
    pub fn sync_command_context(
        &self,
        tree: &mut UiTree,
        pane: NodeId,
        targets: &dyn InspectorTargets,
    ) {
        let pinned = self
            .pinned
            .filter(|&target| targets.resolve(target).is_some());
        let (target, document, domain) = match self.pin {
            InspectorPin::FollowSelection => (None, None, None),
            InspectorPin::Pinned(_) => match pinned {
                Some(pinned) => (
                    Some(ContextSlotValue::Value(pinned.target.0.to_string().into())),
                    Some(ContextSlotValue::Value(
                        pinned.document.0.to_string().into(),
                    )),
                    Some(pinned.document.context_domain()),
                ),
                None => (
                    Some(ContextSlotValue::Mask),
                    Some(ContextSlotValue::Mask),
                    None,
                ),
            },
        };
        tree.set_command_context_domain(pane, domain);
        tree.set_command_context_slot(pane, "target", target);
        tree.set_command_context_slot(pane, "document", document);
    }

    pub fn set_filter(&mut self, query: impl Into<SmolStr>) {
        self.query = query.into();
    }

    pub fn filter(&self) -> &str {
        &self.query
    }

    /// Restores host-owned preferences in their original order, keeping the first occurrence.
    /// Paths that are absent from the current schema remain available for saving.
    pub fn set_favorites(
        &mut self,
        schema: SchemaId,
        paths: impl IntoIterator<Item = impl Into<SmolStr>>,
    ) {
        let mut seen = HashSet::new();
        let paths: Vec<SmolStr> = paths
            .into_iter()
            .map(Into::into)
            .filter(|path| seen.insert(path.clone()))
            .collect();
        if self.favorites(schema.clone()) == paths {
            return;
        }
        self.favorites_changed(&schema);
        if paths.is_empty() {
            self.favorites.remove(&schema);
        } else {
            self.favorites.insert(schema, paths);
        }
    }

    /// Returns the ordered field paths for a schema, including currently absent paths.
    pub fn favorites(&self, schema: SchemaId) -> &[SmolStr] {
        self.favorites.get(&schema).map_or(&[], Vec::as_slice)
    }

    pub fn is_favorite(&self, schema: SchemaId, path: &str) -> bool {
        self.favorites(schema)
            .iter()
            .any(|favorite| favorite == path)
    }

    /// Toggles a path and returns its new favorite state.
    pub fn toggle_favorite(&mut self, schema: SchemaId, path: impl Into<SmolStr>) -> bool {
        let path = path.into();
        self.favorites_changed(&schema);
        let paths = self.favorites.entry(schema.clone()).or_default();
        if let Some(index) = paths.iter().position(|favorite| *favorite == path) {
            paths.remove(index);
            if paths.is_empty() {
                self.favorites.remove(&schema);
            }
            false
        } else {
            paths.push(path);
            true
        }
    }

    pub fn clear_favorites(&mut self, schema: SchemaId) {
        if self.favorites.remove(&schema).is_some() {
            self.favorites_changed(&schema);
        }
    }

    fn favorites_changed(&mut self, schema: &SchemaId) {
        if self.schema.as_ref() == Some(schema) {
            self.structure_revision += 1;
        }
    }

    /// Changes on list structure edits and changes to the active schema's favorites.
    pub fn structure_revision(&self) -> u64 {
        self.structure_revision
    }

    /// Marks whether the inspected selection's field is driven by an external value source.
    pub fn set_field_driven(&mut self, path: &str, driven: bool) {
        if driven {
            self.driven.insert(path.into());
            self.drafts.retain(|(draft_path, _), _| draft_path != path);
        } else {
            self.driven.remove(path);
        }
    }

    /// A filtered view expands matches without writing the persistent fold preferences.
    pub fn toggle_section(&mut self, group: &GroupId) {
        if self.query.trim().is_empty()
            && let Some(schema) = &self.schema
        {
            let folded = self.folds.is_folded(schema, group);
            self.folds.set(schema.clone(), group.clone(), !folded);
        }
    }

    pub fn view(&self) -> InspectorView {
        let query = self.query.trim().to_lowercase();
        let favorite_paths = self
            .schema
            .as_ref()
            .and_then(|schema| self.favorites.get(schema))
            .map_or(&[][..], Vec::as_slice);
        let favorites: HashSet<&str> = favorite_paths.iter().map(SmolStr::as_str).collect();
        let sections: Vec<_> = self
            .schema
            .iter()
            .flat_map(|schema| {
                self.groups.iter().filter_map(|(group, paths)| {
                    // A group-name match includes all of its fields.
                    let include_all = group.0.to_lowercase().contains(&query);
                    let fields: Vec<_> = paths
                        .iter()
                        .filter_map(|path| {
                            self.field_view(schema, path, &query, include_all, &favorites)
                        })
                        .collect();
                    (!fields.is_empty()).then(|| SectionView {
                        id: group.clone(),
                        expanded: !query.is_empty() || !self.folds.is_folded(schema, group),
                        fields,
                    })
                })
            })
            .collect();
        let mut matched = HashMap::new();
        if !favorites.is_empty() {
            for section in &sections {
                collect_favorites(&section.fields, &mut matched);
            }
        }
        let favorites = favorite_paths
            .iter()
            .filter_map(|path| matched.get(path.as_str()).map(|&field| field.clone()))
            .collect();
        InspectorView {
            schema: self.schema.clone(),
            filter: self.query.clone(),
            favorites,
            sections,
        }
    }

    fn field_view(
        &self,
        schema: &SchemaId,
        path: &str,
        query: &str,
        all: bool,
        favorites: &HashSet<&str>,
    ) -> Option<FieldView> {
        let field = self.fields.get(path)?;
        let all = all || fuzzy_matches(&field.meta.label, query) || fuzzy_matches(path, query);
        let children: Vec<_> = field
            .children
            .iter()
            .filter_map(|path| self.field_view(schema, path, query, all, favorites))
            .collect();
        (all || !children.is_empty()).then(|| {
            field.view(
                self.widgets.resolve(schema, path, &field.meta.kind),
                self.driven.contains(path),
                favorites.contains(path),
                |channel| self.draft(path, channel).cloned(),
                children,
            )
        })
    }

    pub fn draft(&self, path: &str, channel: Option<VectorChannel>) -> Option<&FieldDraft> {
        self.drafts
            .get(&(path.into(), channel))
            .map(|draft| &draft.draft)
    }

    pub fn cancel_field_draft(&mut self, path: &str, channel: Option<VectorChannel>) -> bool {
        self.drafts.remove(&(path.into(), channel)).is_some()
    }

    pub fn write_field(
        &mut self,
        path: &str,
        channel: Option<VectorChannel>,
        value: UiValue,
        sink: &mut DocumentEditSink<'_>,
    ) -> Result<EditReceipt, WriteRejection> {
        self.apply_field_mode(path, channel, EditMode::Absolute(value), sink)
    }

    pub fn apply_field_mode(
        &mut self,
        path: &str,
        channel: Option<VectorChannel>,
        mode: EditMode,
        sink: &mut DocumentEditSink<'_>,
    ) -> Result<EditReceipt, WriteRejection> {
        let key = (path.into(), channel);
        self.drafts.insert(key, self.new_draft(path, None, mode));
        self.commit_field_draft(path, channel, sink)
    }

    /// Validates a picker or drop action against the live catalog immediately before writing.
    pub fn assign_asset(
        &mut self,
        path: &str,
        catalog: &crate::asset::AssetCatalog,
        assignment: crate::asset::AssetAssignment,
        sink: &mut DocumentEditSink<'_>,
    ) -> Result<EditReceipt, WriteRejection> {
        let field = self.writable_field(path)?;
        let reference = catalog.resolve_assignment(&field.meta.kind, assignment)?;
        self.write_field(path, None, reference.into(), sink)
    }

    /// Sends the picker's authoritative linear color to the selected targets.
    pub fn apply_color(
        &mut self,
        path: &str,
        picker: &crate::color::ColorPicker,
        sink: &mut DocumentEditSink<'_>,
    ) -> Result<EditReceipt, WriteRejection> {
        self.write_field(path, None, UiValue::Color(picker.linear()), sink)
    }

    pub fn capture_color_target(
        &self,
        path: &str,
        tree: &UiTree,
        mount: &MountedBlueprint,
        picker: NodeId,
    ) -> Option<ColorEditTarget> {
        let field = self.writable_field(path).ok()?;
        (matches!(
            payload_kind(&field.meta.kind),
            FieldKind::Color | FieldKind::Rgb
        ) && mount.tree_id() == tree.id()
            && mount.is_live_node(picker)
            && tree.kind(picker).is_some())
        .then(|| ColorEditTarget {
            path: path.into(),
            generation: self.row_generation(path),
            mount: mount.root(),
            source: picker,
            surface: tree.surface_origin(tree.interaction_root(picker)),
            floor: TransactionId::allocate(),
        })
    }

    pub fn color_target_is_current(
        &self,
        target: &ColorEditTarget,
        tree: &UiTree,
        mount: &MountedBlueprint,
    ) -> bool {
        target.generation == self.row_generation(target.path())
            && mount.tree_id() == tree.id()
            && target.mount == mount.root()
            && mount.is_live_node(target.source)
            && tree.kind(target.source).is_some()
            && target.surface == tree.surface_origin(tree.interaction_root(target.source))
    }

    /// Retires the target and its preview before closing or replacing the picker.
    pub fn retire_color_target(&mut self, target: ColorEditTarget) {
        self.cancel_color_draft(&target);
    }

    fn cancel_color_draft(&mut self, target: &ColorEditTarget) {
        self.drafts.retain(|(path, _), draft| {
            path != &target.path
                || draft.baseline.generation != target.generation
                || !draft.origin.is_some_and(|origin| target.owns(origin))
        });
    }

    /// Previews locally, then submits one edit against the baseline captured on Begin.
    /// A session completion without its matching Begin never writes to the document.
    pub fn route_color_edit(
        &mut self,
        target: &ColorEditTarget,
        tree: &UiTree,
        mount: &MountedBlueprint,
        edit: ColorEdit,
        sink: &mut DocumentEditSink<'_>,
    ) -> Result<Option<EditReceipt>, WriteRejection> {
        if !self.color_target_is_current(target, tree, mount) {
            self.cancel_color_draft(target);
            return Ok(None);
        }
        if edit.tx.0 <= target.floor.0 {
            return Ok(None);
        }
        let Some(source) = tree.occupant_id(target.source) else {
            return Ok(None);
        };
        let path = target.path();
        let (channel, mode, session) = match edit.kind {
            ColorEditKind::Alpha { session } => (
                Some(VectorChannel::W),
                EditMode::Absolute(UiValue::F64(edit.after.a.into())),
                session,
            ),
            ColorEditKind::Exposure { session, stops } => {
                (None, EditMode::RelativeDelta(stops), session)
            }
            ColorEditKind::Session | ColorEditKind::Eyedropper => {
                (None, EditMode::Absolute(UiValue::Color(edit.after)), true)
            }
            ColorEditKind::OneShot | ColorEditKind::RgbOnly => {
                (None, EditMode::Absolute(UiValue::Color(edit.after)), false)
            }
        };
        let rgb_only = matches!(
            edit.kind,
            ColorEditKind::Eyedropper | ColorEditKind::RgbOnly
        );
        let proposal = CoreEditProposal::new(
            edit.tx,
            edit.phase,
            mode,
            fret_core::ChangeReason::Programmatic,
            SeatId::PRIMARY,
            target.surface,
        );
        self.route_color_proposal(
            (path, channel),
            source,
            &proposal,
            (session, rgb_only),
            sink,
        )
    }

    pub(crate) fn route_color_proposal(
        &mut self,
        address: (&str, Option<VectorChannel>),
        source: OccupantId,
        proposal: &CoreEditProposal,
        (session, rgb_only): (bool, bool),
        sink: &mut DocumentEditSink<'_>,
    ) -> Result<Option<EditReceipt>, WriteRejection> {
        let key = (address.0.into(), address.1);
        let active = self.drafts.get(&key).and_then(DraftSession::owner);
        let owner = EditOrigin {
            source,
            surface: proposal.surface,
            seat: proposal.seat,
            tx: proposal.tx,
        };
        let result = match (session, proposal.phase) {
            (false, EditPhase::Commit) if active.is_none() => {
                if matches!(proposal.mode, EditMode::RelativeDelta(_)) {
                    self.route_field_edit(
                        address,
                        source,
                        &CoreEditProposal {
                            phase: EditPhase::Begin,
                            ..proposal.clone()
                        },
                        sink,
                    )?;
                }
                self.route_field_edit_with_channels(address, source, proposal, rgb_only, sink)
            }
            (true, EditPhase::Begin) if active.is_none() => {
                self.route_field_edit_with_channels(address, source, proposal, rgb_only, sink)
            }
            (true, _)
                if active == Some(owner)
                    && self.drafts[&key].rgb_only == rgb_only
                    && std::mem::discriminant(&self.drafts[&key].draft.mode)
                        == std::mem::discriminant(&proposal.mode) =>
            {
                self.route_field_edit(address, source, proposal, sink)
            }
            _ => return Ok(None),
        };
        if result.is_err() {
            self.drafts.remove(&key);
        }
        result
    }

    pub fn commit_field_draft(
        &mut self,
        path: &str,
        channel: Option<VectorChannel>,
        sink: &mut DocumentEditSink<'_>,
    ) -> Result<EditReceipt, WriteRejection> {
        let key = (path.into(), channel);
        let draft = self
            .drafts
            .get(&key)
            .ok_or_else(|| rejection("edit.missing", "No active field draft"))?;
        let result = self
            .field_edit(
                path,
                channel,
                &draft.baseline,
                &draft.draft.mode,
                draft.rgb_only,
            )
            .and_then(|edit| sink.apply(edit));
        match &result {
            Ok(receipt) => {
                self.observe_field_edit(path, receipt);
                self.drafts.remove(&key);
            }
            Err(issue) => {
                if let Some(session) = self.drafts.get_mut(&key) {
                    session.draft.issue = Some(issue.clone());
                }
            }
        }
        result
    }

    pub(crate) fn route_field_edit(
        &mut self,
        address: (&str, Option<VectorChannel>),
        source: OccupantId,
        proposal: &CoreEditProposal,
        sink: &mut DocumentEditSink<'_>,
    ) -> Result<Option<EditReceipt>, WriteRejection> {
        self.route_field_edit_with_channels(address, source, proposal, false, sink)
    }

    fn route_field_edit_with_channels(
        &mut self,
        (path, channel): (&str, Option<VectorChannel>),
        source: OccupantId,
        proposal: &CoreEditProposal,
        rgb_only: bool,
        sink: &mut DocumentEditSink<'_>,
    ) -> Result<Option<EditReceipt>, WriteRejection> {
        let key = (path.into(), channel);
        let owner = EditOrigin {
            source,
            surface: proposal.surface,
            seat: proposal.seat,
            tx: proposal.tx,
        };
        let phase = proposal.phase;
        let mode = &proposal.mode;
        let current_owner = self.drafts.get(&key).and_then(DraftSession::owner);
        if current_owner != Some(owner) {
            if current_owner.is_some()
                || self
                    .field_transactions
                    .get(&key)
                    .is_some_and(|tx| tx.0 >= owner.tx.0)
                || !matches!(
                    (phase, mode),
                    (EditPhase::Begin, _) | (EditPhase::Commit, EditMode::Absolute(_))
                )
            {
                return Ok(None);
            }
            self.writable_field(path)?;
            self.field_transactions.insert(key.clone(), owner.tx);
            let mut draft = self.new_draft(path, Some(owner), mode.clone());
            draft.rgb_only = rgb_only;
            self.drafts.insert(key.clone(), draft);
        }
        match phase {
            EditPhase::Begin => {}
            EditPhase::Cancel => {
                self.drafts.remove(&key);
            }
            EditPhase::Live | EditPhase::Commit => {
                if let Some(draft) = self.drafts.get_mut(&key) {
                    draft.draft.mode = mode.clone();
                    draft.draft.issue = None;
                }
                if phase == EditPhase::Commit {
                    return self.commit_field_draft(path, channel, sink).map(Some);
                }
            }
        }
        Ok(None)
    }

    /// Advances reflected values between refreshes. List snapshots wait for refresh
    /// so it can detect index changes and retire the old row identities.
    fn observe_field_edit(&mut self, path: &str, receipt: &EditReceipt) {
        if let Some(field) = self
            .fields
            .get_mut(path)
            .filter(|field| !matches!(payload_kind(&field.meta.kind), FieldKind::List(_)))
        {
            let accepted: HashMap<_, _> = receipt
                .applied
                .changes
                .iter()
                .map(|change| (change.target, &change.after))
                .collect();
            for sample in &mut field.samples {
                match accepted.get(&sample.id).copied() {
                    Some(EditValue::Field(value)) => sample.value = Ok(value.clone()),
                    Some(EditValue::Override(Some(value))) => {
                        sample.local_override = Some(Some(value.clone()));
                        sample.value = Ok(value.clone());
                    }
                    _ => {}
                }
            }
        }
    }

    fn new_draft(&self, path: &str, origin: Option<EditOrigin>, mode: EditMode) -> DraftSession {
        DraftSession {
            baseline: self.field_baseline(path),
            origin,
            rgb_only: false,
            draft: FieldDraft { mode, issue: None },
        }
    }

    fn field_baseline(&self, path: &str) -> FieldBaseline {
        FieldBaseline {
            generation: self.row_generation(path),
            samples: self
                .fields
                .get(path)
                .into_iter()
                .flat_map(|field| &field.samples)
                .map(|sample| DraftSample {
                    target: sample.id,
                    value: sample.value.as_ref().ok().cloned(),
                    local_override: sample.local_override.clone(),
                })
                .collect(),
        }
    }

    fn field_edit(
        &self,
        path: &str,
        channel: Option<VectorChannel>,
        baseline: &FieldBaseline,
        mode: &EditMode,
        rgb_only: bool,
    ) -> Result<DocumentEdit, WriteRejection> {
        let field = self.writable_field(path)?;
        if baseline.generation != self.row_generation(path)
            || baseline.samples.len() != field.samples.len()
        {
            return Err(edit_conflict());
        }
        let kind = payload_kind(&field.meta.kind);
        if let Some(channel) = channel
            && !kind.channels().iter().any(|meta| meta.channel == channel)
        {
            return Err(rejection("field.channel", "The channel is unavailable"));
        }
        let changes = field
            .samples
            .iter()
            .zip(&baseline.samples)
            .map(|(sample, baseline)| {
                let current = sample_value(sample)?;
                if baseline.target != sample.id || baseline.local_override != sample.local_override
                {
                    return Err(edit_conflict());
                }
                let next = match mode {
                    EditMode::Absolute(value) => {
                        let unchanged = match channel {
                            Some(channel) => {
                                baseline
                                    .value
                                    .as_ref()
                                    .and_then(|value| component(value, channel))
                                    == component(current, channel)
                            }
                            None => baseline.value.as_ref() == Some(current),
                        };
                        if !unchanged {
                            return Err(edit_conflict());
                        }
                        if rgb_only && matches!(kind, FieldKind::Color) {
                            let alpha = current.as_color().ok_or_else(invalid_value)?.a;
                            let rgb = value.as_color().ok_or_else(invalid_value)?;
                            UiValue::Color(fret_render::Color { a: alpha, ..rgb })
                        } else {
                            value.clone()
                        }
                    }
                    mode @ (EditMode::RelativeDelta(_) | EditMode::ScaleRatio(_)) => {
                        let base = baseline.value.as_ref().ok_or_else(invalid_value)?;
                        let back = channel
                            .map_or_else(|| Some(base.clone()), |channel| component(base, channel));
                        match channel {
                            Some(channel) if back != component(current, channel) => {
                                return Err(edit_conflict());
                            }
                            None if base != current => return Err(edit_conflict()),
                            _ => {}
                        }
                        let back = back.ok_or_else(invalid_value)?;
                        if channel.is_none() && matches!(kind, FieldKind::Color | FieldKind::Rgb) {
                            apply_color_exposure(mode, &back).ok_or_else(invalid_value)?
                        } else {
                            mode.apply_to(&back).ok_or_else(invalid_value)?
                        }
                    }
                };
                let value = match channel {
                    Some(channel) => {
                        merge_channel(current, channel, &next).ok_or_else(invalid_value)?
                    }
                    None => {
                        coerce_value(&field.meta.kind, current, next).ok_or_else(invalid_value)?
                    }
                };
                Ok(value_change(sample, current, value))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(document_edit(field, changes))
    }

    pub(crate) fn begin_widget_edit(
        &mut self,
        path: &str,
        begin: impl FnOnce() -> Option<CanvasGesture>,
    ) -> Option<CanvasGesture> {
        if self.widget_edits.contains_key(path) {
            return None;
        }
        let gesture = begin()?;
        self.widget_edits
            .insert(path.into(), (gesture, self.field_baseline(path)));
        Some(gesture)
    }

    pub(crate) fn prepare_widget_edit(
        &self,
        path: &str,
        gesture: CanvasGesture,
        changed: bool,
        encode: impl FnOnce() -> UiValue,
    ) -> Result<Option<DocumentEdit>, WriteRejection> {
        let (_, baseline) = self
            .widget_edits
            .get(path)
            .filter(|(began, _)| *began == gesture)
            .ok_or_else(widget_gesture_conflict)?;
        changed
            .then(|| self.field_edit(path, None, baseline, &EditMode::Absolute(encode()), false))
            .transpose()
    }

    pub(crate) fn finish_widget_edit(
        &mut self,
        path: &str,
        gesture: CanvasGesture,
        receipt: Option<&EditReceipt>,
    ) -> bool {
        if self
            .widget_edits
            .get(path)
            .is_none_or(|(began, _)| *began != gesture)
        {
            return false;
        }
        self.widget_edits.remove(path);
        if let Some(receipt) = receipt {
            self.observe_field_edit(path, receipt);
        }
        true
    }

    pub fn revert_override(
        &self,
        path: &str,
        sink: &mut DocumentEditSink<'_>,
    ) -> Result<EditReceipt, WriteRejection> {
        let field = self.writable_field(path)?;
        let changes = field
            .samples
            .iter()
            .map(|sample| {
                let current = sample.local_override.clone().ok_or_else(|| {
                    rejection("override.unsupported", "The field has no override")
                })?;
                Ok(TargetEdit {
                    target: sample.id,
                    before: EditValue::Override(current),
                    after: EditValue::Override(None),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        sink.apply(document_edit(field, changes))
    }

    pub fn toggle_keyframe(
        &self,
        path: &str,
        sink: &mut DocumentEditSink<'_>,
    ) -> Result<EditReceipt, WriteRejection> {
        let field = self.writable_field(path)?;
        let remove = field
            .samples
            .iter()
            .all(|sample| matches!(sample.keyframe, Some((_, Some(_)))));
        let changes = field
            .samples
            .iter()
            .map(|sample| {
                let (address, current) = sample.keyframe.clone().ok_or_else(|| {
                    rejection(
                        "keyframe.unsupported",
                        "The field does not support keyframes",
                    )
                })?;
                let next = if remove {
                    None
                } else {
                    Some(current.clone().unwrap_or(sample_value(sample)?.clone()))
                };
                Ok(TargetEdit {
                    target: sample.id,
                    before: EditValue::Keyframe {
                        address,
                        value: current,
                    },
                    after: EditValue::Keyframe {
                        address,
                        value: next,
                    },
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        sink.apply(document_edit(field, changes))
    }

    fn writable_field(&self, path: &str) -> Result<&FieldSnapshot, WriteRejection> {
        let field = self
            .fields
            .get(path)
            .ok_or_else(|| rejection("field.unavailable", "The field is unavailable"))?;
        if self.driven.contains(path) || field.read_only() {
            return Err(rejection(
                "field.read_only",
                field
                    .samples
                    .iter()
                    .find_map(|sample| sample.read_only.clone())
                    .unwrap_or_else(|| "The field is unavailable or read-only".into()),
            ));
        }
        Ok(field)
    }

    pub(crate) fn require_widget(
        &self,
        path: &str,
        kind: FieldWidgetKind,
    ) -> Result<(), WriteRejection> {
        let field = self.writable_field(path)?;
        self.schema
            .as_ref()
            .and_then(|schema| self.widgets.resolve(schema, path, &field.meta.kind))
            .filter(|widget| widget.kind == kind)
            .map(drop)
            .ok_or_else(|| rejection("field.widget", "The field has a different widget"))
    }

    pub(crate) fn retire_dead_input(
        &mut self,
        tree: &UiTree,
        is_live: impl Fn(NodeId) -> bool,
    ) -> bool {
        let previous = self.drafts.len();
        self.drafts.retain(|(path, _), draft| {
            draft.baseline.generation == row_generation(self.generation, &self.list_revisions, path)
                && draft.origin.is_none_or(|origin| {
                    origin.source.is_live_in(tree) && is_live(origin.source.node)
                })
        });
        previous != self.drafts.len()
    }

    pub(crate) fn cancel_published_edit(&mut self, published: &PublishedAction) -> bool {
        let Some(source) = published
            .occupant
            .filter(|_| published.edit_phase() == Some(EditPhase::Cancel))
        else {
            return false;
        };
        let (UiAction::SetPath {
            surface, seat, tx, ..
        }
        | UiAction::Trigger {
            surface, seat, tx, ..
        }) = published.action
        else {
            return false;
        };
        let origin = EditOrigin {
            source,
            surface,
            seat,
            tx,
        };
        let previous = self.drafts.len();
        self.drafts.retain(|_, draft| draft.origin != Some(origin));
        previous != self.drafts.len()
    }

    pub(crate) fn fields_presence(&self, path: &str) -> Option<Consensus<bool>> {
        let field = self.fields.get(path)?;
        Some(Consensus::agree(field.samples.iter().map(|sample| {
            sample
                .value
                .as_ref()
                .map(|value| *value != UiValue::Null)
                .map_err(Clone::clone)
        })))
    }

    pub(crate) fn row_generation(&self, path: &str) -> (u64, u64) {
        row_generation(self.generation, &self.list_revisions, path)
    }
}

fn collect_favorites<'a>(fields: &'a [FieldView], found: &mut HashMap<&'a str, &'a FieldView>) {
    for field in fields {
        if field.favorite {
            found.insert(field.meta.path.as_str(), field);
        }
        collect_favorites(&field.children, found);
    }
}

fn row_generation(
    generation: u64,
    list_revisions: &BTreeMap<SmolStr, u64>,
    path: &str,
) -> (u64, u64) {
    let structure = path
        .match_indices('[')
        .filter_map(|(index, _)| list_revisions.get(&path[..index]).copied())
        .max()
        .unwrap_or(0);
    (generation, structure)
}

fn coerce_value(kind: &FieldKind, current: &UiValue, next: UiValue) -> Option<UiValue> {
    use FieldKind as K;
    use UiValue as V;
    if matches!(kind, K::Optional(_)) && next == V::Null {
        return Some(next);
    }
    let kind = payload_kind(kind);
    let next = match (kind, next) {
        (K::Int { .. }, V::Str(text)) => V::I64(text.trim().parse().ok()?),
        (K::UInt { .. }, V::Str(text)) => V::U64(text.trim().parse().ok()?),
        (K::Float { .. }, V::Str(text)) => V::F64(text.trim().parse().ok()?),
        (K::Float { .. }, V::I64(number)) => V::F64(number as f64),
        (K::Bool, V::Str(text)) => V::Bool(text.trim().parse().ok()?),
        (K::Rgb, V::Color(mut color)) => {
            color.a = current.as_color().map_or(color.a, |current| current.a);
            V::Color(color)
        }
        (_, value) => value,
    };
    let valid = match (kind, &next) {
        (K::Int { min, max }, V::I64(value)) => {
            min.is_none_or(|min| *value >= min) && max.is_none_or(|max| *value <= max)
        }
        (K::UInt { min, max }, V::U64(value)) => {
            min.is_none_or(|min| *value >= min) && max.is_none_or(|max| *value <= max)
        }
        (K::Float { min, max, .. }, V::F64(value)) => {
            value.is_finite()
                && min.is_none_or(|min| *value >= min)
                && max.is_none_or(|max| *value <= max)
        }
        (K::Color | K::Rgb, V::Color(color)) => {
            color.to_array().into_iter().all(f32::is_finite) && (0.0..=1.0).contains(&color.a)
        }
        (_, value) => {
            kind.accepts_value(value)
                && value
                    .as_vector()
                    .is_none_or(|v| v.iter().all(|f| f.is_finite()))
        }
    };
    valid.then_some(next)
}

fn merge_channel(current: &UiValue, channel: VectorChannel, value: &UiValue) -> Option<UiValue> {
    let parsed;
    let value = if let UiValue::Str(text) = value {
        parsed = UiValue::F64(text.trim().parse().ok()?);
        &parsed
    } else {
        value
    };
    match current {
        UiValue::Color(color) => {
            let scalar = value
                .as_f64()
                .or_else(|| value.as_i64().map(|n| n as f64))? as f32;
            if !scalar.is_finite()
                || (channel == VectorChannel::W && !(0.0..=1.0).contains(&scalar))
            {
                return None;
            }
            let mut rgba = color.to_array();
            rgba[channel.index()] = scalar;
            let [r, g, b, a] = rgba;
            Some(UiValue::Color(Color::from_linear(r, g, b, a)))
        }
        _ => channel.merge(current, value),
    }
}

fn sample_value(sample: &Sample) -> Result<&UiValue, WriteRejection> {
    sample
        .value
        .as_ref()
        .map_err(|reason| rejection(&reason.0, "The field value is unavailable"))
}

fn invalid_value() -> WriteRejection {
    rejection(
        "field.invalid_value",
        "The value does not match the field type or range",
    )
}

fn edit_conflict() -> WriteRejection {
    rejection("edit.conflict", "The field changed during the edit")
}

fn value_change(sample: &Sample, current: &UiValue, value: UiValue) -> TargetEdit {
    let (before, after) = match &sample.local_override {
        Some(local) => (
            EditValue::Override(local.clone()),
            EditValue::Override(if *current == value {
                local.clone()
            } else {
                Some(value)
            }),
        ),
        None => (EditValue::Field(current.clone()), EditValue::Field(value)),
    };
    TargetEdit {
        target: sample.id,
        before,
        after,
    }
}

fn document_edit(field: &FieldSnapshot, changes: Vec<TargetEdit>) -> DocumentEdit {
    DocumentEdit {
        label: field.meta.label.clone(),
        path: field.meta.path.clone(),
        changes,
    }
}

/// Subsequence case-insensitive match aligned with `ModelInspector::fuzzy_match_span`.
fn fuzzy_matches(haystack: &str, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let lower = haystack.to_lowercase();
    if lower.contains(query_lower) {
        return true;
    }
    let mut query_chars = query_lower.chars();
    let Some(mut target) = query_chars.next() else {
        return true;
    };
    for ch in lower.chars() {
        if ch == target {
            match query_chars.next() {
                Some(next) => target = next,
                None => return true,
            }
        }
    }
    false
}

/// Applies relative exposure (`RelativeDelta` in EV stops) or linear scale (`ScaleRatio`)
/// to a linear RGBA color while preserving alpha.
fn apply_color_exposure(mode: &EditMode, value: &UiValue) -> Option<UiValue> {
    let color = value.as_color()?;
    let gain = match *mode {
        EditMode::RelativeDelta(ev) if ev.is_finite() => 2.0_f64.powf(ev.clamp(-24.0, 24.0)) as f32,
        EditMode::ScaleRatio(ratio) if ratio.is_finite() && ratio >= 0.0 => ratio as f32,
        _ => return None,
    };
    let next = fret_render::Color {
        r: (color.r * gain).max(0.0),
        g: (color.g * gain).max(0.0),
        b: (color.b * gain).max(0.0),
        a: color.a,
    };
    (next.r.is_finite() && next.g.is_finite() && next.b.is_finite()).then_some(UiValue::Color(next))
}

#[cfg(test)]
mod unsigned_tests {
    use super::*;

    #[test]
    fn unsigned_fields_use_the_numeric_widget_and_preserve_bounds() {
        let kind = FieldKind::UInt {
            min: Some(1),
            max: Some(u64::MAX - 1),
        };
        assert_eq!(crate::FieldKindId::of(&kind), crate::FieldKindId::Int);
        assert_eq!(
            coerce_value(
                &kind,
                &UiValue::Null,
                (u64::MAX - 1).to_string().as_str().into()
            ),
            Some(UiValue::U64(u64::MAX - 1))
        );
        for invalid in [
            "-1",
            "0",
            "1.5",
            "18446744073709551615",
            "18446744073709551616",
        ] {
            assert_eq!(coerce_value(&kind, &UiValue::Null, invalid.into()), None);
        }
    }
}
