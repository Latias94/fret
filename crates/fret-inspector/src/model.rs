use std::collections::{BTreeMap, HashMap};

use fret_core::{
    ChangeReason, CoreEditProposal, EditMode, EditPhase, NodeId, TreeId, UiAction, UiTree,
    value::VectorChannel,
};
use fret_data::{
    DataStore, PathId, PathOrigin, UiValue, ValueKind,
    frame::PublishedAction,
    patch::{CustomTagSpec, MountedBlueprint},
    reflect::FieldKind,
    schema::{
        FieldDescriptor, PartSpec, PropSpec, PropType, PublicCardinality, PublicPartDescriptor,
        TagDescriptor, TypeDescriptor,
    },
    store::StoreId,
};
use fret_render::Color;
use smol_str::{SmolStr, format_smolstr};

use crate::{
    Consensus, DocumentEditSink, DocumentId, FieldDraft, FieldView, InspectorAction,
    InspectorController, InspectorPin, InspectorSkinError, TargetId,
    color::ColorPickerParts,
    skin::{TAG, edit_result, favorite_row_prefix, find_part, within},
};

const MODEL: &str = "model";
const ROWS: &str = "rows";
const EDIT_REQUEST: &str = "edit_request";
const STUDIO_MODEL: &str = "studio-model";
const REVERT_REQUEST: &str = "revert_request";
const COLOR_PREVIEW_REQUEST: &str = "color_preview_request";
const COLOR_EDIT_REQUEST: &str = "color_edit_request";

