use std::collections::{BTreeMap, HashMap};

use fret_core::{
    ChangeReason, CoreEditProposal, EditMode, EditPhase, NodeId, TreeId, UiAction, UiTree,
    value::VectorChannel,
};
use fret_data::{
    DataStore, PathPrivacy, UiValue, ValueKind,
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
    Consensus, DocumentEditSink, DocumentId, FieldDraft, FieldView, InspectorAction,
    InspectorController, InspectorPin, InspectorSkinError, TargetId,
    skin::{TAG, edit_result, favorite_row_prefix, find_part, within},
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
            [],
        ),
        record(
            "InspectorRow",
            [
                ("id", "RowKey", false),
                ("label", "String", false),
                ("channels", "List<InspectorChannel>", false),
                ("scalar", "InspectorScalar", false),
            ],
            [
                ("path", "String"),
                ("section", "String"),
                ("section_expanded", "Bool"),
                ("depth", "Int"),
                ("favorite", "Bool"),
                ("in_favorites", "Bool"),
                ("override_state", "String"),
                ("keyframe", "String"),
                ("collapsible", "Bool"),
                ("child_count", "Int"),
                ("match_start", "Int"),
                ("match_end", "Int"),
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
            [("draft", "InspectorDraft")],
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
            [
                ("draft", "InspectorDraft"),
                ("color", "Consensus<Color>"),
                ("asset_types", "List<String>"),
            ],
        ),
        record(
            "InspectorDraft",
            [
                ("mode", "String", false),
                ("value", "Value", true),
                ("issue", "InspectorEditIssue", true),
            ],
            [],
        ),
        record(
            "InspectorEditIssue",
            [("code", "String", false), ("message", "String", false)],
            [],
        ),
        record("InspectorChoice", [("id", "String", false)], []),
        record(
            "InspectorEditRequest",
            [],
            [
                ("channel", "RowKey"),
                ("value", "Value"),
                ("color", "Color"),
                ("op", "String"),
                ("path", "String"),
            ],
        ),
    ];
    descriptor
}

