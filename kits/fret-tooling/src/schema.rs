use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use fret_compiler::{CompileOptions, ComponentContract, ComponentContracts, MemoryPackageFs};
use fret_data::{
    BlueprintError, UiBlueprint,
    asset::Visibility,
    blueprint::BlueprintManifest,
    patch::CustomTagSpec,
    schema::{DescriptorCatalog, PropertyDescriptor, TagDescriptor},
};
use fret_syntax::{
    SyntaxKind as K, SyntaxNode,
    ast::{self, AstNode},
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    catalog,
    project::ProjectCompilation,
    project_docs::{
        SourceBinding, SourceModules, component_slots, expression_docs, host_name, key_text, name,
        parse_module, token_fields, visibility,
    },
};

/// Versioned tag descriptors and authored declarations from one or more checked documents.
#[derive(Debug, Serialize)]
pub struct ProjectSchema {
    schema_version: u32,
    #[serde(serialize_with = "serialize_properties")]
    general_props: &'static [PropertyDescriptor],
    patterned_props: &'static [Value],
    #[serde(serialize_with = "serialize_tags")]
    tags: Vec<TagDescriptor>,
    expressions: Vec<Value>,
    semantic_tokens: &'static [&'static str],
    #[serde(serialize_with = "map_values")]
    externs: BTreeMap<String, Value>,
    #[serde(serialize_with = "map_values")]
    components: Declarations,
    #[serde(serialize_with = "map_values")]
    types: Declarations,
    #[serde(
        serialize_with = "map_values",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    constants: Declarations,
    #[serde(
        serialize_with = "map_values",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    functions: Declarations,
    #[serde(
        serialize_with = "map_values",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    contexts: Declarations,
    #[serde(serialize_with = "map_values")]
    themes: Declarations,
    #[serde(serialize_with = "map_values")]
    keyframes: Declarations,
    #[serde(serialize_with = "map_values")]
    token_schemas: Declarations,
    #[serde(serialize_with = "map_values")]
    tokens: BTreeMap<String, Token>,
    #[serde(serialize_with = "map_values")]
    skins: Declarations,
    #[serde(serialize_with = "map_values")]
    actions: BTreeMap<String, Value>,
    #[serde(serialize_with = "map_values")]
    assets: BTreeMap<String, Value>,
}

type Declarations = BTreeMap<(String, Option<String>, u32), Value>;

#[derive(Debug, Default, Serialize)]
struct Token {
    name: String,
    themes: BTreeSet<String>,
    #[serde(serialize_with = "map_values")]
    declarations: Declarations,
}

fn map_values<K, V: Serialize, S: serde::Serializer>(
    map: &BTreeMap<K, V>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(map.values())
}

fn property_json(property: &PropertyDescriptor, tag: Option<&TagDescriptor>) -> Value {
    let mut entry = json!(property);
    entry["name"] = json!(property.key);
    entry["kind"] = json!(property.kind);
    entry["aliases"] = json!(property.aliases);
    entry["required"] = json!(property.required);
    let variants: Vec<_> = tag
        .into_iter()
        .flat_map(|tag| &tag.variants)
        .filter(|variant| variant.id == property.kind)
        .flat_map(|variant| &variant.cases)
        .map(|case| &case.name)
        .collect();
    entry["enum_values"] = json!(variants);
    entry
}

fn serialize_properties<S: serde::Serializer>(
    properties: &[PropertyDescriptor],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(
        properties
            .iter()
            .map(|property| property_json(property, None)),
    )
}

fn serialize_tags<S: serde::Serializer>(
    tags: &[TagDescriptor],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(tags.iter().map(|tag| {
        let mut entry = json!(tag);
        entry["name"] = json!(tag.key);
        entry["digest"] = json!(tag.digest());
        entry["properties"] = Value::Array(
            tag.properties
                .iter()
                .map(|property| property_json(property, Some(tag)))
                .collect(),
        );
        entry
    }))
}

impl ProjectSchema {
    pub fn new(custom: &[CustomTagSpec]) -> Self {
        let mut tags = crate::standard_descriptor_catalog();
        for spec in custom {
            let descriptor = catalog::authoring_descriptor(spec);
            if tags.get(&descriptor.package, &descriptor.key).is_none() {
                let _ = tags.register(descriptor);
            }
        }
        Self::with_catalog(custom, &tags)
    }

