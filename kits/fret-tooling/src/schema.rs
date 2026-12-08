use std::collections::{BTreeMap, BTreeSet};

use fret_data::{
    BlueprintEntry, BlueprintNode, PropExpr, SourceSpan, SymbolKind, UiBlueprint, UiValue,
    VisibleBinding,
    asset::{AssetUri, Visibility},
    blueprint::BlueprintManifest,
    patch::CustomTagSpec,
    schema::{
        BUILTIN_TAGS, GENERAL_PROPS, PATTERNED_PROPS, PartPlacement, PropSpec, PropType,
        canonical_property, property_aliases, selector_variants,
    },
};
use serde::Serialize;
use serde_json::{Value, json};

/// Versioned tag descriptors and authored declarations from one or more checked documents.
#[derive(Debug, Serialize)]
pub struct ProjectSchema {
    schema_version: u32,
    general_props: Vec<Value>,
    patterned_props: Vec<Value>,
    tags: Vec<Value>,
    expressions: Vec<Value>,
    semantic_tokens: &'static [&'static str],
    #[serde(serialize_with = "map_values")]
    externs: BTreeMap<String, Value>,
    #[serde(serialize_with = "map_values")]
    templates: BTreeMap<Declaration, Value>,
    #[serde(serialize_with = "map_values")]
    types: BTreeMap<Declaration, Value>,
    #[serde(
        serialize_with = "map_values",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    constants: BTreeMap<Declaration, Value>,
    #[serde(
        serialize_with = "map_values",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    functions: BTreeMap<Declaration, Value>,
    #[serde(
        serialize_with = "map_values",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    contexts: BTreeMap<Declaration, Value>,
    #[serde(serialize_with = "map_values")]
    themes: BTreeMap<Declaration, Value>,
    #[serde(serialize_with = "map_values")]
    keyframes: BTreeMap<Declaration, Value>,
    #[serde(serialize_with = "map_values")]
    tokens: BTreeMap<String, Token>,
    #[serde(serialize_with = "map_values")]
    styles: BTreeMap<Declaration, Value>,
    #[serde(serialize_with = "map_values")]
    actions: BTreeMap<String, Value>,
    #[serde(serialize_with = "map_values")]
    assets: BTreeMap<String, Value>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Declaration {
    name: String,
    namespace: String,
    theme: Option<String>,
    scope: Option<String>,
    source: Option<String>,
    offset: usize,
}

impl Declaration {
    fn key(
        name: &str,
        blueprint: &UiBlueprint,
        span: SourceSpan,
        theme: Option<&str>,
        scope: Option<&str>,
    ) -> Self {
        Self {
            name: name.to_owned(),
            namespace: blueprint.namespace(span.file_id).to_owned(),
            theme: theme.map(str::to_owned),
            scope: scope.map(str::to_owned),
            source: uri(blueprint, span).map(str::to_owned),
            offset: span.start,
        }
    }
}

#[derive(Debug, Serialize)]
struct Token {
    name: String,
    themes: BTreeSet<String>,
    #[serde(serialize_with = "map_values")]
    declarations: BTreeMap<Declaration, Value>,
}

fn map_values<K, V: Serialize, S: serde::Serializer>(
    map: &BTreeMap<K, V>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(map.values())
}

