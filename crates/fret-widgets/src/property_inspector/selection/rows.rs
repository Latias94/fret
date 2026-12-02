use std::{
    collections::{BTreeSet, HashMap},
    fmt::Write as _,
    sync::Arc,
};

use fret_core::{NodeId, PathId, UiTree, input::DropTarget};
use fret_data::{
    BlueprintError, BlueprintNode, DataStore, FieldKind, FieldMeta, PropExpr, UiBlueprint,
    UiReflect, UiSchema, UiValue as Value, parse_blueprint, patch::MountedBlueprint,
    reflect::map_entry_path,
};
use fret_render::Color;
use smol_str::{SmolStr, format_smolstr};

use crate::{
    asset::{ASSET_DRAG, AssetCatalog},
    property_inspector::{
        Field, InspectorError, display, drag_speed, field_label, is_color, label_control,
    },
};

pub(super) const LABEL_WIDTH: &str = "label_width";
pub(super) const DEFAULT_LABEL_WIDTH: f64 = 112.0;
pub(super) const COLOR_SWATCH_ACTION: &str = "color_swatch_action";
pub(super) const TEMPLATE: &str = "FretInspectorRows";
pub(super) const RESET: &str = "fret.inspector.reset";
pub(super) const KEYFRAME: &str = "fret.inspector.keyframe";
pub(super) const LABEL_MAX_PERCENT: u32 = 44;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Row {
    pub meta: FieldMeta,
    pub presence: bool,
    reason: SmolStr,
}

impl Row {
    pub fn key(&self) -> SmolStr {
        if self.presence {
            format_smolstr!("{}?", self.meta.path)
        } else {
            self.meta.path.clone()
        }
    }

    fn id(&self, epoch: u64) -> String {
        let prefix = if self.presence { 'p' } else { 'v' };
        let mut id = format!("{prefix}{epoch}_");
        for byte in self.meta.path.bytes() {
            let _ = write!(id, "{byte:02x}");
        }
        id
    }

    pub fn value(&self, object: &dyn UiReflect) -> Option<Value> {
        if self.presence {
            Some(Value::Bool(object.is_present(&self.meta.path)))
        } else {
            object.get_field(&self.meta.path)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CollectionKind {
    Optional,
    List,
}

pub(super) fn shared_schema(objects: &[&dyn UiReflect]) -> UiSchema {
    let mut schemas = objects.iter().map(|object| object.schema());
    let Some(mut shared) = schemas.next() else {
        return UiSchema {
            type_name: "Properties".into(),
            fields: Vec::new(),
        };
    };
    for schema in schemas {
        if schema == shared {
            continue;
        }
        shared.to_mut().fields.retain_mut(|field| {
            if let Some(other) = schema
                .fields
                .iter()
                .find(|other| other.path == field.path && other.kind == field.kind)
            {
                field.read_only |= other.read_only;
                true
            } else {
                false
            }
        });
    }
    shared.into_owned()
}

pub(super) fn selection_rows(
    schema: &UiSchema,
    objects: &[&dyn UiReflect],
) -> (Vec<Row>, HashMap<SmolStr, CollectionKind>) {
    let mut rows = SelectionRows {
        objects,
        fields: Vec::new(),
        collections: HashMap::new(),
    };
    for field in &schema.fields {
        rows.visit(field, "");
    }
    (rows.fields, rows.collections)
}

struct SelectionRows<'a> {
    objects: &'a [&'a dyn UiReflect],
    fields: Vec<Row>,
    collections: HashMap<SmolStr, CollectionKind>,
}

impl SelectionRows<'_> {
    fn visit(&mut self, field: &FieldMeta, inherited_reason: &str) {
        let reason = self
            .objects
            .iter()
            .find_map(|object| object.read_only_reason(&field.path));
        let mut field = field.clone();
        field.read_only |= reason.is_some();
        let reason = reason.as_deref().unwrap_or(inherited_reason);
        match &field.kind {
            FieldKind::Record(schema) => {
                for child in &schema.fields {
                    let mut child = child.clone();
                    child.path = format_smolstr!("{}.{}", field.path, child.path);
                    child.read_only |= field.read_only;
                    if child.category.is_none() {
                        child.category = field.category.clone();
                    }
                    self.visit(&child, reason);
                }
            }
            FieldKind::Optional(kind) => {
                self.collection(&field, CollectionKind::Optional);
                let mut toggle = field.clone();
                toggle.kind = FieldKind::Bool;
                toggle.label = format_smolstr!("{} present", field.label);
                self.fields.push(Row {
                    meta: toggle,
                    presence: true,
                    reason: reason.into(),
                });
                if self
                    .objects
                    .iter()
                    .all(|object| object.is_present(&field.path))
                {
                    self.child(
                        &field,
                        kind,
                        field.path.clone(),
                        field.label.clone(),
                        reason,
                    );
                }
            }
            FieldKind::List(kind) => {
                self.collection(&field, CollectionKind::List);
                let len = self
                    .objects
                    .iter()
                    .map(|object| object.list_len(&field.path).unwrap_or_default())
                    .min()
                    .unwrap_or_default();
                for index in 0..len {
                    self.child(
                        &field,
                        kind,
                        format_smolstr!("{}[{index}]", field.path),
                        format_smolstr!("{} [{index}]", field.label),
                        reason,
                    );
                }
            }
            FieldKind::Map { value, .. } => {
                let mut keys = self.objects.iter().map(|object| {
                    object
                        .map_keys(&field.path)
                        .unwrap_or_default()
                        .into_iter()
                        .collect::<BTreeSet<_>>()
                });
                let mut common = keys.next().unwrap_or_default();
                for keys in keys {
                    common.retain(|key| keys.contains(key));
                }
                for key in common {
                    self.child(
                        &field,
                        value,
                        map_entry_path(&field.path, &key),
                        format_smolstr!("{} [{key}]", field.label),
                        reason,
                    );
                }
            }
            _ => self.fields.push(Row {
                meta: field,
                presence: false,
                reason: reason.into(),
            }),
        }
    }