    /// Describes the authoring catalog supplied to project checking. The catalog owns tag contracts.
    pub fn with_catalog(_tags: &[CustomTagSpec], catalog: &DescriptorCatalog) -> Self {
        Self {
            schema_version: 1,
            general_props: crate::catalog::general_descriptor_properties(),
            patterned_props: &[],
            tags: catalog.iter().cloned().collect(),
            expressions: expression_docs(),
            semantic_tokens: &crate::SEMANTIC_TOKENS,
            externs: BTreeMap::new(),
            components: BTreeMap::new(),
            types: BTreeMap::new(),
            constants: BTreeMap::new(),
            functions: BTreeMap::new(),
            contexts: BTreeMap::new(),
            themes: BTreeMap::new(),
            keyframes: BTreeMap::new(),
            token_schemas: BTreeMap::new(),
            tokens: BTreeMap::new(),
            skins: BTreeMap::new(),
            actions: BTreeMap::new(),
            assets: BTreeMap::new(),
        }
    }

    /// Adds authored contracts visible from the loaded root and host capabilities in the manifest.
    pub fn add(&mut self, blueprint: &UiBlueprint, manifest: &BlueprintManifest) {
        let modules = SourceModules::new(blueprint);
        let paths: BTreeMap<_, _> = modules
            .files()
            .map(|file| {
                let relative = modules.uri(file).map_or("blueprint.fret", |uri| {
                    uri.scheme_path()
                        .map(|path| path.split_once('/').map_or(path, |(_, relative)| relative))
                        .unwrap_or_else(|| uri.rel_path())
                });
                (file, format!("src/{}", relative.trim_start_matches('/')))
            })
            .collect();
        let contracts = paths
            .get(&modules.root())
            .map_or_else(ComponentContracts::new, |entry| {
                document_contracts(
                    entry,
                    paths.iter().filter_map(|(&file, path)| {
                        Some((path.as_str(), blueprint.source_snapshot(file)?.bytes()))
                    }),
                )
            });
        self.add_modules(&modules, manifest, |file, start| {
            contracts.get(paths.get(&file)?)?.get(&start)
        });
    }

    /// Adds compiler-checked package declarations. An App's manifest limits host capabilities
    /// to those reachable from the requested entries.
    pub fn add_project(
        &mut self,
        project: &ProjectCompilation,
        manifest: Option<&BlueprintManifest>,
    ) -> Result<(), BlueprintError> {
        let modules = SourceModules::for_project(project);
        let paths: BTreeMap<_, _> = project
            .checked_sources()
            .map(|(file, path, _)| (file, path))
            .collect();
        let contract = |file, start| {
            project
                .component_contracts
                .get(*paths.get(&file)?)?
                .get(&start)
        };
        if let Some(manifest) = manifest {
            self.add_modules(&modules, manifest, contract);
        } else {
            let facades: BTreeSet<_> = project.facade_paths().collect();
            for (file, path, source) in project.checked_sources() {
                let parsed;
                let module = if let Some(module) = modules.module(file) {
                    module
                } else {
                    parsed = parse_module(source.text())?;
                    &parsed
                };
                self.add_source_module(
                    &project.schema_source_uri(path, source),
                    module,
                    project.component_contracts.get(path),
                );
                if facades.contains(Path::new(path)) {
                    self.add_bindings(&modules, modules.public_exports(file).collect(), contract);
                }
            }
        }
        for uri in project.schema_asset_uris() {
            self.asset(&uri);
        }
        Ok(())
    }

