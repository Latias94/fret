use std::collections::{BTreeMap, HashMap};

use fret_base::{BaseRuntime, ControlKind, ControlState, DraftPhase, EditKey, ValuePort};
use fret_core::{
    ChangeReason, ChangeSource, CoreEditProposal, EditMode, EditPhase, EventKind, InputEvent,
    NodeId, OccupantId, TransactionId, TreeId, UiAction, UiTree, input::AuthoredEventInput,
    value::VectorChannel,
};
use fret_data::{
    DataStore, PathPrivacy, UiValue, ValueKind, WriterAuthority,
    frame::PublishedAction,
    patch::{CustomTagSpec, MountedBlueprint},
    reflect::FieldKind,
    schema::{
        FieldDescriptor, OutputDescriptor, OutputOwner, OutputUse, OutputVisibility, PartSpec,
        PortDescriptor, PortPhase, PropSpec, PropType, PublicCardinality, PublicPartDescriptor,
        TagDescriptor, TypeDescriptor,
    },
    store::StoreId,
};
use smol_str::{SmolStr, format_smolstr};

use crate::{
    Consensus, DocumentEditSink, DocumentId, FieldView, InspectorAction, InspectorController,
    InspectorPin, InspectorSkinError, TargetId,
    skin::{TAG, edit_result, find_part, within},
};

const MODEL: &str = "model";
const ROWS: &str = "rows";
const EDIT_REQUEST: &str = "edit-request";

const MODEL_TAG: CustomTagSpec = CustomTagSpec::new(TAG, &[])
    .with_properties(&[
        PropSpec {
            name: MODEL,
            kind: PropType::Value(ValueKind::Object),
            required: true,
        },
        PropSpec::new(EDIT_REQUEST, PropType::Any),
    ])
    .with_parts(&[
        PartSpec::required("sections").with_max_count(1),
        PartSpec::optional("filter").with_max_count(1),
    ])
    .with_projected_contract("fret-inspector", 1)
    .with_authoring_descriptor(descriptor);

fn descriptor() -> TagDescriptor {
    let mut descriptor =
        MODEL_TAG.descriptor("fret-inspector", 1, "fret-inspector.reflection_inspector");
    for property in &mut descriptor.properties {
        property.kind = match property.key.as_str() {
            MODEL => "InspectorModel".into(),
            EDIT_REQUEST => "Action<InspectorEditRequest>".into(),
            _ => continue,
        };
        property.port = Some(property.key.clone());
    }
    descriptor
        .ports
        .extend([MODEL, EDIT_REQUEST].map(|name| PortDescriptor {
            id: name.into(),
            property: name.into(),
            default: None,
            request: None,
            phase: PortPhase::Value,
            commit: Vec::new(),
        }));
    descriptor.outputs.push(OutputDescriptor {
        key: ROWS.into(),
        source: "root".into(),
        owner: OutputOwner::Controller,
        kind: "List<InspectorRow>".into(),
        visibility: OutputVisibility::Public,
        usage: OutputUse::Value,
    });
    descriptor.public_parts.push(PublicPartDescriptor {
        key: "sections".into(),
        part: "sections".into(),
        cardinality: PublicCardinality::One,
        style_groups: ["motion".into(), "paint".into(), "typography".into()].into(),
    });
    descriptor.types = vec![
        record(
            "InspectorModel",
            [("document", "u64", false), ("targets", "List<u64>", false)],
        ),
        record(
            "InspectorRow",
            [
                ("id", "RowKey", false),
                ("label", "String", false),
                ("channels", "List<InspectorChannel>", false),
                ("scalar", "InspectorScalar", false),
            ],
        ),
        record(
            "InspectorChannel",
            [
                ("id", "RowKey", false),
                ("label", "String", false),
                ("value", "Consensus<Number>", false),
                ("driven", "Bool", false),
                ("editable", "Bool", false),
                ("read_only_reason", "String", true),
            ],
        ),
        record(
            "InspectorScalar",
            [
                ("id", "RowKey", false),
                ("kind", "String", false),
                ("number", "Consensus<Number>", false),
                ("boolean", "Consensus<Bool>", false),
                ("text", "Consensus<String>", false),
                ("choices", "List<InspectorChoice>", false),
                ("editable", "Bool", false),
                ("driven", "Bool", false),
                ("read_only_reason", "String", true),
            ],
        ),
        record("InspectorChoice", [("id", "String", false)]),
        record(
            "InspectorEditRequest",
            [("channel", "RowKey", false), ("value", "Value", false)],
        ),
    ];
    descriptor
}