impl ProjectSchema {
    pub fn new(custom: &[CustomTagSpec]) -> Self {
        let general_props = GENERAL_PROPS
            .iter()
            .filter(|spec| {
                crate::catalog::general_descriptor_properties()
                    .iter()
                    .any(|p| p.key == spec.name)
            })
            .map(|spec| (spec.name, property("", *spec)))
            .collect::<BTreeMap<_, _>>()
            .into_values()
            .collect();
        let mut tags = BTreeMap::new();
        for (tag, descriptor) in custom
            .iter()
            .filter(|tag| !tag.tag.contains('-'))
            .map(|tag| (tag, crate::catalog::authoring_descriptor(tag)))
            .chain(BUILTIN_TAGS.iter().filter_map(|tag| {
                crate::catalog::builtin_authoring_descriptor(tag)
                    .map(|descriptor| (tag, descriptor))
            }))
        {
            tags.entry(descriptor.key.clone()).or_insert_with(|| {
                let specialized = GENERAL_PROPS.iter().copied().filter(|spec| {
                    canonical_property(tag.tag, spec.name) == spec.name
                        && property_aliases(tag.tag, spec.name).ne(property_aliases("", spec.name))
                });
                let builtins = BUILTIN_TAGS.iter().filter(|builtin| builtin.tag == tag.tag);
                let mut props: BTreeMap<_, _> = specialized
                    .chain(builtins.flat_map(|builtin| builtin.properties()))
                    .map(|spec| (spec.name, spec))
                    .collect();
                props.extend(tag.properties().map(|spec| (spec.name, spec)));
                let properties: Vec<_> = descriptor.properties.iter().filter_map(|author| {
                    if author.key == "arg" || author.key.starts_with("on-") { return None; }
                    if let Some(spec) = props.get(author.key.as_str()) {
                        return Some(property(tag.tag, *spec));
                    }
                    if GENERAL_PROPS.iter().any(|spec| spec.name == author.key) { return None; }
                    Some(json!({"name": author.key, "kind": author.kind.to_ascii_lowercase(), "enum_values": [], "aliases": author.aliases, "required": author.required}))
                }).collect();
                let parts: Vec<_> = tag
                    .parts()
                    .iter()
                    .map(|part| {
                        let (placement, parent) = match part.placement {
                            PartPlacement::Descendant => ("descendant", None),
                            PartPlacement::DescendantOf(parent) => ("descendant-of", Some(parent)),
                            PartPlacement::DirectChild => ("direct-child", None),
                            PartPlacement::DirectChildOrChildOf(parent) => {
                                ("direct-child-or-child-of", Some(parent))
                            }
                        };
                        json!({"name": part.name, "placement": placement, "parent_part": parent,
                        "min_count": part.min_count, "max_count": part.max_count,
                        "required_when": part.required_when, "paired_key": part.paired_key})
                    })
                    .collect();
                let ports: Vec<_> = tag
                    .ports()
                    .iter()
                    .map(|port| {
                        json!({"name": port.name, "kind": schema_name(port.kind),
                        "default_prop": port.default_prop, "request_action": port.request_action})
                    })
                    .collect();
                let projections: Vec<_> = tag
                    .projections()
                    .iter()
                    .map(|projection| {
                        let pseudo_states: Vec<_> = projection
                            .pseudo_states
                            .iter_names()
                            .map(|(name, _)| name.to_ascii_lowercase().replace('_', "-"))
                            .collect();
                        json!({"part": projection.part.map(|part| part.0),
                        "role": schema_name(projection.role), "pseudo_states": pseudo_states,
                        "state_attrs": projection.state_attrs})
                    })
                    .collect();
                let control = tag.control_metadata();
                let keyed_parts: Vec<_> = control.keyed_parts.iter().map(|part| part.0).collect();
                json!({"name": descriptor.key, "aliases": [], "properties": properties,
                    "parts": parts, "ports": ports, "projections": projections,
                    "focus_owner": control.focus_owner.map(|part| part.0),
                    "active_descendant_target": control.active_descendant_target.map(|part| part.0),
                    "keyed_parts": keyed_parts, "visual_outputs": control.visual_outputs,
                    "parked_input_keepalive": control.parked_input_keepalive})
            });
        }
        Self {
            schema_version: 1,
            general_props,
            patterned_props: PATTERNED_PROPS
                .iter()
                .filter(|spec| spec.name != "on-*")
                .map(|spec| property("", *spec))
                .collect(),
            tags: tags.into_values().collect(),
            expressions: crate::project_docs::expression_docs(),
            semantic_tokens: &crate::SEMANTIC_TOKENS,
            externs: BTreeMap::new(),
            templates: BTreeMap::new(),
            types: BTreeMap::new(),
            constants: BTreeMap::new(),
            functions: BTreeMap::new(),
            contexts: BTreeMap::new(),
            themes: BTreeMap::new(),
            keyframes: BTreeMap::new(),
            tokens: BTreeMap::new(),
            styles: BTreeMap::new(),
            actions: BTreeMap::new(),
            assets: BTreeMap::new(),
        }
    }