    fn add_bindings<'a>(
        &mut self,
        modules: &SourceModules,
        visible: Vec<(&str, &SourceBinding)>,
        contract: impl Fn(u32, u32) -> Option<&'a ComponentContract>,
    ) {
        for &(symbol, binding) in &visible {
            let uri = modules.source_uri(binding.file);
            let contract = contract(binding.file, binding.node.range().start);
            self.add_declaration(uri, symbol, &binding.node, binding.visibility, contract);
        }
        for (theme_name, binding) in &visible {
            let Some(theme) = ast::Theme::cast(binding.node.clone()) else {
                continue;
            };
            let Some(schema) = theme
                .schema()
                .and_then(|schema| modules.resolve(binding.file, &name(schema)))
            else {
                continue;
            };
            for &(schema_name, spelling) in &visible {
                if spelling.file == schema.file && spelling.node.range() == schema.node.range() {
                    let uri = modules.source_uri(binding.file);
                    self.add_tokens(uri, schema_name, &binding.node, Some(theme_name));
                }
            }
        }
    }

    fn add_modules<'a>(
        &mut self,
        modules: &SourceModules,
        manifest: &BlueprintManifest,
        contract: impl Fn(u32, u32) -> Option<&'a ComponentContract>,
    ) {
        self.add_bindings(modules, modules.visible(modules.root()).collect(), contract);
        let paths: BTreeSet<_> = manifest
            .read_paths
            .iter()
            .chain(&manifest.write_paths)
            .filter(|entry| !entry.instance_local)
            .map(|entry| entry.name.as_str())
            .collect();
        let actions: BTreeSet<_> = manifest
            .actions
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        for file in modules.files() {
            let uri = modules.source_uri(file);
            if let Some(uri) = uri {
                self.asset(uri);
            }
            for item in modules
                .module(file)
                .into_iter()
                .flat_map(ast::Module::items)
            {
                let node = item.syntax();
                self.add_host_declaration(uri, node, |host, action| {
                    if action {
                        actions.contains(host)
                    } else {
                        paths.contains(host)
                    }
                });
            }
        }
        for entry in &manifest.assets {
            self.asset(entry.name.as_str());
        }
    }

    /// Adds the declarations authored in one module, including a library with no App bundle.
    /// Imports are not expanded. Call this for each source to include its declarations.
    pub fn add_source(&mut self, uri: &str, source: &str) -> Result<(), BlueprintError> {
        const ENTRY: &str = "src/module.fret";
        let contracts = document_contracts(ENTRY, std::iter::once((ENTRY, source.as_bytes())));
        self.add_source_module(uri, &parse_module(source)?, contracts.get(ENTRY));
        Ok(())
    }

    fn add_source_module(
        &mut self,
        uri: &str,
        module: &ast::Module,
        contracts: Option<&BTreeMap<u32, ComponentContract>>,
    ) {
        self.asset(uri);
        let uri = Some(uri);
        let mut schemas = BTreeMap::new();
        let mut themes = Vec::new();
        for item in module.items() {
            let node = item.syntax();
            let Some(symbol) = ast::child::<ast::Name>(node).map(name) else {
                continue;
            };
            let access = visibility(node);
            self.add_declaration(
                uri,
                &symbol,
                node,
                access,
                contracts.and_then(|contracts| contracts.get(&node.range().start)),
            );
            self.add_host_declaration(uri, node, |_, _| true);
            if let Some(tokens) = ast::Tokens::cast(node.clone()) {
                let alias = tokens.alias().map(name);
                if let Some(alias) = &alias {
                    self.add_declaration(uri, alias, node, access, None);
                }
                schemas.insert(symbol, alias);
            } else if let Some(theme) = ast::Theme::cast(node.clone()) {
                themes.push((symbol, theme));
            }
        }
        for (theme_name, theme) in themes {
            let Some(schema) = theme.schema().map(name) else {
                continue;
            };
            for (canonical, alias) in &schemas {
                if canonical == &schema || alias.as_ref() == Some(&schema) {
                    for spelling in std::iter::once(canonical).chain(alias) {
                        self.add_tokens(uri, spelling, theme.syntax(), Some(&theme_name));
                    }
                }
            }
        }
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        let mut output = serde_json::to_string_pretty(self)?;
        output.push('\n');
        Ok(output)
    }

    pub(crate) fn tag(&self, query: &str) -> Option<&TagDescriptor> {
        if let Some((package, key)) = query.rsplit_once("::") {
            return self
                .tags
                .iter()
                .find(|tag| tag.package == package && tag.key == key);
        }
        let mut candidates = self.tags.iter().filter(|tag| tag.key == query);
        let first = candidates.next()?;
        candidates.next().is_none().then_some(first)
    }

    pub(crate) fn property(&self, query: &str) -> Option<&PropertyDescriptor> {
        if let Some((tag, property)) = query.rsplit_once('.') {
            let tag = self.tag(tag)?;
            return catalog::canonical_descriptor_property(tag, property);
        }
        self.general_props
            .iter()
            .find(|property| property.key == query || property.aliases.contains(query))
    }

    pub(crate) fn expressions(&self) -> impl Iterator<Item = &Value> {
        self.expressions.iter()
    }

    pub(crate) fn extern_entries(&self) -> impl Iterator<Item = &Value> {
        self.externs.values()
    }

    pub(crate) fn authored(&self, query: &str) -> Vec<&Value> {
        self.components
            .values()
            .chain(self.types.values())
            .chain(self.constants.values())
            .chain(self.functions.values())
            .chain(self.contexts.values())
            .chain(self.themes.values())
            .chain(self.keyframes.values())
            .chain(self.token_schemas.values())
            .chain(self.skins.values())
            .chain(self.actions.values())
            .filter(|value| {
                value["name"]
                    .as_str()
                    .is_some_and(|name| name == query || name.rsplit("::").next() == Some(query))
                    || value["symbol"] == query
            })
            .chain(
                self.tokens
                    .get(&format!("${query}"))
                    .into_iter()
                    .flat_map(|token| token.declarations.values()),
            )
            .collect()
    }

    fn asset(&mut self, name: &str) {
        self.assets
            .entry(name.to_owned())
            .or_insert_with(|| json!({"uri": name}));
    }

    fn add_host_declaration(
        &mut self,
        uri: Option<&str>,
        node: &SyntaxNode,
        include: impl Fn(&str, bool) -> bool,
    ) {
        if let Some(extern_) = ast::Extern::cast(node.clone()) {
            let Some(symbol) = extern_.name().map(name) else {
                return;
            };
            let host = host_name(extern_.host_name(), &symbol);
            if include(&host, false) {
                let ty = extern_.type_expr();
                let secret = extern_.is_secret()
                    || ty.as_ref().is_some_and(|ty| {
                        ty.syntax()
                            .descendants()
                            .filter_map(ast::TypeExpr::cast)
                            .any(|ty| ty.name().map(name).as_deref() == Some("Secret"))
                    });
                self.externs.entry(host.clone()).or_insert_with(|| {
                    json!({
                        "name": host, "symbol": symbol, "kind": type_text(ty), "readable": true,
                        "writable": !extern_.is_readonly(), "secret": secret, "source_uri": uri,
                    })
                });
            }
        } else if let Some(action) = ast::Action::cast(node.clone()) {
            let Some(symbol) = action.name().map(name) else {
                return;
            };
            let host = host_name(action.host_name(), &symbol);
            if include(&host, true) {
                self.actions.entry(host.clone()).or_insert_with(|| json!({
                    "name": host, "symbol": symbol, "source_uri": uri, "payload": payload(action.payload()),
                }));
            }
        }
    }

    fn add_declaration(
        &mut self,
        uri: Option<&str>,
        symbol: &str,
        node: &SyntaxNode,
        access: Visibility,
        contract: Option<&ComponentContract>,
    ) {
        let kind = node.kind();
        if kind == K::Tokens {
            self.add_tokens(uri, symbol, node, None);
        }
        let (group, mut entry) = match kind {
            K::Component => (&mut self.components, component_entry(node, contract)),
            K::Struct | K::Enum | K::TypeAlias => (&mut self.types, type_entry(node)),
            K::ConstDecl | K::FnDecl | K::ContextDecl => {
                if access == Visibility::Private {
                    return;
                }
                let group = match kind {
                    K::ConstDecl => &mut self.constants,
                    K::FnDecl => &mut self.functions,
                    _ => &mut self.contexts,
                };
                (group, helper_entry(node))
            }
            K::Theme => (&mut self.themes, theme_entry(node)),
            K::Keyframes => (&mut self.keyframes, keyframes_entry(node)),
            K::Tokens => (&mut self.token_schemas, json!({"declaration": node.text()})),
            K::Skin => (&mut self.skins, skin_entry(node)),
            _ => return,
        };
        entry["name"] = json!(symbol);
        entry["namespace"] = json!(
            symbol
                .rsplit_once("::")
                .map_or("", |(namespace, _)| namespace)
        );
        entry["source_uri"] = json!(uri);
        entry["exported"] = json!(access != Visibility::Private);
        entry["visibility"] = json!(visibility_name(access));
        group.insert(
            (
                symbol.to_owned(),
                uri.map(str::to_owned),
                node.range().start,
            ),
            entry,
        );
    }

    fn add_tokens(
        &mut self,
        uri: Option<&str>,
        schema: &str,
        binding: &SyntaxNode,
        theme: Option<&str>,
    ) {
        for (suffix, node) in token_fields(binding) {
            let name = format!("${schema}{suffix}");
            let token = self.tokens.entry(name.clone()).or_insert_with(|| Token {
                name: name.clone(),
                ..Token::default()
            });
            if let Some(theme) = theme {
                token.themes.insert(theme.to_owned());
            }
            token.declarations.insert((theme.unwrap_or_default().to_owned(), uri.map(str::to_owned), node.range().start), json!({
                "name": name, "schema": schema, "theme": theme, "source_uri": uri,
                "type": type_text(ast::child::<ast::TypeExpr>(&node)), "value": expression(ast::child::<ast::Expr>(&node)),
            }));
        }
    }
}