    fn collection(&mut self, field: &FieldMeta, kind: CollectionKind) {
        if !field.read_only {
            self.collections.insert(field.path.clone(), kind);
        }
    }

    fn child(
        &mut self,
        field: &FieldMeta,
        kind: &FieldKind,
        path: SmolStr,
        label: SmolStr,
        reason: &str,
    ) {
        let mut child = field.clone();
        child.kind = kind.clone();
        child.path = path;
        child.label = label;
        self.visit(&child, reason);
    }
}

#[derive(Debug)]
pub(super) struct RowPaths {
    mixed: PathId,
    overridden: PathId,
    keyframed: PathId,
    keyframe_action: PathId,
    caption: Option<PathId>,
    pub asset: Option<AssetRow>,
}

#[derive(Debug)]
pub(super) struct AssetRow {
    pub panel: NodeId,
    pub search: NodeId,
    pub results: NodeId,
    pub clear: NodeId,
    pub open: PathId,
    pub query: PathId,
    pub rows: PathId,
}

impl AssetRow {
    pub fn controls(&self) -> [NodeId; 4] {
        [self.panel, self.search, self.results, self.clear]
    }

    pub fn is_open(&self, store: &DataStore) -> bool {
        store.get(self.open) == Some(&Value::Bool(true))
    }

    pub fn close(&self, store: &mut DataStore) {
        let _ = store.set(self.open, Value::Bool(false));
        let _ = store.set(self.rows, Value::Null);
    }
}

impl RowPaths {
    pub fn publish_asset_caption(
        &self,
        store: &mut DataStore,
        catalog: &AssetCatalog,
        field: &Field,
    ) {
        if matches!(field.meta.kind, FieldKind::Asset { .. })
            && let Some(caption) = self.caption
            && let Some(reference) = store.get(field.path).and_then(Value::as_str)
            && let Some(asset) = catalog.by_reference(reference)
        {
            let _ = store.set(caption, asset.name.as_str().into());
        }
    }