const MODEL_TAG: CustomTagSpec = CustomTagSpec::new(TAG, &[])
    .with_properties(&[
        PropSpec {
            name: MODEL,
            kind: PropType::Value(ValueKind::Object),
            required: true,
        },
        PropSpec {
            name: ROWS,
            kind: PropType::Value(ValueKind::List),
            required: true,
        },
        PropSpec::new(EDIT_REQUEST, PropType::Value(ValueKind::Str)),
        PropSpec::new(STUDIO_MODEL, PropType::Value(ValueKind::Object)),
        PropSpec::new(REVERT_REQUEST, PropType::Value(ValueKind::Str)),
        PropSpec::new(COLOR_PREVIEW_REQUEST, PropType::Value(ValueKind::Str)),
        PropSpec::new(COLOR_EDIT_REQUEST, PropType::Value(ValueKind::Str)),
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
        if let Some(kind) = match property.key.as_str() {
            MODEL => Some("InspectorModel"),
            ROWS => Some("List<InspectorRow>"),
            _ => None,
        } {
            property.kind = kind.into();
        }
    }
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
                ("id", "String", false),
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
                ("id", "String", false),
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
                ("id", "String", false),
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
                ("integer", "Consensus<Int>"),
                ("unsigned", "Consensus<u64>"),
                ("asset_types", "List<String>"),
            ],
        ),
        record(
            "InspectorDraft",
            [
                ("mode", "String", false),
                ("number", "Number", true),
                ("integer", "Int", true),
                ("unsigned", "u64", true),
                ("boolean", "Bool", true),
                ("text", "String", true),
                ("color", "Color", true),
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
                ("channel", "String"),
                ("number", "Number"),
                ("integer", "Int"),
                ("unsigned", "u64"),
                ("boolean", "Bool"),
                ("text", "String"),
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
    selection: PathId,
    rows: PathId,
    studio: Option<StudioProjection>,
    model: UiValue,
    request: UiValue,
    revert: UiValue,
    color_requests: [UiValue; 2],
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
        let selection = mount
            .binding_path(root, MODEL)
            .filter(|&path| store.public_value(path).is_some())
            .ok_or(InspectorSkinError::Port(MODEL))?;
        let output = |name| {
            mount
                .binding_path(root, name)
                .filter(|&path| {
                    store.origin(path) == Some(PathOrigin::Host)
                        && store.public_value(path).is_some()
                })
                .ok_or(InspectorSkinError::Port(name))
        };
        let rows = output(ROWS)?;
        let studio = mount
            .property_source(root, STUDIO_MODEL)
            .map(|_| output(STUDIO_MODEL).map(StudioProjection::new))
            .transpose()?;
        Ok(Self {
            tree: tree.id(),
            store: store.id(),
            root,
            sections: find_part(tree, mount, root, "sections")?,
            selection,
            rows,
            studio,
            model: UiValue::Null,
            request: UiValue::Null,
            revert: UiValue::Null,
            color_requests: [UiValue::Null, UiValue::Null],
            routes: HashMap::new(),
        })
    }

    pub fn root(&self) -> NodeId {
        self.root
    }

    /// The public row projection supplied to the authored component.
    pub fn rows(&self) -> PathId {
        self.rows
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
        let model = store
            .public_value(self.selection)
            .cloned()
            .unwrap_or(UiValue::Null);
        let request = action_name(mount, store, self.root, EDIT_REQUEST);
        let revert = action_name(mount, store, self.root, REVERT_REQUEST);
        let color_requests = self.color_request_names(mount, store);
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
            if let Some(studio) = &mut self.studio {
                studio.publish(store, &model, &rows)?;
            }
            set_projection(store, self.rows, UiValue::List(rows.into()), ROWS)?;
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
        self.revert = revert;
        self.color_requests = color_requests;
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
        let action_key = store.action_interner().resolve(*action);
        let edit_request = self
            .request
            .as_str()
            .is_some_and(|name| Some(name) == action_key);
        let revert_request = self
            .revert
            .as_str()
            .is_some_and(|name| Some(name) == action_key);
        let color_request = self
            .color_requests
            .iter()
            .position(|value| value.as_str().is_some_and(|name| Some(name) == action_key));
        if surface.tree != self.tree
            || !self.belongs_to(tree, store, mount)
            || !mount.is_live_node(*source)
            || !within(tree, self.sections, *source)
            || !(edit_request || revert_request || color_request.is_some())
        {
            return InspectorAction::Forward;
        }
        if *surface != tree.surface_origin(tree.interaction_root(*source))
            || store.public_value(self.selection) != Some(&self.model)
            || self.request != action_name(mount, store, self.root, EDIT_REQUEST)
            || self.revert != action_name(mount, store, self.root, REVERT_REQUEST)
            || self.color_requests != self.color_request_names(mount, store)
        {
            return InspectorAction::Handled;
        }
        if let Some(route) = color_request {
            return self.handle_color_action(
                controller,
                tree,
                store,
                mount,
                published,
                route == 1,
                sink,
            );
        }
        if revert_request {
            return payload
                .as_ref()
                .and_then(UiValue::as_str)
                .map_or(InspectorAction::Handled, |path| {
                    edit_result(controller.revert_override(path, sink).map(Some))
                });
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
        let Some((route, value)) = payload.as_ref().and_then(|value| self.edit_request(value))
        else {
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

    fn color_request_names(&self, mount: &MountedBlueprint, store: &DataStore) -> [UiValue; 2] {
        [COLOR_PREVIEW_REQUEST, COLOR_EDIT_REQUEST]
            .map(|key| action_name(mount, store, self.root, key))
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_color_action(
        &self,
        controller: &mut InspectorController,
        tree: &UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        published: &PublishedAction,
        commit: bool,
        sink: &mut DocumentEditSink<'_>,
    ) -> InspectorAction {
        let (
            Some(studio),
            Some(occupant),
            UiAction::Trigger {
                payload: Some(payload),
                surface,
                seat,
                tx,
                ..
            },
        ) = (&self.studio, published.occupant, &published.action)
        else {
            return InspectorAction::Handled;
        };
        let picker = std::iter::successors(Some(occupant.node), |&node| tree.parent(node))
            .take_while(|&node| node != self.sections)
            .find(|&node| mount.tag(node) == Some(ColorPickerParts::STUDIO_TAG.tag));
        let Some((key, StudioValueKind::Color)) = picker
            .and_then(|node| mount.authored_row_key(store, node))
            .and_then(|row| studio.scalars.get(&row))
        else {
            return InspectorAction::Handled;
        };
        let Some(route) = self.routes.get(key) else {
            return InspectorAction::Handled;
        };
        let Some(record) = payload.as_object() else {
            return InspectorAction::Handled;
        };
        if record.get("path").and_then(UiValue::as_str) != Some(route.path.as_str())
            || controller.row_generation(&route.path) != route.generation
        {
            return InspectorAction::Handled;
        }
        let Some(color) = record.get("value").and_then(|value| match value {
            UiValue::Vec4([red, green, blue, alpha]) => {
                Some(Color::from_linear(*red, *green, *blue, *alpha))
            }
            _ => value.as_color(),
        }) else {
            return InspectorAction::Handled;
        };
        let (phase, reason, mode) = match &published.edit {
            Some(edit) if edit.tx == *tx && commit == (edit.phase == EditPhase::Commit) => {
                (edit.phase, edit.reason, edit.mode.clone())
            }
            None if commit => (
                EditPhase::Commit,
                ChangeReason::Programmatic,
                EditMode::Absolute(color.into()),
            ),
            _ => return InspectorAction::Handled,
        };
        let (channel, mode, rgb_only) = match mode {
            EditMode::Absolute(UiValue::Color(_)) => {
                (None, EditMode::Absolute(color.into()), false)
            }
            EditMode::Absolute(UiValue::Vec3(_)) => (None, EditMode::Absolute(color.into()), true),
            EditMode::Absolute(UiValue::F64(_)) => (
                Some(VectorChannel::W),
                EditMode::Absolute(f64::from(color.a).into()),
                false,
            ),
            EditMode::RelativeDelta(delta) if delta.is_finite() => {
                (None, EditMode::RelativeDelta(delta), false)
            }
            _ => return InspectorAction::Handled,
        };
        let proposal = CoreEditProposal::new(*tx, phase, mode, reason, *seat, *surface);
        edit_result(controller.route_color_proposal(
            (&route.path, channel),
            occupant,
            &proposal,
            (reason == ChangeReason::Drag, rgb_only),
            sink,
        ))
    }

    fn belongs_to(&self, tree: &UiTree, store: &DataStore, mount: &MountedBlueprint) -> bool {
        self.tree == tree.id()
            && self.store == store.id()
            && mount.tree_id() == self.tree
            && mount.tag(self.root) == Some(TAG)
            && mount.binding_path(self.root, MODEL) == Some(self.selection)
            && mount.binding_path(self.root, ROWS) == Some(self.rows)
            && self.studio.as_ref().is_none_or(|studio| {
                mount.binding_path(self.root, STUDIO_MODEL) == Some(studio.path)
            })
            && mount.is_live_node(self.sections)
            && mount.part(self.sections) == Some("sections")
            && within(tree, self.root, self.sections)
    }

    fn edit_request(&self, value: &UiValue) -> Option<(&ChannelRoute, UiValue)> {
        let fields = value.as_object()?;
        if let Some(studio) = &self.studio
            && let Some(field) = fields.get("field").and_then(UiValue::as_u64)
        {
            let (key, kind) = match fields.get("channel") {
                None | Some(UiValue::Null) => {
                    let (key, kind) = studio.scalars.get(&field)?;
                    (key, *kind)
                }
                Some(channel) => {
                    let (owner, key) = studio.channels.get(&channel.as_u64()?)?;
                    ((*owner == field).then_some(key)?, StudioValueKind::Number)
                }
            };
            let [UiValue::U64(variant), value] = fields.get("value")?.as_list()? else {
                return None;
            };
            if *variant != kind.ordinal() {
                return None;
            }
            let value = match (kind, value) {
                (StudioValueKind::Choice, UiValue::U64(choice)) => {
                    let (owner, label) = studio.choices.get(choice)?;
                    (*owner == field).then(|| label.clone().into())?
                }
                (StudioValueKind::Color, UiValue::Vec4([r, g, b, a])) => {
                    Color::from_linear(*r, *g, *b, *a).into()
                }
                (StudioValueKind::Int, UiValue::F64(number)) if exact_integer(*number) => {
                    UiValue::I64(*number as i64)
                }
                (StudioValueKind::UInt, UiValue::F64(number))
                    if exact_integer(*number) && *number >= 0.0 =>
                {
                    UiValue::U64(*number as u64)
                }
                (StudioValueKind::Int | StudioValueKind::UInt, value)
                    if *value != UiValue::Null =>
                {
                    return None;
                }
                (_, value) => value.clone(),
            };
            return Some((self.routes.get(key)?, value));
        }
        let route = self.routes.get(fields.get("channel")?.as_str()?)?;
        let mut values = ["number", "integer", "unsigned", "boolean", "text", "color"]
            .into_iter()
            .filter_map(|name| fields.get(name).filter(|value| **value != UiValue::Null));
        let value = values.next()?;
        values.next().is_none().then(|| (route, value.clone()))
    }
}

impl ChannelRoute {
    fn edit_mode(&self, value: UiValue) -> Option<EditMode> {
        let value = if self.channel.is_some() {
            UiValue::F64(finite_number(&value)?)
        } else {
            value
        };
        Some(EditMode::Absolute(value))
    }
}

fn action_name(mount: &MountedBlueprint, store: &DataStore, root: NodeId, key: &str) -> UiValue {
    let value = match mount.binding_path(root, key) {
        Some(path) => store.public_value(path).cloned(),
        None => mount.active_prop(store, root, key),
    };
    value.unwrap_or(UiValue::Null)
}

fn set_projection(
    store: &mut DataStore,
    path: PathId,
    value: UiValue,
    port: &'static str,
) -> Result<(), InspectorSkinError> {
    if store.public_value(path) == Some(&value) || store.set(path, value) {
        return Ok(());
    }
    Err(InspectorSkinError::Port(port))
}

#[derive(Debug)]
struct StudioProjection {
    path: PathId,
    next_key: u64,
    keys: HashMap<SmolStr, u64>,
    scalars: HashMap<u64, (SmolStr, StudioValueKind)>,
    channels: HashMap<u64, (u64, SmolStr)>,
    choices: HashMap<u64, (u64, SmolStr)>,
}

impl StudioProjection {
    fn new(path: PathId) -> Self {
        Self {
            path,
            next_key: 0,
            keys: HashMap::new(),
            scalars: HashMap::new(),
            channels: HashMap::new(),
            choices: HashMap::new(),
        }
    }

    fn key(&mut self, previous: &HashMap<SmolStr, u64>, name: &str) -> Option<u64> {
        let key = if let Some(&existing) = previous.get(name) {
            existing
        } else {
            self.next_key = self.next_key.checked_add(1)?;
            self.next_key
        };
        self.keys.insert(name.into(), key);
        Some(key)
    }

    fn publish(
        &mut self,
        store: &mut DataStore,
        selection: &UiValue,
        rows: &[UiValue],
    ) -> Result<(), InspectorSkinError> {
        let value = self
            .project(selection, rows)
            .ok_or(InspectorSkinError::Port(STUDIO_MODEL))?;
        set_projection(store, self.path, value, STUDIO_MODEL)
    }

    fn project(&mut self, selection: &UiValue, rows: &[UiValue]) -> Option<UiValue> {
        let previous = std::mem::take(&mut self.keys);
        self.scalars.clear();
        self.channels.clear();
        self.choices.clear();
        let mut groups: Vec<(u64, &str, Vec<UiValue>)> = Vec::new();
        for row in rows {
            let row = row.as_object()?;
            let favorite = row["in_favorites"].as_bool()?;
            let section = row["section"].as_str()?;
            let group_name = if favorite { "Favorites" } else { section };
            let group_key = if favorite {
                "favorites".into()
            } else {
                format_smolstr!("group/{section}")
            };
            let id = match self.keys.get(&group_key) {
                Some(&id) => id,
                None => self.key(&previous, &group_key)?,
            };
            if groups.last().is_none_or(|group| group.0 != id) {
                groups.push((id, group_name, Vec::new()));
            }
            groups.last_mut()?.2.push(self.field(&previous, row)?);
        }
        let groups = groups
            .into_iter()
            .map(|(id, label, fields)| {
                object([
                    ("id", id.into()),
                    ("label", label.into()),
                    ("fields", UiValue::from(fields)),
                ])
            })
            .collect::<Vec<_>>();
        let selection = selection.as_object();
        Some(object([
            (
                "document",
                selection
                    .and_then(|model| model.get("document"))
                    .cloned()
                    .unwrap_or(UiValue::U64(0)),
            ),
            (
                "targets",
                selection
                    .and_then(|model| model.get("targets"))
                    .cloned()
                    .unwrap_or(UiValue::List([].into())),
            ),
            ("groups", UiValue::from(groups)),
        ]))
    }

    fn field(
        &mut self,
        previous: &HashMap<SmolStr, u64>,
        row: &BTreeMap<SmolStr, UiValue>,
    ) -> Option<UiValue> {
        let id = self.key(previous, row["id"].as_str()?)?;
        let scalar = row["scalar"].as_object()?;
        let kind = scalar["kind"].as_str()?;
        let studio_kind = StudioValueKind::from_scalar(kind);
        self.scalars
            .insert(id, (scalar["id"].as_str()?.into(), studio_kind));
        let channels = row["channels"]
            .as_list()?
            .iter()
            .map(|channel| {
                let channel = channel.as_object()?;
                let key = channel["id"].as_str()?;
                let cid = self.key(previous, key)?;
                self.channels.insert(cid, (id, key.into()));
                let label = channel["label"].as_str()?;
                let axis = match label {
                    "X" => 1,
                    "Y" => 2,
                    "Z" => 3,
                    "W" => 4,
                    _ => 0,
                };
                Some(object([
                    ("id", cid.into()),
                    ("label", label.into()),
                    (
                        "value",
                        same_value(&channel["value"])
                            .cloned()
                            .unwrap_or(UiValue::Null),
                    ),
                    ("axis", UiValue::U64(axis)),
                    ("read_only", (!channel["editable"].as_bool()?).into()),
                    (
                        "reason",
                        channel["read_only_reason"].as_str().unwrap_or("").into(),
                    ),
                ]))
            })
            .collect::<Option<Vec<_>>>()?;
        let choices = scalar["choices"]
            .as_list()?
            .iter()
            .map(|choice| {
                let label = choice.as_object()?.get("id")?.as_str()?;
                let key = self.key(previous, &format_smolstr!("choice/{id}/{label}"))?;
                self.choices.insert(key, (id, label.into()));
                Some((key, label))
            })
            .collect::<Option<Vec<_>>>()?;
        let status = row["override_state"].as_str()?;
        let (value, mixed) = studio_kind.project(scalar, &choices);
        let choices = choices
            .into_iter()
            .map(|(key, label)| object([("id", key.into()), ("label", label.into())]))
            .collect::<Vec<_>>();
        Some(object([
            ("id", id.into()),
            ("label", row["label"].clone()),
            (
                "path",
                if status != "unsupported" || matches!(kind, "color" | "rgb") {
                    row["path"].clone()
                } else {
                    UiValue::Null
                },
            ),
            ("value", value),
            (
                "status",
                object([
                    ("overridden", (status == "overridden").into()),
                    (
                        "keyframed",
                        (row["keyframe"].as_str() == Some("keyed")).into(),
                    ),
                    ("driven", scalar["driven"].clone()),
                    ("mixed", mixed.into()),
                    (
                        "read_only",
                        (channels.is_empty() && !scalar["editable"].as_bool()?).into(),
                    ),
                    ("reason", scalar["read_only_reason"].clone()),
                ]),
            ),
            ("channels", UiValue::from(channels)),
            ("choices", UiValue::from(choices)),
            ("picker_view", UiValue::Null),
        ]))
    }
}

#[derive(Debug, Clone, Copy)]
enum StudioValueKind {
    Number,
    Int,
    UInt,
    Boolean,
    Text,
    Choice,
    Color,
    Unavailable,
}

impl StudioValueKind {
    fn from_scalar(kind: &str) -> Self {
        match kind {
            "number" => Self::Number,
            "int" => Self::Int,
            "uint" => Self::UInt,
            "boolean" => Self::Boolean,
            "text" | "asset" => Self::Text,
            "enum" => Self::Choice,
            "color" | "rgb" => Self::Color,
            _ => Self::Unavailable,
        }
    }

    fn ordinal(self) -> u64 {
        match self {
            Self::Number | Self::Int | Self::UInt => 0,
            Self::Boolean => 1,
            Self::Text => 2,
            Self::Choice => 3,
            Self::Color => 4,
            Self::Unavailable => 5,
        }
    }

    fn project(
        self,
        scalar: &BTreeMap<SmolStr, UiValue>,
        choices: &[(u64, &str)],
    ) -> (UiValue, bool) {
        let reading = &scalar[match self {
            Self::Number => "number",
            Self::Int => "integer",
            Self::UInt => "unsigned",
            Self::Boolean => "boolean",
            Self::Text | Self::Choice => "text",
            Self::Color => "color",
            Self::Unavailable => return (UiValue::U64(self.ordinal()), false),
        }];
        let same = same_value(reading);
        let value = match self {
            Self::Number | Self::Int | Self::UInt => same
                .and_then(finite_number)
                .map_or(UiValue::Null, Into::into),
            Self::Text => same.and_then(UiValue::as_str).unwrap_or("").into(),
            Self::Choice => same
                .and_then(UiValue::as_str)
                .and_then(|value| choices.iter().find(|(_, label)| *label == value))
                .map_or(UiValue::Null, |(key, _)| UiValue::U64(*key)),
            _ => same.cloned().unwrap_or(UiValue::Null),
        };
        (
            variant_value(self.ordinal(), value),
            reading == &UiValue::U64(2),
        )
    }
}

const MAX_EXACT_INTEGER: u64 = 1 << 53;

fn exact_integer(number: f64) -> bool {
    number.abs() <= MAX_EXACT_INTEGER as f64 && number.fract() == 0.0
}

fn same_value(reading: &UiValue) -> Option<&UiValue> {
    let [UiValue::U64(0), value] = reading.as_list()? else {
        return None;
    };
    Some(value)
}

fn variant_value(variant: u64, value: UiValue) -> UiValue {
    UiValue::List([UiValue::U64(variant), value].into())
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
        let unavailable = variant_value(3, "Unavailable".into());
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
                if kind == "number" {
                    reading.clone()
                } else {
                    unavailable.clone()
                },
            ),
            (
                "integer",
                if kind == "int" {
                    reading.clone()
                } else {
                    unavailable.clone()
                },
            ),
            (
                "unsigned",
                if kind == "uint" {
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
    object([
        ("mode", mode.into()),
        (
            "number",
            value
                .as_f64()
                .filter(|value| value.is_finite())
                .map_or(UiValue::Null, Into::into),
        ),
        ("integer", value.as_i64().map_or(UiValue::Null, Into::into)),
        ("unsigned", value.as_u64().map_or(UiValue::Null, Into::into)),
        ("boolean", value.as_bool().map_or(UiValue::Null, Into::into)),
        ("text", value.as_str().map_or(UiValue::Null, Into::into)),
        (
            "color",
            if matches!(value, UiValue::Color(_)) {
                value
            } else {
                UiValue::Null
            },
        ),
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
        Consensus::Same(value) => variant_value(0, value),
        Consensus::SameNull => UiValue::U64(1),
        Consensus::Mixed => UiValue::U64(2),
        Consensus::Unavailable(reason) => variant_value(3, reason.0.into()),
    }
}

fn finite_number(value: &UiValue) -> Option<f64> {
    match value {
        UiValue::F64(value) if value.is_finite() => Some(*value),
        UiValue::I64(value) if value.unsigned_abs() <= MAX_EXACT_INTEGER => Some(*value as f64),
        UiValue::U64(value) if *value <= MAX_EXACT_INTEGER => Some(*value as f64),
        _ => None,
    }
}

fn object<const N: usize>(fields: [(&str, UiValue); N]) -> UiValue {
    UiValue::Object(BTreeMap::from(fields.map(|(key, value)| (key.into(), value))).into())
}