fn visibility_name(visibility: Visibility) -> &'static str {
    match visibility {
        Visibility::Public => "public",
        Visibility::Package => "package",
        Visibility::Private => "private",
    }
}

fn type_text(ty: Option<ast::TypeExpr>) -> Option<String> {
    ty.map(|ty| ty.syntax().text().trim().to_owned())
}

fn expression(value: Option<ast::Expr>) -> Option<Value> {
    value.map(|value| json!({"kind": "expression", "value": value.syntax().text().trim()}))
}

fn type_parameters(node: &SyntaxNode) -> Vec<String> {
    ast::child::<ast::TypeParams>(node)
        .iter()
        .flat_map(|params| params.names())
        .map(|token| token.text().to_owned())
        .collect()
}

fn payload(data: Option<ast::PayloadDecl>) -> Value {
    let Some(data) = data else { return Value::Null };
    if let Some(ty) = data.positional() {
        return json!({"type": type_text(Some(ty))});
    }
    let fields: Vec<_> = data.fields().map(|field| json!({"name": field.key().map(key_text), "type": type_text(field.type_expr())})).collect();
    json!({"fields": fields})
}

fn type_entry(node: &SyntaxNode) -> Value {
    let (kind, members) = if let Some(enumeration) = ast::Enum::cast(node.clone()) {
        let members = enumeration
            .cases()
            .map(|case| {
                let data = payload(case.payload());
                let mut member =
                    json!({"name": case.name().map(name), "type": data["type"], "default": null});
                if let Some(fields) = data.get("fields") {
                    member["fields"] = fields.clone();
                }
                member
            })
            .collect();
        ("enum", members)
    } else if let Some(record) = ast::Struct::cast(node.clone()) {
        let members = record.fields().map(|field| json!({"name": field.key().map(key_text), "type": type_text(field.type_expr()), "default": expression(field.default_value())})).collect();
        ("struct", members)
    } else {
        ("alias", Vec::new())
    };
    let mut entry =
        json!({"kind": kind, "members": members, "type_parameters": type_parameters(node)});
    if let Some(ty) = type_text(ast::child::<ast::TypeExpr>(node)) {
        entry["type"] = json!(ty);
    }
    entry
}