    /// Adds declarations from an already loaded and compiled document and one of its manifests.
    pub fn add(&mut self, blueprint: &UiBlueprint, manifest: &BlueprintManifest) {
        for node in &blueprint.declarations {
            if !matches!(node.tag.as_str(), "template" | "theme") {
                self.declaration(blueprint, node, None, None);
            }
        }
        self.add_exported_helpers(blueprint);
        for node in blueprint.declarations("extern") {
            let Some(name) = node.arg(0).and_then(BlueprintEntry::as_str) else {
                continue;
            };
            let Some(kind) = node.prop("@type").and_then(BlueprintEntry::as_str) else {
                continue;
            };
            let read = manifest
                .read_paths
                .iter()
                .any(|entry| !entry.instance_local && entry.name == name);
            let write = manifest
                .write_paths
                .iter()
                .any(|entry| !entry.instance_local && entry.name == name);
            if !read && !write {
                continue;
            }
            let read_only = node
                .prop("read-only")
                .is_some_and(|entry| matches!(entry.value, PropExpr::Literal(UiValue::Bool(true))));
            self.externs.entry(name.to_owned()).or_insert_with(|| {
                json!({"name": name, "kind": kind, "readable": true, "writable": !read_only,
                    "source_uri": uri(blueprint, node.span)})
            });
        }
        for entry in &manifest.actions {
            let name = entry.name.as_str();
            self.actions.entry(name.to_owned()).or_insert_with(|| {
                json!({
                    "name": name, "source_uri": uri(blueprint, entry.span),
                })
            });
        }
        for entry in &manifest.assets {
            let name = entry.name.as_str();
            self.asset(name);
        }
        for dep in &blueprint.dependencies {
            self.asset(dep.uri.as_str());
        }
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        let mut output = serde_json::to_string_pretty(self)?;
        output.push('\n');
        Ok(output)
    }

    pub(crate) fn tag(&self, query: &str) -> Option<&Value> {
        self.tags.iter().find(|value| {
            value["name"] == query
                || value["aliases"]
                    .as_array()
                    .is_some_and(|aliases| aliases.iter().any(|alias| alias == query))
        })
    }

    pub(crate) fn property(&self, query: &str) -> Option<&Value> {
        if let Some((tag, property)) = query.split_once('.')
            && let Some(tag) = self.tag(tag)
        {
            return tag["properties"]
                .as_array()?
                .iter()
                .find(|value| value["name"] == property)
                .or_else(|| self.property(property));
        }
        self.general_props
            .iter()
            .chain(&self.patterned_props)
            .find(|value| value["name"] == query)
    }

    pub(crate) fn extern_entries(&self) -> impl Iterator<Item = &Value> {
        self.externs.values()
    }

    pub(crate) fn authored(&self, query: &str) -> Vec<&Value> {
        self.templates
            .values()
            .chain(self.types.values())
            .chain(self.constants.values())
            .chain(self.functions.values())
            .chain(self.contexts.values())
            .chain(self.themes.values())
            .chain(self.keyframes.values())
            .chain(self.styles.values())
            .chain(self.actions.values())
            .filter(|value| {
                value["name"] == query
                    || value["selector"] == query
                    || value["name"]
                        .as_str()
                        .is_some_and(|name| name.rsplit("::").next() == Some(query))
            })
            .chain(
                self.tokens
                    .values()
                    .filter(|value| value.name == format!("${query}"))
                    .flat_map(|value| value.declarations.values()),
            )
            .collect()
    }

    fn asset(&mut self, name: &str) {
        self.assets
            .entry(name.to_owned())
            .or_insert_with(|| json!({"uri": name}));
    }

