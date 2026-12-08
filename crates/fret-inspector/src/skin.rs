use std::collections::HashMap;

use fret_core::{
    CoreEditProposal, EditMode, EditPhase, NodeId, TreeId, UiAction, UiTree, value::VectorChannel,
};
use fret_data::{
    BlueprintError, DataStore, FieldKind, PathId, PathOrigin, UiValue, ValueKey,
    frame::PublishedAction,
    patch::{CustomTagSpec, MountedBlueprint},
    schema::{FieldDescriptor, PartSpec, TagDescriptor, TypeDescriptor},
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
    .with_parts(PARTS)
    .with_authoring_descriptor(descriptor);

fn descriptor() -> TagDescriptor {
    let mut descriptor =
        TAG_SPEC.descriptor("fret-inspector", 1, "fret-inspector.reflection_inspector");
    let required = [("id", "RowKey"), ("role", "String"), ("label", "String")];
    let optional = [
        ("kind", "String"),
        ("path", "String"),
        ("depth", "Int"),
        ("state", "String"),
        ("value", "Value"),
        ("color_value", "Color"),
        ("vec2_value", "Vec2"),
        ("vec3_value", "Vec3"),
        ("vec4_value", "Vec4"),
        ("count", "Int"),
        ("editor", "String"),
        ("optional", "Bool"),
        ("present", "Bool"),
        ("presence_state", "String"),
        ("keyframe", "String"),
        ("override", "String"),
        ("read_only", "Bool"),
        ("driven", "Bool"),
        ("favorite", "Bool"),
        ("in_favorites", "Bool"),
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
    descriptor.types.push(TypeDescriptor {
        id: "InspectorFieldRow".into(),
        codec: "record".into(),
        fields: required
            .into_iter()
            .map(|field| (field, true))
            .chain(optional.into_iter().map(|field| (field, false)))
            .map(|((key, kind), required)| FieldDescriptor {
                key: key.into(),
                kind: kind.into(),
                nullable: !required,
                required,
                writable: matches!(key, "value" | "editor"),
            })
            .collect(),
    });
    descriptor
}

/// The authored attachment and the mount-local `query` and `rows` ports. A skin supplies its
/// own template, field controls, layout, and labels. See the crate README for the row schema.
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
    row: RowAddress,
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
            || mount.has_controller_output(root, "rows")
            || tree.kind(root).is_none()
        {
            return Err(InspectorSkinError::ForeignMount);
        }
        let instance = mount
            .instance(root)
            .unwrap_or_else(|| mount.root_instance());
        let local = |name| {
            mount
                .get_local(store, instance, name)
                .ok_or(InspectorSkinError::Port(name))?;
            mount
                .local_path(instance, name)
                .filter(|&path| store.origin(path) == Some(PathOrigin::Local))
                .ok_or(InspectorSkinError::Port(name))
        };
        let query = local("query")?;
        let rows = local("rows")?;
        let filter = find_part(tree, mount, root, "filter")?;
        let sections = find_part(tree, mount, root, "sections")?;
        if mount
            .write_binding(filter, "value")
            .is_none_or(|binding| binding.path != query)
        {
            return Err(InspectorSkinError::Port("query"));
        }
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
        let base = store.vector_projection(path).map_or(path, |(base, _)| base);
        self.store == store.id()
            && (base == self.query
                || store
                    .row_projection(base)
                    .is_some_and(|(list, key, _, field)| {
                        list == self.rows && key == "id" && matches!(field, "value" | "editor")
                    }))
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
        loop {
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
            set_port(store, self.query, controller.filter().into(), "query")?;
            set_port(
                store,
                self.rows,
                UiValue::List(projection.values.into()),
                "rows",
            )?;
            mount.flush(tree, store)?;
            self.routes = projection.routes;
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

    /// Settles a legacy raw action while its originating row is still live.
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
                if *source == self.filter && *path == self.query && channel.is_none() {
                    if matches!(phase, EditPhase::Live | EditPhase::Commit)
                        && let EditMode::Absolute(UiValue::Str(text)) = mode
                    {
                        controller.set_filter(text.as_ref());
                    }
                    return InspectorAction::Handled;
                }
                let Some((list, "id", ValueKey::Str(id), "value" | "editor")) =
                    store.row_projection(*path)
                else {
                    return InspectorAction::Forward;
                };
                if list != self.rows || !within(tree, self.sections, *source) {
                    return InspectorAction::Forward;
                }
                let Some(route) = self.current_row(controller, id) else {
                    return InspectorAction::Handled;
                };
                match &route.row {
                    RowAddress::Field {
                        path,
                        channel: row_channel,
                        ..
                    } => {
                        if *surface != tree.surface_origin(tree.interaction_root(*source)) {
                            return InspectorAction::Handled;
                        }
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
            || mount.has_controller_output(self.root, "rows")
        {
            return false;
        }
        let instance = mount
            .instance(self.root)
            .unwrap_or_else(|| mount.root_instance());
        mount.local_path(instance, "query") == Some(self.query)
            && mount.local_path(instance, "rows") == Some(self.rows)
            && mount.get_local(store, instance, "query").is_some()
            && mount
                .write_binding(self.filter, "value")
                .is_some_and(|binding| binding.path == self.query)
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
    if store.set(path, value.clone()) || store.get(path) == Some(&value) {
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
        self.values.push(UiValue::Object(
            data.into_iter()
                .map(|(key, value)| (key.into(), value))
                .chain([
                    ("id".into(), id.as_str().into()),
                    ("in_favorites".into(), (!self.prefix.is_empty()).into()),
                ])
                .collect::<std::collections::BTreeMap<_, _>>()
                .into(),
        ));
        self.routes.insert(id, RowRoute { generation, row });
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
        let typed_value = match value {
            UiValue::Color(_) => Some(("color_value", value.clone())),
            UiValue::Vec2(_) => Some(("vec2_value", value.clone())),
            UiValue::Vec3(_) => Some(("vec3_value", value.clone())),
            UiValue::Vec4(_) => Some(("vec4_value", value.clone())),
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
                (
                    "value",
                    if is_wire_value(&value) {
                        value.clone()
                    } else {
                        UiValue::Null
                    },
                ),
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
                ("override", overridden.into()),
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
            .chain(typed_value)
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
                    ("value", value.clone()),
                    ("editor", display_text(&value)),
                    ("reason", reason(consensus)),
                    ("read_only", field.read_only.into()),
                    ("favorite", field.favorite.into()),
                    ("error_code", code),
                    ("error", message),
                ],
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

fn is_wire_value(value: &UiValue) -> bool {
    match value {
        UiValue::Null | UiValue::Bool(_) | UiValue::I64(_) | UiValue::U64(_) | UiValue::Str(_) => {
            true
        }
        UiValue::F64(value) => value.is_finite(),
        UiValue::List(items) => items.iter().all(is_wire_value),
        UiValue::Object(items) => items
            .iter()
            .all(|(key, value)| key != "$u64" && is_wire_value(value)),
        _ => false,
    }
}

fn display_text(value: &UiValue) -> UiValue {
    match value {
        UiValue::Str(_) => value.clone(),
        UiValue::Bool(value) => value.to_string().into(),
        UiValue::I64(value) => value.to_string().into(),
        UiValue::F64(value) => value.to_string().into(),
        _ => "".into(),
    }
}