fn record<const N: usize, const M: usize>(
    id: &str,
    fields: [(&str, &str, bool); N],
    optional: [(&str, &str); M],
) -> TypeDescriptor {
    TypeDescriptor {
        id: id.into(),
        codec: "record".into(),
        fields: fields
            .into_iter()
            .map(|(key, kind, nullable)| (key, kind, nullable, true))
            .chain(
                optional
                    .into_iter()
                    .map(|(key, kind)| (key, kind, true, false)),
            )
            .map(|(key, kind, nullable, required)| FieldDescriptor {
                key: key.into(),
                kind: kind.into(),
                nullable,
                required,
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
    color_exposure: bool,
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

        let has_request = request.as_str().is_some();
        loop {
            let mut rows = Vec::new();
            let mut routes = HashMap::new();
            let view = controller.view();
            let filter_query = view.filter.trim().to_lowercase();
            for field in view.favorites {
                let prefix = favorite_row_prefix(&field.meta.path);
                project_field(
                    controller,
                    field,
                    has_request,
                    &prefix,
                    "",
                    true,
                    0,
                    &filter_query,
                    &mut rows,
                    &mut routes,
                );
            }
            for section in view.sections {
                let section_name = section.id.0.clone();
                let expanded = section.expanded;
                if !expanded {
                    continue;
                }
                for field in section.fields {
                    project_field(
                        controller,
                        field,
                        has_request,
                        "",
                        &section_name,
                        expanded,
                        0,
                        &filter_query,
                        &mut rows,
                        &mut routes,
                    );
                }
            }
            mount.publish_typed_controller_output(
                store,
                self.root,
                ROWS,
                &UiValue::List(rows.into()),
            );
            mount.flush(tree, store)?;
            self.routes = routes;
            if !controller.retire_dead_input(tree, |node| {
                mount.is_live_node(node) && within(tree, self.sections, node)
            }) {
                break;
            }
        }
        self.model = model;
        self.request = request;
        Ok(())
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
        if !published.is_deliverable_in(tree) || controller.cancel_published_edit(published) {
            return InspectorAction::Handled;
        }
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
        if let Some(fields) = payload.as_ref().and_then(UiValue::as_object)
            && let Some(op) = fields.get("op").and_then(UiValue::as_str)
            && let Some(path) = fields.get("path").and_then(UiValue::as_str)
        {
            match op {
                "toggle_section" => {
                    controller.toggle_section(&crate::GroupId(path.into()));
                    return InspectorAction::Handled;
                }
                "toggle_favorite" => {
                    if let Some(schema) = controller.view().schema {
                        controller.toggle_favorite(schema, path);
                    }
                    return InspectorAction::Handled;
                }
                "revert_override" => {
                    return edit_result(controller.revert_override(path, sink).map(Some));
                }
                "toggle_keyframe" => {
                    return edit_result(controller.toggle_keyframe(path, sink).map(Some));
                }
                _ => return InspectorAction::Handled,
            }
        }
        let request = payload
            .as_ref()
            .and_then(UiValue::as_object)
            .filter(|fields| fields.len() == 2);
        let Some((route, value)) = request.and_then(|fields| {
            let route = self.routes.get(fields.get("channel")?.as_str()?)?;
            let value = fields.get("value").or_else(|| {
                if route.color_exposure && route.channel.is_none() {
                    fields
                        .get("color")
                        .filter(|value| matches!(value, UiValue::Color(_)))
                } else {
                    None
                }
            })?;
            Some((route, value))
        }) else {
            return InspectorAction::Handled;
        };
        if controller.row_generation(&route.path) != route.generation {
            return InspectorAction::Handled;
        }
        let supports_relative = route.numeric || route.color_exposure;
        let (phase, reason, mode) = match &published.edit {
            Some(edit) if edit.tx == *tx => {
                let mode = match &edit.mode {
                    EditMode::RelativeDelta(delta) if supports_relative && delta.is_finite() => {
                        Some(edit.mode.clone())
                    }
                    EditMode::ScaleRatio(ratio) if supports_relative && ratio.is_finite() => {
                        Some(edit.mode.clone())
                    }
                    EditMode::RelativeDelta(_) | EditMode::ScaleRatio(_) => None,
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

#[allow(clippy::too_many_arguments)]
fn project_field(
    controller: &InspectorController,
    field: FieldView,
    has_request: bool,
    prefix: &str,
    section_name: &str,
    section_expanded: bool,
    depth: i64,
    filter_query: &str,
    rows: &mut Vec<UiValue>,
    routes: &mut HashMap<SmolStr, ChannelRoute>,
) {
    let path = &field.meta.path;
    let generation = controller.row_generation(path);
    let row = format_smolstr!("{}/{}/{prefix}field/{path}", generation.0, generation.1);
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
                ("draft", draft_model(channel.draft)),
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
                        color_exposure: false,
                    },
                );
            }
            record
        })
        .collect();
    let payload = crate::collections::payload_kind(&field.meta.kind);
    let (kind, choices, asset_types) = match payload {
        FieldKind::Float { .. } => ("number", Vec::new(), Vec::new()),
        FieldKind::Int { .. } => ("int", Vec::new(), Vec::new()),
        FieldKind::UInt { .. } => ("uint", Vec::new(), Vec::new()),
        FieldKind::Bool => ("boolean", Vec::new(), Vec::new()),
        FieldKind::String => ("text", Vec::new(), Vec::new()),
        FieldKind::Color => ("color", Vec::new(), Vec::new()),
        FieldKind::Rgb => ("rgb", Vec::new(), Vec::new()),
        FieldKind::Asset { types } => (
            "asset",
            Vec::new(),
            types
                .iter()
                .map(|ty| UiValue::from(ty.as_str()))
                .collect::<Vec<_>>(),
        ),
        FieldKind::Record(_) => ("record", Vec::new(), Vec::new()),
        FieldKind::List(_) => ("list", Vec::new(), Vec::new()),
        FieldKind::Map { .. } => ("map", Vec::new(), Vec::new()),
        FieldKind::Enum(choices) => (
            "enum",
            choices
                .iter()
                .map(|choice| object([("id", choice.as_str().into())]))
                .collect::<Vec<_>>(),
            Vec::new(),
        ),
        _ => ("unavailable", Vec::new(), Vec::new()),
    };
    let is_numeric = matches!(kind, "number" | "int" | "uint");
    let is_color = matches!(kind, "color" | "rgb");
    let is_container = matches!(kind, "record" | "list" | "map");
    let scalar = {
        let editable = editable && !matches!(kind, "unavailable" | "record" | "list" | "map");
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
                    numeric: is_numeric,
                    color_exposure: is_color,
                },
            );
        }
        object([
            ("id", id.into()),
            ("kind", kind.into()),
            (
                "number",
                if is_numeric {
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
                if matches!(kind, "text" | "enum" | "asset") {
                    reading.clone()
                } else {
                    unavailable.clone()
                },
            ),
            ("color", if is_color { reading } else { unavailable }),
            ("asset_types", UiValue::List(asset_types.into())),
            ("choices", UiValue::List(choices.into())),
            ("editable", editable.into()),
            ("driven", field.driven.into()),
            ("draft", draft_model(field.draft)),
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
    let (match_start, match_end) = fuzzy_match_span(&label, filter_query);
    let override_state = match field.override_state {
        Consensus::Same(crate::OverrideState::Overridden) => "overridden",
        Consensus::Same(crate::OverrideState::Inherited) => "inherited",
        Consensus::Mixed => "mixed",
        _ => "unsupported",
    };
    let keyframe = match field.keyframe {
        Consensus::Same(crate::KeyframeMark::KeyedAtPlayhead) => "keyed",
        Consensus::Same(crate::KeyframeMark::AnimatedUnkeyed) => "animated_unkeyed",
        Consensus::Same(crate::KeyframeMark::Unanimated) => "unanimated",
        Consensus::Mixed => "mixed",
        _ => "unsupported",
    };
    let child_count = field.children.len() as i64;
    rows.push(object([
        ("id", row.into()),
        ("label", label.into()),
        ("path", path.clone().into()),
        ("section", section_name.into()),
        ("section_expanded", section_expanded.into()),
        ("depth", UiValue::I64(depth)),
        ("favorite", field.favorite.into()),
        ("in_favorites", (!prefix.is_empty()).into()),
        ("override_state", override_state.into()),
        ("keyframe", keyframe.into()),
        ("collapsible", (is_container || child_count > 0).into()),
        ("child_count", UiValue::I64(child_count)),
        (
            "match_start",
            match_start.map_or(UiValue::Null, UiValue::I64),
        ),
        ("match_end", match_end.map_or(UiValue::Null, UiValue::I64)),
        ("channels", UiValue::List(channels)),
        ("scalar", scalar),
    ]));
    for child in field.children {
        project_field(
            controller,
            child,
            has_request,
            prefix,
            section_name,
            section_expanded,
            depth + 1,
            filter_query,
            rows,
            routes,
        );
    }
}

fn fuzzy_match_span(label: &str, query_lower: &str) -> (Option<i64>, Option<i64>) {
    if query_lower.is_empty() {
        return (None, None);
    }
    let lower = label.to_lowercase();
    if let Some(start) = lower.find(query_lower) {
        return (Some(start as i64), Some((start + query_lower.len()) as i64));
    }
    let mut query_chars = query_lower.chars();
    let Some(mut target) = query_chars.next() else {
        return (None, None);
    };
    let mut first = None;
    for (idx, ch) in lower.char_indices() {
        if ch == target {
            if first.is_none() {
                first = Some(idx);
            }
            let last = idx + ch.len_utf8();
            match query_chars.next() {
                Some(next) => target = next,
                None => return (first.map(|v| v as i64), Some(last as i64)),
            }
        }
    }
    (None, None)
}

fn draft_model(draft: Option<FieldDraft>) -> UiValue {
    let Some(draft) = draft else {
        return UiValue::Null;
    };
    let (mode, value) = match draft.mode {
        EditMode::Absolute(value) => ("absolute", value),
        EditMode::RelativeDelta(delta) => ("relative_delta", delta.into()),
        EditMode::ScaleRatio(ratio) => ("scale_ratio", ratio.into()),
    };
    // Native scalar and channel editors carry scalar drafts on the typed wire.
    let value = match value {
        UiValue::Bool(_) | UiValue::I64(_) | UiValue::U64(_) | UiValue::Str(_) => value,
        UiValue::F64(value) if value.is_finite() => value.into(),
        _ => UiValue::Null,
    };
    object([
        ("mode", mode.into()),
        ("value", value),
        (
            "issue",
            draft.issue.map_or(UiValue::Null, |issue| {
                object([
                    ("code", issue.code.into()),
                    ("message", issue.message.into()),
                ])
            }),
        ),
    ])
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