    pub fn publish(
        &self,
        store: &mut DataStore,
        row: &Row,
        objects: &[&dyn UiReflect],
        value: &Value,
        mixed: bool,
    ) {
        let path = row.meta.path.as_str();
        let mut override_supported = !row.presence && !objects.is_empty();
        let mut keyframe_supported = override_supported;
        let mut overridden = false;
        let mut keyframed = keyframe_supported;
        if !row.presence {
            for object in objects {
                let local = object.field_override(path);
                let keyframe = object.field_keyframe(path);
                override_supported &= local.is_some();
                keyframe_supported &= keyframe.is_some();
                overridden |= local.is_some_and(|value| value.is_some());
                keyframed &= keyframe.is_some_and(|value| value.is_some());
            }
        }
        let _ = store.set(self.mixed, Value::Bool(mixed));
        let _ = store.set(
            self.overridden,
            Value::Bool(override_supported && overridden),
        );
        let _ = store.set(self.keyframed, Value::Bool(keyframed));
        let _ = store.set(
            self.keyframe_action,
            if keyframe_supported {
                KEYFRAME.into()
            } else {
                Value::Null
            },
        );
        if let Some(caption) = self.caption {
            let text = if matches!(row.meta.kind, FieldKind::Asset { .. })
                && !row.meta.read_only
                && !mixed
            {
                value.as_str().unwrap_or_default().into()
            } else {
                display(value)
            };
            let _ = store.set(caption, text.as_str().into());
        }
    }
}

pub(super) fn row_parts(
    tree: &mut UiTree,
    store: &DataStore,
    mount: &MountedBlueprint,
    rows: &[Row],
    epoch: u64,
) -> Result<Vec<(NodeId, Field, RowPaths)>, InspectorError> {
    let mut nodes = HashMap::new();
    let mut numbers = HashMap::new();
    let mut pending = vec![mount.root()];
    while let Some(node) = pending.pop() {
        pending.extend_from_slice(tree.children(node));
        if let Some(key) = tree.key(node) {
            nodes.entry(SmolStr::new(key)).or_insert(node);
        }
        if mount.tag(node) == Some("drag_number")
            && let Some(binding) = mount.write_binding(node, "value")
        {
            numbers.insert(binding.path, node);
        }
    }
    rows.iter()
        .map(|row| {
            let id = row.id(epoch);
            let get = |key: &str| nodes.get(key).copied().ok_or(InspectorError::Skin);
            let wrapper = get(&format!("row-{id}"))?;
            let skin = find_part(tree, mount, wrapper, "property").ok_or(InspectorError::Skin)?;
            let label = find_part(tree, mount, skin, "label-column")
                .or_else(|| find_part(tree, mount, skin, "label"))
                .ok_or(InspectorError::Skin)?;
            let control = find_part(tree, mount, skin, "control").ok_or(InspectorError::Skin)?;
            let path = |prop: &str| local_path(mount, store, &format!("{prop}_{id}"));
            let field_path = path("field")?;
            let channels = if row.meta.read_only {
                &[]
            } else {
                row.meta.kind.channels()
            };
            let editor_count = channels.len().max(1);
            let asset = !row.meta.read_only && matches!(row.meta.kind, FieldKind::Asset { .. });
            let mut editors = Vec::with_capacity(editor_count);
            let mut axis_paths = Vec::with_capacity(channels.len());
            let mut picker = None;
            for axis in 0..editor_count {
                let editor_path = if channels.is_empty() {
                    field_path
                } else {
                    let axis_path = local_path(mount, store, &format!("field_{id}_{axis}"))?;
                    axis_paths.push(axis_path);
                    axis_path
                };
                let node = if let Some(&number) = numbers.get(&editor_path) {
                    find_part(tree, mount, number, "input").unwrap_or(number)
                } else {
                    get(&format!("editor-{id}-{axis}"))?
                };
                let editor = if asset {
                    if let Some(panel) = find_part(tree, mount, node, "panel") {
                        let part =
                            |name| find_part(tree, mount, panel, name).ok_or(InspectorError::Skin);
                        picker = Some(AssetRow {
                            panel,
                            search: part("search")?,
                            results: part("results")?,
                            clear: part("clear")?,
                            open: path("asset_open")?,
                            query: path("asset_query")?,
                            rows: path("asset_rows")?,
                        });
                    }
                    let editor =
                        find_part(tree, mount, node, "picker").ok_or(InspectorError::Skin)?;
                    tree.set_drop_target(editor, Some(DropTarget::new(ASSET_DRAG)));
                    editor
                } else {
                    node
                };
                if !std::iter::successors(Some(editor), |&node| tree.parent(node))
                    .any(|node| node == control)
                {
                    return Err(InspectorError::Skin);
                }
                if row.reason.is_empty() {
                    label_control(tree, editor, label, row.meta.tooltip.as_ref())?;
                }
                editors.push(editor);
            }
            label_control(tree, skin, label, row.meta.tooltip.as_ref())?;
            let field = Field {
                path: field_path,
                meta: row.meta.clone(),
                editors,
                axis_paths,
                swatch: None,
                edit: None,
                published: Vec::new(),
            };
            let paths = RowPaths {
                mixed: path("mixed")?,
                overridden: path("overridden")?,
                keyframed: path("keyframed")?,
                keyframe_action: path("keyframe_action")?,
                caption: (row.meta.read_only || asset)
                    .then(|| path("caption"))
                    .transpose()?,
                asset: picker,
            };
            Ok((skin, field, paths))
        })
        .collect()
}