fn helper_entry(node: &SyntaxNode) -> Value {
    let mut entry = json!({"type": type_text(ast::child::<ast::TypeExpr>(node)), "value": expression(ast::child::<ast::Expr>(node))});
    if let Some(function) = ast::FnDecl::cast(node.clone()) {
        let parameters: Vec<_> = function.parameters().iter().flat_map(|params| params.parameters()).map(|param| json!({
            "name": param.binder().and_then(|binder| binder.identifier()).map(|token| token.text().to_owned()),
            "type": type_text(param.type_expr()),
        })).collect();
        entry["parameters"] = json!(parameters);
        entry["type_parameters"] = json!(type_parameters(node));
    }
    entry
}

fn component_entry(node: &SyntaxNode, contract: Option<&ComponentContract>) -> Value {
    let Some(component) = ast::Component::cast(node.clone()) else {
        return Value::Null;
    };
    let mut params = Vec::new();
    let mut root = None;
    for param in component
        .parameters()
        .iter()
        .flat_map(|params| params.parameters())
    {
        let mode = match param.mode() {
            ast::ParamMode::Input => "input",
            ast::ParamMode::Inout => "inout",
            ast::ParamMode::RequiredInout => "inout!",
            ast::ParamMode::RootProps => {
                root = param
                    .root_capabilities()
                    .map(|caps| caps.capabilities().map(name).collect::<Vec<_>>());
                continue;
            }
        };
        params.push(json!({"name": param.name().map(name), "type": type_text(param.type_expr()), "default": expression(param.default_value()), "mode": mode}));
    }
    let events: Vec<_> = component
        .items()
        .filter_map(|item| ast::Event::cast(item.syntax().clone()))
        .map(|event| json!({"name": event.name().map(name), "payload": payload(event.payload())}))
        .collect();
    let outputs: Vec<_> = component.items().filter_map(|item| ast::Out::cast(item.syntax().clone()))
        .map(|output| json!({"name": output.name().map(name), "type": type_text(output.type_expr())})).collect();
    let parts: BTreeSet<_> = node
        .descendants()
        .filter_map(|node| {
            if let Some(part) = ast::PartSpec::cast(node.clone()).filter(ast::PartSpec::is_exported)
            {
                Some(key_text(part.name()?))
            } else if let Some(part) = ast::ExportPart::cast(node) {
                Some(key_text(part.name()?))
            } else {
                None
            }
        })
        .collect();
    let slots = component_slots(node);
    let slot_signatures: Vec<_> = contract
        .into_iter()
        .flat_map(|contract| &contract.slots)
        .collect();
    let part_contracts: Vec<_> = contract
        .into_iter()
        .flat_map(|contract| &contract.parts)
        .map(|(name, mask)| json!({"name": name, "capability_mask": mask}))
        .collect();
    json!({"params": params, "root_capabilities": root, "slots": slots, "events": events,
        "outputs": outputs, "parts": parts, "type_parameters": type_parameters(node),
        "slot_signatures": slot_signatures, "part_contracts": part_contracts,
        "wraps": component.wraps().and_then(|wraps| wraps.controller()).map(name)})
}