fn record<const N: usize>(id: &str, fields: [(&str, &str, bool); N]) -> TypeDescriptor {
    TypeDescriptor {
        id: id.into(),
        codec: "record".into(),
        fields: fields
            .into_iter()
            .map(|(key, kind, nullable)| FieldDescriptor {
                key: key.into(),
                kind: kind.into(),
                nullable,
                required: true,
                writable: false,
            })
            .collect(),
    }
}

/// Host selection supplied through the native `model` port. Document and target IDs are lossless.
/// Supply the pinned selection here when presenting a pinned inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectorModel {
    pub document: DocumentId,
    pub targets: Vec<TargetId>,
}

impl InspectorModel {
    pub fn to_value(&self) -> UiValue {
        object([
            ("document", UiValue::U64(self.document.0)),
            (
                "targets",
                UiValue::List(self.targets.iter().map(|id| UiValue::U64(id.0)).collect()),
            ),
        ])
    }

    fn read(value: &UiValue) -> Option<Self> {
        let fields = value.as_object()?;
        if fields.len() != 2 {
            return None;
        }
        Some(Self {
            document: DocumentId(fields.get("document")?.as_u64()?),
            targets: fields
                .get("targets")?
                .as_list()?
                .iter()
                .map(|id| id.as_u64().map(TargetId))
                .collect::<Option<_>>()?,
        })
    }
}

#[derive(Debug)]
struct ChannelRoute {
    path: SmolStr,
    channel: Option<VectorChannel>,
    generation: (u64, u64),
    numeric: bool,
}

#[derive(Debug)]
struct NumberEdit {
    control: OccupantId,
    source_kind: ChangeSource,
    proposal: CoreEditProposal,
    payload: UiValue,
}

/// Publishes typed rows from a mounted `reflection_inspector` and settles its requests.
#[derive(Debug)]
pub struct ModelInspectorParts {
    tree: TreeId,
    store: StoreId,
    root: NodeId,
    sections: NodeId,
    model: UiValue,
    request: UiValue,
    routes: HashMap<SmolStr, ChannelRoute>,
    number_edits: HashMap<EditKey, NumberEdit>,
}

impl ModelInspectorParts {
    /// Register alongside the controls used by the model-driven skin.
    pub const TAG_SPEC: CustomTagSpec = MODEL_TAG;

    pub fn attach(
        tree: &UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        root: NodeId,
    ) -> Result<Self, InspectorSkinError> {
        if mount.tree_id() != tree.id()
            || mount.tag(root) != Some(TAG)
            || !mount.is_live_node(root)
            || tree.kind(root).is_none()
        {
            return Err(InspectorSkinError::ForeignMount);
        }
        if !mount.has_controller_output(root, ROWS) {
            return Err(InspectorSkinError::Port(ROWS));
        }
        if mount.active_prop(store, root, MODEL).is_none() {
            return Err(InspectorSkinError::Port(MODEL));
        }
        Ok(Self {
            tree: tree.id(),
            store: store.id(),
            root,
            sections: find_part(tree, mount, root, "sections")?,
            model: UiValue::Null,
            request: UiValue::Null,
            routes: HashMap::new(),
            number_edits: HashMap::new(),
        })
    }

    pub fn root(&self) -> NodeId {
        self.root
    }

    /// Refreshes the selection named by the mounted model and settles the read-only `rows` output.
    pub fn publish(
        &mut self,
        controller: &mut InspectorController,
        targets: &dyn crate::InspectorTargets,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &mut MountedBlueprint,
    ) -> Result<(), InspectorSkinError> {
        if !self.belongs_to(tree, store, mount) {
            return Err(InspectorSkinError::ForeignMount);
        }
        let model = public_port(mount, store, self.root, MODEL);
        let request = public_port(mount, store, self.root, EDIT_REQUEST);
        controller.set_pin(InspectorPin::FollowSelection);
        if let Some(model) = InspectorModel::read(&model) {
            controller.set_selection(model.document, model.targets);
        } else {
            controller.clear_selection();
        }
        controller.refresh(targets);
        controller.retire_dead_input(tree, |node| {
            mount.is_live_node(node) && within(tree, self.sections, node)
        });

        let mut rows = Vec::new();
        let mut routes = HashMap::new();
        for section in controller
            .view()
            .sections
            .into_iter()
            .filter(|section| section.expanded)
        {
            for field in section.fields {
                project_field(
                    controller,
                    field,
                    request.as_str().is_some(),
                    &mut rows,
                    &mut routes,
                );
            }
        }
        mount.publish_typed_controller_output(store, self.root, ROWS, &UiValue::List(rows.into()));
        mount.flush(tree, store)?;
        self.model = model;
        self.request = request;
        self.routes = routes;
        controller.retire_dead_input(tree, |node| {
            mount.is_live_node(node) && within(tree, self.sections, node)
        });
        Ok(())
    }

