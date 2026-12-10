use std::collections::HashMap;

use fret_core::{
    CoreEditProposal, EditMode, EditPhase, NodeId, TreeId, UiAction, UiTree, behaviors::FocusCause,
    value::VectorChannel,
};
use fret_data::{
    BlueprintError, DataStore, FieldKind, PathId, PathOrigin, UiValue, ValueKind,
    frame::PublishedAction,
    patch::{CustomTagSpec, MountedBlueprint},
    schema::{FieldDescriptor, PartSpec, PropSpec, PropType, TagDescriptor, TypeDescriptor},
    store::StoreId,
};
use smol_str::{SmolStr, format_smolstr};
use thiserror::Error;

use crate::{
    Consensus, DocumentEditSink, DraftId, EditReceipt, FieldDraft, FieldKindId, FieldView, GroupId,
    InspectorController, KeyframeMark, ListEdit, MapKeyDraft, OverrideState, WriteRejection,
    collections::payload_kind,
};

pub(crate) const TAG: &str = "reflection_inspector";
const PARTS: &[PartSpec] = &[
    PartSpec::required("filter").with_max_count(1),
    PartSpec::required("sections").with_max_count(1),
];
const TAG_SPEC: CustomTagSpec = CustomTagSpec::new(TAG, &[])
    .with_properties(&[PropSpec {
        name: "rows",
        kind: PropType::Value(ValueKind::List),
        required: true,
    }])
    .with_parts(PARTS)
    .with_authoring_descriptor(descriptor);

const ROW_FIELDS: &[(&str, &str)] = &[
    ("kind", "String"),
    ("path", "String"),
    ("depth", "Int"),
    ("state", "String"),
    ("value", "String"),
    ("number_value", "Number"),
    ("int_value", "Int"),
    ("uint_value", "u64"),
    ("bool_value", "Bool"),
    ("color_value", "Color"),
    ("vec2_value", "List<Number>"),
    ("vec3_value", "List<Number>"),
    ("vec4_value", "List<Number>"),
    ("count", "Int"),
    ("optional", "Bool"),
    ("present", "Bool"),
    ("presence_state", "String"),
    ("keyframe", "String"),
    ("override_state", "String"),
    ("read_only", "Bool"),
    ("driven", "Bool"),
    ("favorite", "Bool"),
    ("read_only_reason", "String"),
    ("reason", "String"),
    ("error_code", "String"),
    ("error", "String"),
    ("list_item", "Bool"),
    ("widget", "String"),
    ("options", "List<String>"),
    ("unit", "String"),
    ("tooltip", "String"),
    ("precision", "Int"),
    ("step", "Number"),
    ("expanded", "Bool"),
];

fn descriptor() -> TagDescriptor {
    let mut descriptor =
        TAG_SPEC.descriptor("fret-inspector", 1, "fret-inspector.reflection_inspector");
    let required = [
        ("id", "String"),
        ("role", "String"),
        ("label", "String"),
        ("in_favorites", "Bool"),
        ("editor", "String"),
    ];
    descriptor.types.push(TypeDescriptor {
        id: "InspectorFieldRow".into(),
        codec: "record".into(),
        fields: required
            .into_iter()
            .map(|field| (field, true))
            .chain(ROW_FIELDS.iter().copied().map(|field| (field, false)))
            .map(|((key, kind), required)| FieldDescriptor {
                key: key.into(),
                kind: kind.into(),
                nullable: !required,
                required,
                writable: editable_row_field(key),
            })
            .collect(),
    });
    if let Some(rows) = descriptor
        .properties
        .iter_mut()
        .find(|prop| prop.key == "rows")
    {
        rows.kind = "List<InspectorFieldRow>".into();
    }
    descriptor
}