    fn add_exported_helpers(&mut self, blueprint: &UiBlueprint) {
        let package_reexports = blueprint
            .dependencies
            .iter()
            .flat_map(|source| &source.projection.imports)
            .any(|edge| edge.visibility == Visibility::Package);
        let nodes: BTreeMap<_, _> = blueprint
            .declarations
            .iter()
            .map(|node| ((node.span.file_id, node.span.start), node))
            .collect();
        for binding in blueprint.visible_bindings(0) {
            let span = binding.declaration;
            let Some(&node) = nodes.get(&(span.file_id, span.start)) else {
                continue;
            };
            let name = binding.spelling;
            let file = node.span.file_id;
            let declared = node.visibility();
            let visibility = if package_reexports && file != 0 && declared == Visibility::Public {
                binding_visibility(blueprint, binding, declared)
            } else {
                declared
            };
            if binding.kind == SymbolKind::Template {
                self.templates.insert(
                    Declaration::key(name, blueprint, span, None, None),
                    template_entry(
                        blueprint,
                        node,
                        name,
                        uri(blueprint, span),
                        blueprint.namespace(file),
                        visibility,
                    ),
                );
                for child in &node.children {
                    self.declaration(blueprint, child, None, Some(name));
                }
                continue;
            }
            if binding.kind == SymbolKind::Theme {
                for child in &node.children {
                    self.declaration(blueprint, child, Some(name), None);
                }
            }
            if visibility == Visibility::Private {
                continue;
            }
            let (group, mut entry) = match node.tag.as_str() {
                "@enum" | "@struct" | "@alias" => (&mut self.types, type_entry(blueprint, node)),
                "@const" => (&mut self.constants, type_entry(blueprint, node)),
                "@fn" => (&mut self.functions, type_entry(blueprint, node)),
                "@context" => (&mut self.contexts, type_entry(blueprint, node)),
                "theme" => (
                    &mut self.themes,
                    json!({
                        "color_scheme": node.prop("color-scheme").and_then(BlueprintEntry::as_str),
                        "high_contrast": node.prop("high-contrast").and_then(literal).and_then(UiValue::as_bool),
                    }),
                ),
                "keyframes" => (&mut self.keyframes, keyframes_entry(blueprint, node)),
                _ => continue,
            };
            entry["name"] = json!(name);
            entry["namespace"] = json!(blueprint.namespace(file));
            entry["source_uri"] = json!(uri(blueprint, node.span));
            entry["exported"] = json!(true);
            entry["visibility"] = json!(visibility_name(visibility));
            group.insert(
                Declaration::key(name, blueprint, node.span, None, None),
                entry,
            );
        }
    }

    fn declaration(
        &mut self,
        blueprint: &UiBlueprint,
        node: &BlueprintNode,
        theme: Option<&str>,
        scope: Option<&str>,
    ) {
        match node.tag.as_str() {
            "tokens" => {
                for child in &node.children {
                    self.token(blueprint, child, theme, scope);
                }
            }
            "style" => self.style(blueprint, node, theme, scope, None),
            "layer" if scope.is_none() => {
                let layer = node.arg(0).and_then(BlueprintEntry::as_str);
                for child in node.children.iter().filter(|child| child.tag == "style") {
                    self.style(blueprint, child, theme, scope, layer);
                }
            }
            "import" => {}
            _ if theme.is_some() && scope.is_none() => self.token(blueprint, node, theme, None),
            _ if scope.is_some() => {
                for child in &node.children {
                    self.declaration(blueprint, child, theme, scope);
                }
            }
            _ => {}
        }
    }