    /// Queues Begin, Live and Cancel for Studio's controlled numbers after Base routes input.
    /// Base queues the Commit on the same authored route. Publish the frame before delivering
    /// any of these effects with [`Self::handle_action`].
    pub fn queue_number_edits(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        base: &BaseRuntime,
        event: &InputEvent,
    ) {
        if !self.belongs_to(tree, store, mount) {
            return;
        }
        self.number_edits.retain(|key, edit| {
            if !edit.control.is_live_in(tree) {
                return false;
            }
            let state = base.state(key.control);
            match state
                .filter(|state| state.edit_key() == Some(*key))
                .and_then(ControlState::draft_phase)
            {
                Some(DraftPhase::Editing) => true,
                Some(_) => false,
                None => {
                    edit.proposal.phase = EditPhase::Cancel;
                    edit.proposal.reason =
                        state.map_or(ChangeReason::CaptureLost, ControlState::reason);
                    edit.proposal.occupant = Some(edit.control);
                    edit.dispatch(tree, mount);
                    false
                }
            }
        });

        let capture = event
            .pointer_id()
            .and_then(|pointer| tree.pointer_capture(pointer));
        let Some(target) = capture
            .map(|capture| capture.target)
            .or_else(|| tree.focused_for_seat(event.seat()))
        else {
            return;
        };
        let Some(control) = base
            .part_owner(target)
            .and_then(|owner| base.state(owner.control))
        else {
            return;
        };
        let Some((key, occupant)) = control.edit_key().zip(tree.occupant_id(control.node())) else {
            return;
        };
        if control.spec().kind != ControlKind::DragNumber
            || !matches!(
                control.port(),
                ValuePort::AuthoredControlled {
                    request: "change",
                    ..
                }
            )
            || control.draft_phase() != Some(DraftPhase::Editing)
            || !mount.is_live_node(occupant.node)
            || !within(tree, self.sections, occupant.node)
            || base.resolve_writer_authority(tree, store, occupant)
                != WriterAuthority::ControlledRequest
        {
            return;
        }
        let (Some(request), Some(payload), Some(baseline)) = (
            self.request.as_str(),
            control
                .draft_value()
                .filter(|value| finite_number(value).is_some()),
            control.edit_baseline(key),
        ) else {
            return;
        };
        let source_kind = capture.zip(event.pointer_id()).map_or_else(
            || tree.active_input_device_for_seat(key.seat).source(),
            |(_, pointer)| pointer.source(),
        );
        let action = UiAction::Trigger {
            source: occupant.node,
            action: store.action_interner_mut().intern(request),
            payload: None,
            source_kind,
            seat: key.seat,
            surface: tree.surface_origin(tree.interaction_root(target)),
            tx: TransactionId(key.tx),
            point: None,
            command_context: None,
        };
        let Some(mut proposal) = base.proposal_for_action(tree, &action) else {
            return;
        };
        let edit = match self.number_edits.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let mut begin = proposal.clone();
                begin.phase = EditPhase::Begin;
                begin.mode = match begin.mode {
                    EditMode::RelativeDelta(_) => EditMode::RelativeDelta(0.0),
                    EditMode::Absolute(_) => EditMode::Absolute(baseline.clone()),
                };
                let edit = NumberEdit {
                    control: occupant,
                    source_kind,
                    proposal: begin,
                    payload: payload.clone(),
                };
                if !edit.dispatch(tree, mount) {
                    return;
                }
                entry.insert(edit)
            }
        };
        if proposal.mode != edit.proposal.mode {
            proposal.phase = EditPhase::Live;
            edit.proposal = proposal;
            edit.payload = payload.clone();
            edit.dispatch(tree, mount);
        }
    }

    /// Settles a request from a published frame, using its gesture metadata and authored channel ID.
    pub fn handle_action(
        &self,
        controller: &mut InspectorController,
        tree: &UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        published: &PublishedAction,
        sink: &mut DocumentEditSink<'_>,
    ) -> InspectorAction {
        let UiAction::Trigger {
            source,
            action,
            payload,
            surface,
            seat,
            tx,
            ..
        } = &published.action
        else {
            return InspectorAction::Forward;
        };
        if surface.tree != self.tree
            || !self.belongs_to(tree, store, mount)
            || !mount.is_live_node(*source)
            || !within(tree, self.sections, *source)
            || self.request.as_str().is_none()
            || self.request.as_str() != store.action_interner().resolve(*action)
        {
            return InspectorAction::Forward;
        }
        if *surface != tree.surface_origin(tree.interaction_root(*source))
            || self.model != public_port(mount, store, self.root, MODEL)
            || self.request != public_port(mount, store, self.root, EDIT_REQUEST)
        {
            return InspectorAction::Handled;
        }
        let request = payload
            .as_ref()
            .and_then(UiValue::as_object)
            .filter(|fields| fields.len() == 2);
        let route = request.and_then(|fields| self.routes.get(fields.get("channel")?.as_str()?));
        let value = request.and_then(|fields| fields.get("value"));
        let (Some(route), Some(value)) = (route, value) else {
            return InspectorAction::Handled;
        };
        if controller.row_generation(&route.path) != route.generation {
            return InspectorAction::Handled;
        }
        let (phase, reason, mode) = match &published.edit {
            Some(edit) if edit.tx == *tx => {
                let mode = match &edit.mode {
                    EditMode::RelativeDelta(delta) if route.numeric && delta.is_finite() => {
                        Some(edit.mode.clone())
                    }
                    EditMode::RelativeDelta(_) => None,
                    EditMode::Absolute(_)
                        if matches!(edit.phase, EditPhase::Begin | EditPhase::Cancel) =>
                    {
                        Some(edit.mode.clone())
                    }
                    EditMode::Absolute(value) if route.numeric => route.edit_mode(value),
                    EditMode::Absolute(_) => route.edit_mode(value),
                };
                (edit.phase, edit.reason, mode)
            }
            Some(_) => return InspectorAction::Handled,
            None => (
                EditPhase::Commit,
                ChangeReason::Programmatic,
                route.edit_mode(value),
            ),
        };
        let Some(mode) = mode else {
            return InspectorAction::Handled;
        };
        let Some(source) = tree.occupant_id(*source) else {
            return InspectorAction::Handled;
        };
        let proposal = CoreEditProposal::new(*tx, phase, mode, reason, *seat, *surface);
        edit_result(controller.route_field_edit(
            (&route.path, route.channel),
            source,
            &proposal,
            sink,
        ))
    }

    fn belongs_to(&self, tree: &UiTree, store: &DataStore, mount: &MountedBlueprint) -> bool {
        self.tree == tree.id()
            && self.store == store.id()
            && mount.tree_id() == self.tree
            && mount.tag(self.root) == Some(TAG)
            && mount.has_controller_output(self.root, ROWS)
            && mount.is_live_node(self.sections)
            && mount.part(self.sections) == Some("sections")
            && within(tree, self.root, self.sections)
    }
}