pub(super) fn local_path(
    mount: &MountedBlueprint,
    store: &DataStore,
    name: &str,
) -> Result<PathId, InspectorError> {
    store
        .find_path(&mount.namespace().qualify(name))
        .filter(|&path| store.origin(path) == Some(fret_data::PathOrigin::Local))
        .ok_or(InspectorError::Skin)
}

fn find_part(tree: &UiTree, mount: &MountedBlueprint, node: NodeId, part: &str) -> Option<NodeId> {
    tree.children(node).iter().copied().find_map(|child| {
        if mount.part(child) == Some(part) {
            Some(child)
        } else {
            find_part(tree, mount, child, part)
        }
    })
}

pub(super) fn selection_source(
    skin: &UiBlueprint,
    rows: &[Row],
    epoch: u64,
) -> Result<UiBlueprint, BlueprintError> {
    let has_template = |name| {
        skin.declarations
            .iter()
            .any(|declaration| skin.template_owner(declaration).as_deref() == Some(name))
    };
    let mut source = Source {
        asset_picker: has_template("AssetPickerPopover"),
        scrub_number: has_template("ScrubNumber"),
        vec3_row: has_template("Vec3Row"),
        ..Default::default()
    };
    if rows.iter().any(|row| is_color(&row.meta.kind)) {
        let transparent = source.literal(Value::Color(Color::TRANSPARENT));
        let _ = writeln!(source.code, "state empty_swatch {transparent}");
    }
    for row in rows {
        let id = row.id(epoch);
        let _ = writeln!(
            source.code,
            "state field_{id} #null\nstate mixed_{id} #false\nstate overridden_{id} #false\nstate keyframed_{id} #false\nstate keyframe_action_{id} #null"
        );
        if row.meta.read_only || matches!(row.meta.kind, FieldKind::Asset { .. }) {
            let _ = writeln!(source.code, "state caption_{id} \"\"");
        }
        if source.asset_picker
            && !row.meta.read_only
            && matches!(row.meta.kind, FieldKind::Asset { .. })
        {
            let _ = writeln!(
                source.code,
                "state asset_open_{id} #false\nstate asset_query_{id} \"\"\nstate asset_rows_{id} #null"
            );
        }
        for axis in 0..row.meta.kind.channels().len() {
            let _ = writeln!(source.code, "state field_{id}_{axis} #null");
        }
    }
    let _ = writeln!(
        source.code,
        "state {LABEL_WIDTH} {DEFAULT_LABEL_WIDTH:.1}\nstate {COLOR_SWATCH_ACTION} #null\ntemplate {TEMPLATE} {{"
    );
    let _ = writeln!(
        source.code,
        r#"
        box width="100%" min-width=0 flex-direction=column {{
            box id=divider-track class=studio-inspector-columns {{
                text "PROPERTY" id=inspector-label-heading class=studio-inspector-heading width="{{label_width}}" max-width="{LABEL_MAX_PERCENT}%" flex-shrink=0
                box id=inspector-divider class=studio-inspector-divider
                text "VALUE" class=studio-inspector-heading width=0 flex-grow=1
            }}
        "#
    );
    let mut groups = Vec::<(&SmolStr, Vec<&Row>)>::new();
    for row in rows {
        if let Some(category) = &row.meta.category {
            if let Some((_, rows)) = groups.iter_mut().find(|(name, _)| *name == category) {
                rows.push(row);
            } else {
                groups.push((category, vec![row]));
            }
        } else {
            source.row(row, epoch);
        }
    }
    for (index, (category, rows)) in groups.into_iter().enumerate() {
        let category = source.literal(category.as_str().into());
        let _ = writeln!(
            source.code,
            "use PropertyGroup id=group-{index} label={category} {{"
        );
        for row in rows {
            source.row(row, epoch);
        }
        source.code.push_str("}\n");
    }
    source.code.push_str("}\n}\n");
    let mut generated = parse_blueprint(&source.code)?;
    for declaration in &mut generated.declarations {
        source.replace_literals(declaration);
    }
    let mut combined = skin.clone();
    combined.declarations.extend(generated.declarations);
    Ok(combined)
}

#[derive(Default)]
struct Source {
    code: String,
    literals: Vec<Value>,
    asset_picker: bool,
    scrub_number: bool,
    vec3_row: bool,
}

impl Source {
    // Public model strings stay literal even when they contain braces or KDL syntax.
    fn literal(&mut self, value: Value) -> String {
        let index = self.literals.len();
        self.literals.push(value);
        format!("\"inspector-literal-{index}\"")
    }

    fn replace_literals(&self, node: &mut BlueprintNode) {
        for entry in Arc::make_mut(&mut node.entries) {
            if let PropExpr::Literal(value) = &mut entry.value
                && let Some(index) = value
                    .as_str()
                    .and_then(|text| text.strip_prefix("inspector-literal-"))
                    .and_then(|index| index.parse::<usize>().ok())
            {
                *value = self.literals[index].clone();
            }
        }
        for child in &mut node.children {
            self.replace_literals(child);
        }
    }

    fn row(&mut self, row: &Row, epoch: u64) {
        let id = row.id(epoch);
        let label = self.literal(field_label(&row.meta).as_str().into());
        let reason = self.literal(row.reason.as_str().into());
        let read_only = row.meta.read_only;
        if self.vec3_row
            && !read_only
            && let FieldKind::Vec3 { drag_speed } = row.meta.kind
        {
            let speed = self.literal(Value::F64(f64::from(drag_speed)));
            let precision = row.meta.precision.unwrap_or(2);
            let step = self.literal(row.meta.step.map_or(Value::Null, Value::F64));
            let _ = writeln!(
                self.code,
                r#"
            box id=row-{id} width="100%" min-width=0 {{
                use Vec3Row id=skin-{id} label={label} label_width="{{label_width}}" label_max_width="{LABEL_MAX_PERCENT}%" reason={reason} \
                    mixed="{{mixed_{id}}}" overridden="{{overridden_{id}}}" keyframed="{{keyframed_{id}}}" \
                    on_reset="{RESET}" on_keyframe="{{keyframe_action_{id}}}" drag_speed={speed} precision={precision} step={step} \
                    x="{{field_{id}_0}}" y="{{field_{id}_1}}" z="{{field_{id}_2}}"
            }}"#
            );
            return;
        }
        let reflow = !read_only && !row.meta.kind.channels().is_empty();
        let _ = writeln!(
            self.code,
            r#"
            box id=row-{id} width="100%" min-width=0 {{
                use PropertyRow id=skin-{id} label={label} label_width="{{label_width}}" label_max_width="{LABEL_MAX_PERCENT}%" \
                    read_only=#{read_only} reason={reason} reflow=#{reflow} \
                    mixed="{{mixed_{id}}}" overridden="{{overridden_{id}}}" keyframed="{{keyframed_{id}}}" \
                    on_reset="{RESET}" on_keyframe="{{keyframe_action_{id}}}" {{
                    slot control {{
                        box class=studio-inspector-editors class:reflow=#{reflow} width="100%" min-width=0 align-items=center gap=4 {{
        "#
        );
        if is_color(&row.meta.kind) {
            let appearance = format!(
                r#"id=color-swatch class=studio-inspector-swatch bg="{{field_{id} == null ? empty_swatch : field_{id}}}""#
            );
            if read_only {
                let _ = writeln!(self.code, "box {appearance}");
            } else {
                let path = self.literal(row.meta.path.as_str().into());
                let name = self.literal(format_smolstr!("Edit {}", field_label(&row.meta)).into());
                let _ = writeln!(
                    self.code,
                    r#"button {appearance} aria-label={name} disabled="{{{COLOR_SWATCH_ACTION} == null}}" \
                        on-click="{{{COLOR_SWATCH_ACTION}}}" arg={path}"#
                );
            }
        }
        self.editors(row, &id);
        self.code.push_str("}\n}\n}\n}\n");
    }

    fn editors(&mut self, row: &Row, id: &str) {
        const A11Y: &str = r#"labelled-by="{label_ref}" described-by="{reason_ref}""#;
        const FULL_WIDTH: &str = r#"width="100%" min-width=0 flex-grow=1"#;
        let meta = &row.meta;
        let key = format!("editor-{id}-0");
        let value = format!("{{field_{id}}}");
        if meta.read_only {
            let _ = writeln!(
                self.code,
                "text id={key} class=studio-property-readonly {A11Y} read-only=#true selectable=#true focusable=#true value=\"{{caption_{id}}}\""
            );
            return;
        }
        match &meta.kind {
            FieldKind::Bool => {
                let _ = writeln!(
                    self.code,
                    r#"
                    toggle id={key} class=studio-inspector-checkbox {A11Y} bind:checked="{value}" {{
                        if "{{$self.checked != false}}" {{
                            icon id=check class=studio-inspector-check stroke-width=2 \
                                path="{{$self.checked == true ? 'm5 12 4 4L19 6' : 'M5 12h14'}}"
                        }}
                    }}"#
                );
            }
            FieldKind::String => {
                let _ = writeln!(
                    self.code,
                    "text_input id={key} class=studio-inspector-input {A11Y} bind:value=\"{value}\" commit=blur {FULL_WIDTH}"
                );
            }
            FieldKind::Asset { .. } => {
                let label = self.literal(field_label(meta).as_str().into());
                let path = self.literal(meta.path.as_str().into());
                let _ = writeln!(self.code, "box id={key} {FULL_WIDTH} {{");
                if self.asset_picker {
                    let _ = writeln!(
                        self.code,
                        r#"use AssetPickerPopover label={label} open="{{asset_open_{id}}}" query="{{asset_query_{id}}}" rows="{{asset_rows_{id}}}" can_clear="{{caption_{id} != '' || mixed_{id}}}" {{
                            slot trigger {{"#
                    );
                }
                let _ = writeln!(
                    self.code,
                    r#"use AssetReferenceField label={label} reference="{{caption_{id}}}" label_ref="{{label_ref}}" reason_ref="{{reason_ref}}" action_arg={path}"#
                );
                if self.asset_picker {
                    self.code.push_str("}\n}\n");
                }
                self.code.push_str("}\n");
            }
            FieldKind::Enum(options) => {
                let _ = writeln!(
                    self.code,
                    r#"dropdown id={key} class="studio-inspector-input studio-inspector-select" {A11Y} bind:value="{value}" {FULL_WIDTH} {{
                    text part=label class=studio-inspector-choice value="{value}" pointer-filter=ignore-tree
                    icon "M6 9l6 6 6-6" class=studio-inspector-chevron stroke-width=2
                    box part=popup class=studio-inspector-options {{"#
                );
                for (index, option) in options.iter().enumerate() {
                    let option = self.literal(option.as_str().into());
                    let _ = writeln!(
                        self.code,
                        "text id=option-{index} part=option class=studio-inspector-option value={option} aria-label={option}"
                    );
                }
                self.code.push_str("}\n}\n");
            }
            FieldKind::Int { min, max } => {
                self.number(
                    &key,
                    &value,
                    meta,
                    min.map(Value::I64),
                    max.map(Value::I64),
                    None,
                );
            }
            FieldKind::Float { min, max, .. } => {
                self.number(
                    &key,
                    &value,
                    meta,
                    min.map(Value::F64),
                    max.map(Value::F64),
                    None,
                );
            }
            kind if !kind.channels().is_empty() => {
                let color = is_color(kind);
                for (axis, channel) in kind.channels().iter().enumerate() {
                    self.number(
                        &format!("editor-{id}-{axis}"),
                        &format!("{{field_{id}_{axis}}}"),
                        meta,
                        color.then_some(Value::F64(0.0)),
                        color.then_some(Value::F64(1.0)),
                        Some(channel.label),
                    );
                }
            }
            _ => {
                let _ = writeln!(
                    self.code,
                    "text id={key} class=studio-property-readonly {A11Y} value=\"{value}\""
                );
            }
        }
    }

    fn number(
        &mut self,
        id: &str,
        value: &str,
        meta: &FieldMeta,
        min: Option<Value>,
        max: Option<Value>,
        channel: Option<&str>,
    ) {
        let integer = matches!(meta.kind, FieldKind::Int { .. });
        let precision = meta.precision.unwrap_or(if integer { 0 } else { 2 });
        let speed = match meta.kind {
            FieldKind::Float { drag_speed, .. } => drag_speed,
            _ => drag_speed(&meta.kind).unwrap_or(1.0),
        };
        let color = is_color(&meta.kind);
        let bounded = min.is_some() && max.is_some();
        let width = match channel {
            None => "\"100%\"",
            Some(_) if color => "38",
            Some(_) => "50",
        };
        let cap = if color {
            ""
        } else {
            channel.unwrap_or_default()
        };
        let tint = match channel {
            Some("X" | "R") => "$axis.x",
            Some("Y" | "G") => "$axis.y",
            Some("Z" | "B") => "$axis.z",
            _ => "$text.muted",
        };
        let accessible_name = self.literal(
            channel
                .map_or_else(
                    || field_label(meta),
                    |channel| format_smolstr!("{} {channel}", field_label(meta)),
                )
                .into(),
        );
        let speed_prop = if self.scrub_number {
            "drag_speed"
        } else {
            "drag-speed"
        };
        let props = self.number_props(meta, speed_prop, speed, min, max);
        if self.scrub_number {
            let axis = cap.to_ascii_lowercase();
            let indicator = if color { tint } else { "#null" };
            let _ = writeln!(
                self.code,
                r#"use ScrubNumber id=number-{id} target="{value}" width={width} min-width=0 flex-grow=1 \
                    label="{cap}" axis="{axis}" indicator={indicator} compact=#true feedback=#false \
                    accessible_name={accessible_name} label_ref="{{label_ref}}" reason_ref="{{reason_ref}}" \
                    integer=#{integer} precision={precision} {props}"#
            );
            return;
        }
        let grow = u8::from(channel.is_none());
        let _ = writeln!(
            self.code,
            r#"
            drag_number id=number-{id} class=studio-inspector-number bind:value="{value}" \
                width={width} min-width=0 max-width="100%" flex-grow={grow} focusable=#false hide-scrub-cursor=#true integer=#{integer} precision={precision} {props} {{"#
        );
        if bounded {
            self.code
                .push_str("box part=fill class=studio-inspector-number-fill\n");
        }
        if color {
            let _ = writeln!(
                self.code,
                "box class=studio-inspector-channel-indicator bg={tint}"
            );
        } else if !cap.is_empty() {
            let _ = writeln!(
                self.code,
                r#"text "{cap}" part=handle class=studio-inspector-number-cap color={tint}"#
            );
        }
        let _ = writeln!(
            self.code,
            r#"text id={id} part=input class=studio-inspector-number-input aria-label={accessible_name} \
                labelled-by="{{label_ref}}" described-by="{{reason_ref}}"
            }}"#
        );
    }

    fn number_props(
        &mut self,
        meta: &FieldMeta,
        speed_prop: &str,
        speed: f32,
        min: Option<Value>,
        max: Option<Value>,
    ) -> String {
        let mut props = String::new();
        let properties = [
            (
                speed_prop,
                speed.is_finite().then_some(Value::F64(speed.into())),
            ),
            ("min", min),
            ("max", max),
            ("unit", meta.unit.as_ref().map(|unit| unit.as_str().into())),
            ("step", meta.step.map(Value::F64)),
        ];
        for (name, value) in properties {
            if let Some(value) =
                value.filter(|value| !matches!(value, Value::F64(value) if !value.is_finite()))
            {
                let _ = write!(props, " {name}={}", self.literal(value));
            }
        }
        props
    }
}