    fn style(
        &mut self,
        blueprint: &UiBlueprint,
        node: &BlueprintNode,
        theme: Option<&str>,
        scope: Option<&str>,
        layer: Option<&str>,
    ) {
        let Some(selector) = node.arg(0).and_then(BlueprintEntry::as_str) else {
            return;
        };
        let variants: Vec<_> = selector_variants(selector)
            .unwrap_or_default()
            .into_iter()
            .map(|(name, value)| json!({"name": name, "value": value}))
            .collect();
        let recipe: Vec<_> = node
            .children
            .iter()
            .map(|node| recipe(blueprint, node))
            .collect();
        let mut style = json!({
            "selector": selector, "source_uri": uri(blueprint, node.span), "exported": node.exported,
            "namespace": blueprint.namespace(node.span.file_id), "scope": scope, "theme": theme,
            "variants": variants, "recipe": recipe,
        });
        if let Some(layer) = layer {
            style["layer"] = json!(layer);
        }
        self.styles.insert(
            Declaration::key(selector, blueprint, node.span, theme, scope),
            style,
        );
    }

    fn token(
        &mut self,
        blueprint: &UiBlueprint,
        node: &BlueprintNode,
        theme: Option<&str>,
        scope: Option<&str>,
    ) {
        let raw_name = format!("${}", node.tag.trim_start_matches('$'));
        let name = blueprint.canonical_token(node.span.file_id, &raw_name);
        let token = self
            .tokens
            .entry(name.to_string())
            .or_insert_with(|| Token {
                name: name.to_string(),
                themes: BTreeSet::new(),
                declarations: BTreeMap::new(),
            });
        if let Some(theme) = theme {
            token.themes.insert(theme.to_owned());
        }
        let source = uri(blueprint, node.span);
        token.declarations.insert(
            Declaration::key(&name, blueprint, node.span, theme, scope),
            json!({"theme": theme, "source_uri": source, "scope": scope,
                "namespace": blueprint.namespace(node.span.file_id),
                "value": node.arg(0).map(|entry| entry_value(blueprint, entry))}),
        );
    }
}

fn visibility_name(visibility: Visibility) -> &'static str {
    match visibility {
        Visibility::Public => "public",
        Visibility::Package => "package",
        Visibility::Private => "private",
    }
}

fn binding_visibility(
    blueprint: &UiBlueprint,
    binding: VisibleBinding<'_>,
    declared: Visibility,
) -> Visibility {
    // VisibleBinding identifies the linked declaration. The import projections
    // retain each visibility cap, including those on selective re-exports.
    let mut projection = BindingVisibility {
        blueprint,
        binding,
        declared,
        visited: BTreeMap::new(),
    };
    projection.resolve(0, binding.spelling).unwrap_or(declared)
}

struct BindingVisibility<'a> {
    blueprint: &'a UiBlueprint,
    binding: VisibleBinding<'a>,
    declared: Visibility,
    visited: BTreeMap<(u32, &'a str), Option<Visibility>>,
}

impl<'a> BindingVisibility<'a> {
    fn resolve(&mut self, file: u32, name: &'a str) -> Option<Visibility> {
        if file == self.binding.declaration.file_id && name == self.binding.declaration_name {
            return Some(self.declared);
        }
        if let Some(&visibility) = self.visited.get(&(file, name)) {
            return visibility;
        }
        let source = self.blueprint.dependencies.get(file as usize)?;
        let mut imported = None;
        let mut exported = None;
        for edge in &source.projection.imports {
            if file != 0 && edge.visibility == Visibility::Private {
                continue;
            }
            let target = &self.blueprint.dependencies[edge.target as usize];
            if target.projection.activation != source.projection.activation {
                continue;
            }
            let target_name = if let Some(items) = &edge.selection {
                items
                    .iter()
                    .find(|item| item.alias.as_ref().unwrap_or(&item.name) == name)
                    .map(|item| item.name.as_str())
            } else if let Some(alias) = &edge.alias {
                name.strip_prefix(alias.as_str())
                    .and_then(|name| name.strip_prefix("::"))
            } else {
                Some(name)
            };
            let Some(visibility) = target_name.and_then(|name| self.resolve(edge.target, name))
            else {
                continue;
            };
            if visibility == Visibility::Private
                || visibility == Visibility::Package
                    && package_scope(&source.uri) != package_scope(&target.uri)
            {
                continue;
            }
            if edge.visibility == Visibility::Private {
                imported = imported.max(Some(visibility));
            } else {
                exported = exported.max(Some(visibility.min(edge.visibility)));
            }
        }
        let visibility = exported.or(imported);
        self.visited.insert((file, name), visibility);
        visibility
    }
}