impl NumberEdit {
    fn dispatch(&self, tree: &mut UiTree, mount: &MountedBlueprint) -> bool {
        let source = self.control.node;
        let kind = EventKind::named("change");
        mount.event_route(tree, source, &kind).is_some_and(|route| {
            route.dispatch_proposal(
                tree,
                source,
                source,
                &kind,
                AuthoredEventInput {
                    source_kind: self.source_kind,
                    seat: self.proposal.seat,
                    surface: self.proposal.surface,
                    tx: self.proposal.tx,
                    point: None,
                    command_context: None,
                    payload: Some(self.payload.clone()),
                },
                self.proposal.clone(),
            )
        })
    }
}

impl ChannelRoute {
    fn edit_mode(&self, value: &UiValue) -> Option<EditMode> {
        let value = if self.channel.is_some() {
            UiValue::F64(finite_number(value)?)
        } else {
            value.clone()
        };
        Some(EditMode::Absolute(value))
    }
}

fn public_port(mount: &MountedBlueprint, store: &DataStore, root: NodeId, key: &str) -> UiValue {
    if let Some(binding) = mount.read_binding(root, key) {
        if let Some(path) = binding.direct_path() {
            return store.public_value(path).cloned().unwrap_or(UiValue::Null);
        }
        if binding
            .dependencies()
            .any(|path| store.privacy(path) == Some(PathPrivacy::Secret))
        {
            return UiValue::Null;
        }
    }
    mount.active_prop(store, root, key).unwrap_or(UiValue::Null)
}