fn document_contracts<'a>(
    entry: &str,
    files: impl Iterator<Item = (&'a str, &'a [u8])>,
) -> ComponentContracts {
    // Use the same synthetic App layout as the source-backed loader for loose documents.
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        fret_compiler::MANIFEST_FILENAME,
        format!(
            "[package]\nname = 'blueprint'\nversion = '0.0.0'\nrole = 'app'\nentry = {}\n",
            json!(entry),
        ),
    );
    for (path, bytes) in files {
        fs.insert_bytes(path, bytes.to_vec());
    }
    fret_compiler::compile_package_with_contracts(&fs, "", None, &CompileOptions::default())
        .component_contracts
}

fn theme_entry(node: &SyntaxNode) -> Value {
    let Some(theme) = ast::Theme::cast(node.clone()) else {
        return Value::Null;
    };
    let overrides: Vec<_> = token_fields(node)
        .into_iter()
        .map(|(path, field)| {
            json!({
                "path": path, "value": expression(ast::child::<ast::Expr>(&field)),
            })
        })
        .collect();
    json!({"schema": theme.schema().map(name), "extends": theme.base().map(name), "overrides": overrides})
}

fn keyframes_entry(node: &SyntaxNode) -> Value {
    let Some(keyframes) = ast::Keyframes::cast(node.clone()) else {
        return Value::Null;
    };
    let frames: Vec<_> = keyframes
        .frames()
        .map(|frame| {
            let offset = frame.position().and_then(|token| match token.text() {
                "from" => Some(0.0),
                "to" => Some(1.0),
                other => Some(
                    other
                        .strip_suffix('%')?
                        .replace('_', "")
                        .parse::<f64>()
                        .ok()?
                        / 100.0,
                ),
            });
            json!({"offset": offset, "recipe": recipe(frame.syntax())})
        })
        .collect();
    json!({"frames": frames})
}

fn skin_entry(node: &SyntaxNode) -> Value {
    let Some(skin) = ast::Skin::cast(node.clone()) else {
        return Value::Null;
    };
    let params: Vec<_> = skin.parameters().map(|param| json!({
        "name": param.name().map(name), "type": type_text(param.type_expr()), "default": expression(param.default_value()),
    })).collect();
    json!({"params": params, "recipe": skin.body().map(|body| recipe(body.syntax()))})
}

fn recipe(node: &SyntaxNode) -> Vec<Value> {
    node.children().filter_map(|child| {
        Some(match child.kind() {
            K::Property => {
                let prop = ast::Property::cast(child)?;
                json!({"property": prop.key().map(key_text), "value": expression(prop.value())})
            }
            K::WhenBlock => {
                let when = ast::WhenBlock::cast(child)?;
                json!({"when": expression(when.condition()), "recipe": recipe(when.syntax())})
            }
            K::PartSkin => {
                let part = ast::PartSkin::cast(child)?;
                json!({"part": part.key().map(key_text), "recipe": part.body().map(|body| recipe(body.syntax()))})
            }
            K::SkinSpread | K::Directive | K::EmitOp | K::Let => json!({"source": child.text().trim()}),
            _ => return None,
        })
    }).collect()
}

#[cfg(test)]
mod authoring_schema_tests {
    use super::*;

    #[test]
    fn schema_only_exposes_author_visible_tags_and_properties() {
        let schema = ProjectSchema::new(crate::catalog::ProjectCatalog::default().tags());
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