fn package_scope(uri: &AssetUri) -> (Option<&str>, Option<&str>) {
    (
        uri.scheme(),
        uri.package_id()
            .or_else(|| uri.scheme_path()?.split('/').next()),
    )
}

fn literal(entry: &BlueprintEntry) -> Option<&UiValue> {
    match &entry.value {
        PropExpr::Literal(value) => Some(value),
        _ => None,
    }
}

fn type_entry(blueprint: &UiBlueprint, node: &BlueprintNode) -> Value {
    let members: Vec<_> = node
        .children
        .iter()
        .map(|member| {
            let mut entry = json!({
                "name": member.arg(0).and_then(BlueprintEntry::as_str),
                "type": member.prop("@type").and_then(BlueprintEntry::as_str),
                "default": member.prop("default").map(|entry| entry_value(blueprint, entry)),
            });
            if node.tag == "@enum" && !member.children.is_empty() {
                let fields: Vec<_> = member
                    .children
                    .iter()
                    .map(|field| {
                        json!({
                            "name": field.arg(0).and_then(BlueprintEntry::as_str),
                            "type": field.prop("@type").and_then(BlueprintEntry::as_str),
                        })
                    })
                    .collect();
                entry["fields"] = json!(fields);
            }
            entry
        })
        .collect();
    let mut entry = json!({"kind": node.tag.trim_start_matches('@'), "members": members});
    if let Some(ty) = node.prop("@type").and_then(BlueprintEntry::as_str) {
        entry["type"] = json!(ty);
    }
    if let Some(params) = node.prop("@type-params").and_then(BlueprintEntry::as_str) {
        entry["type_parameters"] = json!(
            params
                .trim_matches(['<', '>'])
                .split(',')
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
        );
    }
    entry
}

fn keyframes_entry(blueprint: &UiBlueprint, node: &BlueprintNode) -> Value {
    let frames: Vec<_> = node
        .children
        .iter()
        .map(|frame| {
            let properties: Vec<_> = frame
                .children
                .iter()
                .map(|node| recipe(blueprint, node))
                .collect();
            json!({
                "offset": frame.arg(0).and_then(literal).and_then(UiValue::as_f64),
                "recipe": properties,
            })
        })
        .collect();
    json!({"frames": frames})
}

fn schema_name(value: impl std::fmt::Debug) -> String {
    let name = format!("{value:?}");
    let mut result = String::with_capacity(name.len());
    for (index, ch) in name.chars().enumerate() {
        if index > 0 && ch.is_ascii_uppercase() {
            result.push('-');
        }
        result.push(ch.to_ascii_lowercase());
    }
    result
}

fn uri(blueprint: &UiBlueprint, span: SourceSpan) -> Option<&str> {
    blueprint
        .source_snapshot(span.file_id)?
        .uri()
        .map(|uri| uri.as_str())
}

fn property(tag: &str, spec: PropSpec) -> Value {
    let (kind, values) = property_type(spec.kind);
    let aliases = property_aliases(tag, spec.name).collect::<Vec<_>>();
    json!({"name": spec.name, "kind": kind, "enum_values": values, "aliases": aliases, "required": spec.required})
}

pub(crate) fn property_type(kind: PropType) -> (String, &'static [&'static str]) {
    match kind {
        PropType::Any => ("any".to_owned(), &[][..]),
        PropType::Bool => ("bool".to_owned(), &[][..]),
        PropType::Text => ("text".to_owned(), &[][..]),
        PropType::Color => ("color".to_owned(), &[][..]),
        PropType::Length => ("length".to_owned(), &[][..]),
        PropType::Scalar => ("scalar".to_owned(), &[][..]),
        PropType::Asset => ("asset".to_owned(), &[][..]),
        PropType::Value(kind) => (format!("{kind:?}").to_ascii_lowercase(), &[][..]),
        PropType::Enum(values) => ("enum".to_owned(), values),
    }
}