fn project_field(
    controller: &InspectorController,
    field: FieldView,
    has_request: bool,
    rows: &mut Vec<UiValue>,
    routes: &mut HashMap<SmolStr, ChannelRoute>,
) {
    let path = &field.meta.path;
    let generation = controller.row_generation(path);
    let row = format_smolstr!("{}/{}/field/{path}", generation.0, generation.1);
    // Presence is independent of consensus: mixed numeric values can be edited, while
    // a selection with absent optional vectors must first acquire a value.
    let editable = has_request
        && !field.read_only
        && field
            .presence
            .as_ref()
            .is_none_or(|presence| *presence == Consensus::Same(true));
    let channels = field
        .channels
        .into_iter()
        .map(|channel| {
            let id = format_smolstr!("{row}/{}", channel.channel.index());
            let record = object([
                ("id", id.clone().into()),
                ("label", channel.label.into()),
                ("value", channel_consensus(channel.value)),
                ("driven", field.driven.into()),
                ("editable", editable.into()),
                (
                    "read_only_reason",
                    field
                        .read_only_reason
                        .clone()
                        .map_or(UiValue::Null, Into::into),
                ),
            ]);
            if editable {
                routes.insert(
                    id,
                    ChannelRoute {
                        path: path.clone(),
                        channel: Some(channel.channel),
                        generation,
                        numeric: true,
                    },
                );
            }
            record
        })
        .collect();
    let scalar = match crate::collections::payload_kind(&field.meta.kind) {
        FieldKind::Float { .. } => ("number", Vec::new()),
        FieldKind::Bool => ("boolean", Vec::new()),
        FieldKind::String => ("text", Vec::new()),
        FieldKind::Enum(choices) => (
            "enum",
            choices
                .iter()
                .map(|choice| object([("id", choice.as_str().into())]))
                .collect::<Vec<_>>(),
        ),
        _ => ("unavailable", Vec::new()),
    };
    let (kind, choices) = scalar;
    let scalar = {
        let editable = editable && kind != "unavailable";
        let reading = channel_consensus(field.value.clone());
        let unavailable = object([("Unavailable", "Unavailable".into())]);
        let id = format_smolstr!("{row}/scalar");
        if editable {
            routes.insert(
                id.clone(),
                ChannelRoute {
                    path: path.clone(),
                    channel: None,
                    generation,
                    numeric: kind == "number",
                },
            );
        }
        object([
            ("id", id.into()),
            ("kind", kind.into()),
            (
                "number",
                if kind == "number" {
                    reading.clone()
                } else {
                    unavailable.clone()
                },
            ),
            (
                "boolean",
                if kind == "boolean" {
                    reading.clone()
                } else {
                    unavailable.clone()
                },
            ),
            (
                "text",
                if matches!(kind, "text" | "enum") {
                    reading
                } else {
                    unavailable
                },
            ),
            ("choices", UiValue::List(choices.into())),
            ("editable", editable.into()),
            ("driven", field.driven.into()),
            (
                "read_only_reason",
                field
                    .read_only_reason
                    .clone()
                    .map_or(UiValue::Null, Into::into),
            ),
        ])
    };
    let label = if field.meta.label.is_empty() {
        path.clone()
    } else {
        field.meta.label
    };
    rows.push(object([
        ("id", row.into()),
        ("label", label.into()),
        ("channels", UiValue::List(channels)),
        ("scalar", scalar),
    ]));
    for child in field.children {
        project_field(controller, child, has_request, rows, routes);
    }
}

fn channel_consensus(value: Consensus<UiValue>) -> UiValue {
    match value {
        Consensus::SameNull => "SameNull".into(),
        Consensus::Same(value) => object([("Same", value)]),
        Consensus::Mixed => "Mixed".into(),
        Consensus::Unavailable(reason) => object([("Unavailable", reason.0.into())]),
    }
}

fn finite_number(value: &UiValue) -> Option<f64> {
    match value {
        UiValue::F64(value) if value.is_finite() => Some(*value),
        UiValue::I64(value) if value.unsigned_abs() <= 1 << 53 => Some(*value as f64),
        _ => None,
    }
}

fn object<const N: usize>(fields: [(&str, UiValue); N]) -> UiValue {
    UiValue::Object(BTreeMap::from(fields.map(|(key, value)| (key.into(), value))).into())
}