/// The authored attachment, local `query` state, and host-owned `rows` port. A skin supplies
/// its own component, field controls, layout, and labels.
#[derive(Debug)]
pub struct InspectorParts {
    tree: TreeId,
    store: StoreId,
    root: NodeId,
    pub filter: NodeId,
    pub sections: NodeId,
    pub query: PathId,
    pub rows: PathId,
    routes: HashMap<SmolStr, RowRoute>,
}

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum InspectorSkinError {
    #[error("the inspector attachment belongs to a different mount, tree, or data store")]
    ForeignMount,
    #[error("the inspector skin must expose a valid `{0}` port")]
    Port(&'static str),
    #[error("the inspector skin must expose a `{0}` part")]
    Part(&'static str),
    #[error(transparent)]
    Blueprint(#[from] BlueprintError),
}

#[derive(Debug, PartialEq)]
pub enum InspectorAction {
    Forward,
    Handled,
    Applied(EditReceipt),
    Rejected(WriteRejection),
}

pub(crate) fn edit_result(result: Result<Option<EditReceipt>, WriteRejection>) -> InspectorAction {
    match result {
        Ok(Some(receipt)) => InspectorAction::Applied(receipt),
        Ok(None) => InspectorAction::Handled,
        Err(issue) => InspectorAction::Rejected(issue),
    }
}

#[derive(Debug)]
enum RowAddress {
    Section(GroupId),
    Field {
        path: SmolStr,
        channel: Option<VectorChannel>,
        item: Option<(SmolStr, usize)>,
    },
    MapKey(DraftId),
}

#[derive(Debug)]
struct RowRoute {
    generation: (u64, u64),
    index: usize,
    row: RowAddress,
}

fn editable_row_field(name: &str) -> bool {
    matches!(
        name,
        "editor"
            | "value"
            | "number_value"
            | "int_value"
            | "uint_value"
            | "bool_value"
            | "color_value"
            | "vec2_value"
            | "vec3_value"
            | "vec4_value"
    )
}

impl InspectorParts {
    /// Registers the inspector's editable `InspectorFieldRow` model and required parts.
    pub const TAG_SPEC: CustomTagSpec = TAG_SPEC;

    pub fn attach(
        tree: &UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        root: NodeId,
    ) -> Result<Self, InspectorSkinError> {
        if mount.tree_id() != tree.id()
            || !mount.is_live_node(root)
            || mount.tag(root) != Some(TAG)
            || tree.kind(root).is_none()
        {
            return Err(InspectorSkinError::ForeignMount);
        }
        let rows = mount
            .binding_path(root, "rows")
            .filter(|&path| store.is_host_source(path))
            .ok_or(InspectorSkinError::Port("rows"))?;
        if !mount.tracks_changes(store) {
            return Err(InspectorSkinError::Port("rows"));
        }
        let filter = find_part(tree, mount, root, "filter")?;
        let sections = find_part(tree, mount, root, "sections")?;
        let query =
            filter_path(mount, store, root, filter).ok_or(InspectorSkinError::Port("query"))?;
        Ok(Self {
            tree: tree.id(),
            store: store.id(),
            root,
            filter,
            sections,
            query,
            rows,
            routes: HashMap::new(),
        })
    }

    pub fn root(&self) -> NodeId {
        self.root
    }

    /// Identifies query and row writes that belong to the Inspector's action consumer.
    pub fn owns_write_path(&self, store: &DataStore, path: PathId) -> bool {
        self.store == store.id() && (path == self.query || store.row_source_path(path) == self.rows)
    }

    /// Publishes an authored row model. Keyed loops preserve field and map-key editor identity.
    pub fn publish(
        &mut self,
        controller: &mut InspectorController,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &mut MountedBlueprint,
    ) -> Result<(), InspectorSkinError> {
        if !self.belongs_to(tree, store, mount) {
            return Err(InspectorSkinError::ForeignMount);
        }
        controller.retire_dead_input(tree, |node| mount.is_live_node(node));
        store.register_transactional_row_source(mount, self.rows);
        loop {
            self.query = filter_path(mount, store, self.root, self.filter)
                .ok_or(InspectorSkinError::Port("query"))?;
            let mut projection = Projection {
                controller,
                values: Vec::new(),
                routes: HashMap::new(),
                prefix: SmolStr::default(),
            };
            let view = controller.view();
            for field in &view.favorites {
                projection.prefix = favorite_row_prefix(&field.meta.path);
                projection.field(field, 0);
            }
            projection.prefix = SmolStr::default();
            for section in view.sections {
                projection.row(
                    format_smolstr!("section/{}", section.id.0),
                    "",
                    RowAddress::Section(section.id.clone()),
                    [
                        ("role", "section".into()),
                        ("label", section.id.0.as_str().into()),
                        ("expanded", section.expanded.into()),
                    ],
                );
                if section.expanded {
                    for field in &section.fields {
                        projection.field(field, 0);
                    }
                }
            }
            let focused_rows: Vec<_> = tree
                .focused_seats()
                .filter_map(|(seat, node)| {
                    let id = mount.active_prop(store, node, "inspector_row")?;
                    self.current_row(controller, id.as_str()?)?;
                    projection.routes.get(id.as_str()?)?;
                    within(tree, self.sections, node).then_some(())?;
                    Some((seat, tree.focus_surface(seat)?, tree.occupant_id(node)?, id))
                })
                .collect();
            set_port(store, self.query, controller.filter().into(), "query")?;
            set_port(
                store,
                self.rows,
                UiValue::List(projection.values.into()),
                "rows",
            )?;
            mount.flush(tree, store)?;
            self.query = filter_path(mount, store, self.root, self.filter)
                .ok_or(InspectorSkinError::Port("query"))?;
            self.routes = projection.routes;
            for (seat, surface, prior, id) in focused_rows {
                if !prior.is_live_in(tree)
                    && (tree.focused_for_seat(seat).is_none()
                        || tree.focus_cause_for_seat(seat) == Some(FocusCause::Restored))
                    && mount.active_prop(store, prior.node, "inspector_row") == Some(id)
                {
                    let _ = tree.set_focus_for_seat(surface, seat, prior.node);
                }
            }
            if !controller.retire_dead_input(tree, |node| mount.is_live_node(node)) {
                return Ok(());
            }
        }
    }

    /// Settles a published edit, including the terminal for a retired occupant.
    pub fn handle_published_action(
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
        if published.edit_phase() == Some(EditPhase::Cancel)
            && published
                .occupant
                .is_some_and(|source| !source.is_live_in(tree))
        {
            return InspectorAction::Forward;
        }
        self.handle_action(controller, tree, store, mount, &published.action, sink)
    }

    /// Settles an action while its originating row is still live.
    pub fn handle_action(
        &self,
        controller: &mut InspectorController,
        tree: &UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        action: &UiAction,
        sink: &mut DocumentEditSink<'_>,
    ) -> InspectorAction {
        if !self.belongs_to(tree, store, mount) {
            return InspectorAction::Forward;
        }
        let result = match action {
            UiAction::SetPath {
                source,
                path,
                mode,
                phase,
                seat,
                surface,
                tx,
                channel,
                reason,
                ..
            } if surface.tree == self.tree && mount.is_live_node(*source) => {
                if *source == self.filter
                    && filter_path(mount, store, self.root, self.filter) == Some(*path)
                    && channel.is_none()
                {
                    if matches!(phase, EditPhase::Live | EditPhase::Commit)
                        && let EditMode::Absolute(UiValue::Str(text)) = mode
                    {
                        controller.set_filter(text.as_ref());
                    }
                    return InspectorAction::Handled;
                }
                if store.row_source_path(*path) != self.rows
                    || !within(tree, self.sections, *source)
                {
                    return InspectorAction::Forward;
                }
                let Some(id) = mount.active_prop(store, *source, "inspector_row") else {
                    return InspectorAction::Handled;
                };
                let Some(id) = id.as_str() else {
                    return InspectorAction::Handled;
                };
                let Some(route) = self.current_row(controller, id) else {
                    return InspectorAction::Handled;
                };
                if *surface != tree.surface_origin(tree.interaction_root(*source)) {
                    return InspectorAction::Handled;
                }
                let Some((_, index, column)) = store.row_field_binding(*path) else {
                    return InspectorAction::Handled;
                };
                if index != route.index
                    || !editable_row_field(column)
                    || mount
                        .write_binding(*source, "value")
                        .map(|binding| binding.path)
                        != Some(*path)
                    || store
                        .public_value(self.rows)
                        .and_then(UiValue::as_list)
                        .and_then(|rows| rows.get(index))
                        .and_then(UiValue::as_object)
                        .and_then(|row| row.get("id"))
                        .and_then(UiValue::as_str)
                        != Some(id)
                {
                    return InspectorAction::Handled;
                }
                match &route.row {
                    RowAddress::Field {
                        path,
                        channel: row_channel,
                        ..
                    } => {
                        let Some(source) = tree.occupant_id(*source) else {
                            return InspectorAction::Handled;
                        };
                        let proposal = CoreEditProposal::new(
                            *tx,
                            *phase,
                            mode.clone(),
                            *reason,
                            *seat,
                            *surface,
                        );
                        controller.route_field_edit(
                            (path, row_channel.or(*channel)),
                            source,
                            &proposal,
                            sink,
                        )
                    }
                    RowAddress::MapKey(id) => match (phase, mode) {
                        (EditPhase::Cancel, _) => {
                            controller.cancel_map_key(*id);
                            Ok(None)
                        }
                        (
                            EditPhase::Live | EditPhase::Commit,
                            EditMode::Absolute(UiValue::Str(text)),
                        ) => {
                            controller.edit_map_key(*id, text.as_ref());
                            if *phase == EditPhase::Commit {
                                controller.commit_map_key(*id, None, sink).map(Some)
                            } else {
                                Ok(None)
                            }
                        }
                        _ => Ok(None),
                    },
                    _ => return InspectorAction::Forward,
                }
            }
            UiAction::Trigger {
                source,
                action,
                payload: Some(payload),
                surface,
                ..
            } if surface.tree == self.tree
                && mount.is_live_node(*source)
                && within(tree, self.sections, *source) =>
            {
                let Some(action) = store
                    .action_interner()
                    .resolve(*action)
                    .and_then(|action| action.strip_prefix("fret.inspector."))
                else {
                    return InspectorAction::Forward;
                };
                let Some(route) = payload
                    .as_str()
                    .and_then(|id| self.current_row(controller, id))
                else {
                    return InspectorAction::Handled;
                };
                match (&route.row, action) {
                    (RowAddress::Section(group), "fold") => {
                        controller.toggle_section(group);
                        Ok(None)
                    }
                    (RowAddress::Field { path, .. }, "optional") => {
                        let present =
                            controller.fields_presence(path) != Some(Consensus::Same(true));
                        controller.set_optional(path, present, None, sink).map(Some)
                    }
                    (RowAddress::Field { path, .. }, "list_add") => controller
                        .edit_list(path, ListEdit::AddDefault, sink)
                        .map(Some),
                    (
                        RowAddress::Field {
                            item: Some((path, index)),
                            ..
                        },
                        "list_remove",
                    ) => controller
                        .edit_list(path, ListEdit::Remove(*index), sink)
                        .map(Some),
                    (
                        RowAddress::Field {
                            item: Some((path, index)),
                            ..
                        },
                        "list_up" | "list_down",
                    ) => {
                        let to = if action == "list_up" {
                            index.saturating_sub(1)
                        } else {
                            index + 1
                        };
                        controller
                            .edit_list(path, ListEdit::Move { from: *index, to }, sink)
                            .map(Some)
                    }
                    (RowAddress::Field { path, .. }, "map_add") => {
                        controller.begin_map_insert(path).map(|_| None)
                    }
                    (RowAddress::MapKey(id), "map_remove") => controller.remove_map_key(*id, sink),
                    (RowAddress::MapKey(id), "map_apply") => {
                        controller.commit_map_key(*id, None, sink).map(Some)
                    }
                    (RowAddress::MapKey(id), "map_cancel") => {
                        controller.cancel_map_key(*id);
                        Ok(None)
                    }
                    (RowAddress::Field { path, .. }, "revert") => {
                        controller.revert_override(path, sink).map(Some)
                    }
                    (RowAddress::Field { path, .. }, "keyframe") => {
                        controller.toggle_keyframe(path, sink).map(Some)
                    }
                    _ => return InspectorAction::Forward,
                }
            }
            _ => return InspectorAction::Forward,
        };
        edit_result(result)
    }

    fn belongs_to(&self, tree: &UiTree, store: &DataStore, mount: &MountedBlueprint) -> bool {
        if self.tree != tree.id()
            || self.store != store.id()
            || mount.tree_id() != tree.id()
            || !mount.is_live_node(self.root)
            || mount.tag(self.root) != Some(TAG)
        {
            return false;
        }
        mount.binding_path(self.root, "rows") == Some(self.rows)
            && [(self.filter, "filter"), (self.sections, "sections")]
                .into_iter()
                .all(|(node, part)| {
                    mount.is_live_node(node)
                        && mount.part(node) == Some(part)
                        && within(tree, self.root, node)
                })
    }

    fn current_row(&self, controller: &InspectorController, id: &str) -> Option<&RowRoute> {
        let route = self.routes.get(id)?;
        let path = match &route.row {
            RowAddress::Field { path, .. } => path.as_str(),
            RowAddress::MapKey(id) => controller.map_draft(*id)?.path.as_str(),
            RowAddress::Section(_) => "",
        };
        (route.generation == controller.row_generation(path)).then_some(route)
    }

    pub fn color_edit_target(
        &self,
        controller: &InspectorController,
        tree: &UiTree,
        mount: &MountedBlueprint,
        picker: NodeId,
        row: &str,
    ) -> Option<crate::ColorEditTarget> {
        let RowAddress::Field {
            path,
            channel: None,
            ..
        } = &self.current_row(controller, row)?.row
        else {
            return None;
        };
        if self.tree != tree.id() || !within(tree, self.sections, picker) {
            return None;
        }
        controller.capture_color_target(path, tree, mount, picker)
    }
}

fn filter_path(
    mount: &MountedBlueprint,
    store: &DataStore,
    root: NodeId,
    filter: NodeId,
) -> Option<PathId> {
    let path = mount.state_path(Some(root), "query")?;
    (store.origin(path) == Some(PathOrigin::Local)
        && store.public_value(path).is_some()
        && mount.write_binding(filter, "value")?.path == path)
        .then_some(path)
}

pub(crate) fn within(tree: &UiTree, root: NodeId, node: NodeId) -> bool {
    std::iter::successors(Some(node), |node| tree.parent(*node)).any(|node| node == root)
}

pub(crate) fn find_part(
    tree: &UiTree,
    mount: &MountedBlueprint,
    root: NodeId,
    part: &'static str,
) -> Result<NodeId, InspectorSkinError> {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if node != root
            && mount
                .module()
                .custom_tags()
                .iter()
                .any(|tag| tag.is_part_boundary() && mount.tag(node) == Some(tag.tag))
        {
            continue;
        }
        if mount.part(node) == Some(part) {
            return Ok(node);
        }
        pending.extend(
            tree.children(node)
                .iter()
                .copied()
                .filter(|&id| mount.is_live_node(id)),
        );
    }
    Err(InspectorSkinError::Part(part))
}

fn set_port(
    store: &mut DataStore,
    path: PathId,
    value: UiValue,
    port: &'static str,
) -> Result<(), InspectorSkinError> {
    if store.public_value(path) == Some(&value) || store.set(path, value) {
        Ok(())
    } else {
        Err(InspectorSkinError::Port(port))
    }
}

struct Projection<'a> {
    controller: &'a InspectorController,
    values: Vec<UiValue>,
    routes: HashMap<SmolStr, RowRoute>,
    prefix: SmolStr,
}

/// A favorite root may also contain another favorite. Each occurrence has its own UI identity.
pub(crate) fn favorite_row_prefix(path: &str) -> SmolStr {
    format_smolstr!("favorite/{}:{path}/", path.len())
}

impl Projection<'_> {
    fn row(
        &mut self,
        id: SmolStr,
        path: &str,
        row: RowAddress,
        data: impl IntoIterator<Item = (&'static str, UiValue)>,
    ) {
        let generation = self.controller.row_generation(path);
        let id = format_smolstr!("{}/{}/{}{id}", generation.0, generation.1, self.prefix);
        self.routes.insert(
            id.clone(),
            RowRoute {
                generation,
                index: self.values.len(),
                row,
            },
        );
        self.values.push(UiValue::Object(
            ROW_FIELDS
                .iter()
                .map(|&(key, _)| (key.into(), UiValue::Null))
                .chain([("editor".into(), "".into())])
                .chain(data.into_iter().map(|(key, value)| (key.into(), value)))
                .chain([
                    ("id".into(), id.as_str().into()),
                    ("in_favorites".into(), (!self.prefix.is_empty()).into()),
                ])
                .collect::<std::collections::BTreeMap<_, _>>()
                .into(),
        ));
    }

    fn field(&mut self, field: &FieldView, depth: i64) {
        let path = field.meta.path.as_str();
        let kind = FieldKindId::of(payload_kind(&field.meta.kind));
        let item = field.list_index.and_then(|index| {
            let (parent, _) = path.rsplit_once('[')?;
            Some((parent.into(), index))
        });
        let keyframed = state(&field.keyframe, |mark| match mark {
            KeyframeMark::Unsupported => "unsupported",
            KeyframeMark::Unanimated => "unanimated",
            KeyframeMark::AnimatedUnkeyed => "animated-unkeyed",
            KeyframeMark::KeyedAtPlayhead => "keyed-at-playhead",
        });
        let overridden = state(&field.override_state, |flag| match flag {
            OverrideState::Unsupported => "unsupported",
            OverrideState::Inherited => "inherited",
            OverrideState::Overridden => "overridden",
        });
        let label = if field.meta.label.is_empty() {
            path
        } else {
            &field.meta.label
        };
        let draft = if kind == FieldKindId::Enum {
            None
        } else {
            field.draft.as_ref()
        };
        let value = display_value(&field.value, draft);
        let count = match &value {
            UiValue::List(items) => i64::try_from(items.len()).ok(),
            UiValue::Object(items) => i64::try_from(items.len()).ok(),
            _ => None,
        };
        let (code, message) = issue(field.draft.as_ref().and_then(|draft| draft.issue.as_ref()));
        self.row(
            format_smolstr!("field/{path}"),
            path,
            RowAddress::Field {
                path: path.into(),
                channel: None,
                item,
            },
            [
                ("role", "field".into()),
                ("kind", kind.name().into()),
                ("path", path.into()),
                ("label", label.into()),
                ("depth", depth.into()),
                ("state", state(&field.value, |_| "same").into()),
                ("editor", display_text(&value)),
                ("optional", field.presence.is_some().into()),
                (
                    "present",
                    (field.presence == Some(Consensus::Same(true))).into(),
                ),
                (
                    "presence_state",
                    field
                        .presence
                        .as_ref()
                        .map_or("", |presence| {
                            state(presence, |value| if *value { "present" } else { "absent" })
                        })
                        .into(),
                ),
                ("keyframe", keyframed.into()),
                ("override_state", overridden.into()),
                ("read_only", field.read_only.into()),
                ("driven", field.driven.into()),
                ("favorite", field.favorite.into()),
                ("read_only_reason", text(field.read_only_reason.as_ref())),
                ("reason", reason(&field.value)),
                ("error_code", code),
                ("error", message),
                ("list_item", field.list_index.is_some().into()),
                (
                    "widget",
                    field
                        .widget
                        .as_ref()
                        .map_or("", |widget| widget.part.as_str())
                        .into(),
                ),
                (
                    "options",
                    match payload_kind(&field.meta.kind) {
                        FieldKind::Enum(options) => UiValue::List(
                            options
                                .iter()
                                .map(|option| option.as_str().into())
                                .collect(),
                        ),
                        _ => UiValue::Null,
                    },
                ),
                ("unit", text(field.meta.unit.as_ref())),
                ("tooltip", text(field.meta.tooltip.as_ref())),
                (
                    "precision",
                    field
                        .meta
                        .precision
                        .map_or(UiValue::Null, |n| i64::from(n).into()),
                ),
                ("step", field.meta.step.map_or(UiValue::Null, Into::into)),
            ]
            .into_iter()
            .chain(typed_row_value(&value))
            .chain(count.map(|count| ("count", UiValue::I64(count)))),
        );
        for channel in &field.channels {
            // An absent optional vector has no editable components.
            let consensus = match (&channel.value, &field.presence) {
                (Consensus::Unavailable(_), _) | (_, None | Some(Consensus::Same(true))) => {
                    &channel.value
                }
                _ => &Consensus::Unavailable(crate::ReasonId("channel.unavailable".into())),
            };
            let value = display_value(consensus, channel.draft.as_ref());
            let (code, message) = issue(
                channel
                    .draft
                    .as_ref()
                    .and_then(|draft| draft.issue.as_ref()),
            );
            self.row(
                format_smolstr!("channel/{path}/{}", channel.channel.index()),
                path,
                RowAddress::Field {
                    path: path.into(),
                    channel: Some(channel.channel),
                    item: None,
                },
                [
                    ("role", "channel".into()),
                    ("path", path.into()),
                    ("label", channel.label.into()),
                    ("depth", (depth + 1).into()),
                    ("state", state(consensus, |_| "same").into()),
                    ("editor", display_text(&value)),
                    ("reason", reason(consensus)),
                    ("read_only", field.read_only.into()),
                    ("favorite", field.favorite.into()),
                    ("error_code", code),
                    ("error", message),
                ]
                .into_iter()
                .chain(typed_row_value(&value)),
            );
        }
        for child in &field.children {
            if let Some(draft) = child.map_key.and_then(|id| self.controller.map_draft(id)) {
                self.map_key(draft, depth + 1, field.read_only);
            }
            self.field(child, depth + 1);
        }
        if kind == FieldKindId::Map {
            for draft in self.controller.map_drafts(path) {
                if !field
                    .children
                    .iter()
                    .any(|child| child.map_key == Some(draft.id))
                {
                    self.map_key(draft, depth + 1, field.read_only);
                }
            }
        }
    }

    fn map_key(&mut self, draft: &MapKeyDraft, depth: i64, read_only: bool) {
        let (code, message) = issue(draft.issue.as_ref());
        self.row(
            format_smolstr!("map-key/{}", draft.id.0),
            &draft.path,
            RowAddress::MapKey(draft.id),
            [
                ("role", "map-key".into()),
                ("path", draft.path.as_str().into()),
                ("label", draft.original.as_deref().unwrap_or("").into()),
                ("editor", draft.text.as_str().into()),
                ("depth", depth.into()),
                ("read_only", read_only.into()),
                ("error_code", code),
                ("error", message),
            ],
        );
    }
}

fn text(value: Option<&SmolStr>) -> UiValue {
    value.map_or("", SmolStr::as_str).into()
}

fn issue(issue: Option<&WriteRejection>) -> (UiValue, UiValue) {
    issue.map_or_else(
        || ("".into(), "".into()),
        |issue| (issue.code.as_str().into(), issue.message.as_str().into()),
    )
}

fn reason<T>(value: &Consensus<T>) -> UiValue {
    match value {
        Consensus::Unavailable(reason) => reason.0.as_str().into(),
        _ => "".into(),
    }
}

fn state<T>(value: &Consensus<T>, same: impl FnOnce(&T) -> &'static str) -> &'static str {
    match value {
        Consensus::Same(value) => same(value),
        Consensus::SameNull => "same",
        Consensus::Mixed => "mixed",
        Consensus::Unavailable(_) => "unavailable",
    }
}

fn display_value(value: &Consensus<UiValue>, draft: Option<&FieldDraft>) -> UiValue {
    match (value, draft.map(|draft| &draft.mode)) {
        (_, Some(EditMode::Absolute(value))) => value.clone(),
        (
            Consensus::Same(value),
            Some(mode @ (EditMode::RelativeDelta(_) | EditMode::ScaleRatio(_))),
        ) => mode.apply_to(value).unwrap_or(UiValue::Null),
        (Consensus::Same(value), None) => value.clone(),
        _ => UiValue::Null,
    }
}

fn typed_row_value(value: &UiValue) -> Option<(&'static str, UiValue)> {
    let key = match value {
        UiValue::Str(_) => "value",
        UiValue::F64(value) if value.is_finite() => "number_value",
        UiValue::I64(_) => "int_value",
        UiValue::U64(_) => "uint_value",
        UiValue::Bool(_) => "bool_value",
        UiValue::Color(_) => "color_value",
        UiValue::Vec2(values) => return row_vector("vec2_value", values),
        UiValue::Vec3(values) => return row_vector("vec3_value", values),
        UiValue::Vec4(values) => return row_vector("vec4_value", values),
        _ => return None,
    };
    Some((key, value.clone()))
}

fn row_vector(key: &'static str, values: &[f32]) -> Option<(&'static str, UiValue)> {
    values.iter().all(|value| value.is_finite()).then(|| {
        (
            key,
            UiValue::List(values.iter().map(|&value| value.into()).collect()),
        )
    })
}

fn display_text(value: &UiValue) -> UiValue {
    match value {
        UiValue::Str(_) => value.clone(),
        UiValue::Bool(value) => value.to_string().into(),
        UiValue::I64(value) => value.to_string().into(),
        UiValue::U64(value) => value.to_string().into(),
        UiValue::F64(value) => value.to_string().into(),
        _ => "".into(),
    }
}