fn template_entry(
    blueprint: &UiBlueprint,
    node: &BlueprintNode,
    name: &str,
    source: Option<&str>,
    namespace: &str,
    visibility: Visibility,
) -> Value {
    let params: Vec<_> = node
        .children
        .iter()
        .filter(|child| child.tag == "param")
        .map(|param| {
            json!({
                "name": param.arg(0).and_then(BlueprintEntry::as_str),
                "type": param.prop("@type").and_then(BlueprintEntry::as_str),
                "default": param.arg(1).map(|entry| entry_value(blueprint, entry)),
            })
        })
        .collect();
    let mut slots = BTreeSet::new();
    collect_slots(&node.children, &mut slots);
    json!({
        "name": name, "source_uri": source, "namespace": namespace,
        "exported": node.exported, "visibility": visibility_name(visibility), "params": params, "slots": slots,
    })
}

fn collect_slots<'a>(nodes: &'a [BlueprintNode], slots: &mut BTreeSet<&'a str>) {
    for node in nodes {
        if let Some(name) = match node.tag.as_str() {
            "slot" => node.arg(0),
            "host_slot" => node.prop("key"),
            _ => None,
        }
        .and_then(BlueprintEntry::as_str)
        {
            slots.insert(name);
        }
        if node.tag == "use" {
            for child in &node.children {
                if child.tag == "slot" {
                    collect_slots(&child.children, slots);
                } else {
                    collect_slots(std::slice::from_ref(child), slots);
                }
            }
        } else {
            collect_slots(&node.children, slots);
        }
    }
}

fn recipe(blueprint: &UiBlueprint, node: &BlueprintNode) -> Value {
    let entries: Vec<_> = node
        .entries
        .iter()
        .map(|entry| {
            json!({
                "name": entry.name.as_deref(), "value": entry_value(blueprint, entry),
            })
        })
        .collect();
    let children: Vec<_> = node
        .children
        .iter()
        .map(|node| recipe(blueprint, node))
        .collect();
    json!({"property": node.tag.as_str(), "entries": entries, "children": children})
}

pub(crate) fn entry_value(blueprint: &UiBlueprint, entry: &BlueprintEntry) -> Value {
    let result = match &entry.value {
        PropExpr::Literal(value) => {
            let value = match value {
                UiValue::Null => Value::Null,
                UiValue::Bool(value) => json!(value),
                UiValue::Str(value) => json!(value.as_ref()),
                UiValue::I64(value) => json!(value),
                UiValue::U64(value) => json!(value),
                UiValue::F64(value) => json!(value),
                _ => json!(value),
            };
            ("literal", value)
        }
        PropExpr::Expression(value) => ("expression", json!(value.as_str())),
        PropExpr::WriteTarget(value) => ("binding", json!(value.as_str())),
        PropExpr::Token(value) => (
            "token",
            json!(blueprint.canonical_token(entry.span.file_id, value)),
        ),
        PropExpr::Asset(value) => ("asset", json!(value.as_str())),
    };
    json!({"kind": result.0, "value": result.1, "annotation": entry.annotation.as_deref()})
}

#[cfg(test)]
mod authoring_schema_tests {
    use super::*;

    #[test]
    fn schema_only_exposes_author_visible_tags_and_properties() {
        let schema = ProjectSchema::new(&crate::standard_tags());
        for name in ["scroll-view", "text-input", "text-area", "render-slot"] {
            assert!(schema.tag(name).is_none(), "{name}");
        }
        assert!(schema.tag("render_slot").is_some());
        for property in ["arg", "on-click", "on-*"] {
            assert!(schema.property(property).is_none(), "{property}");
            assert!(
                schema.property(&format!("button.{property}")).is_none(),
                "{property}"
            );
        }
    }
}
