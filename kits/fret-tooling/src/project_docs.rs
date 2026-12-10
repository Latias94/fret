use std::collections::{BTreeMap, BTreeSet, VecDeque};

use fret_data::{
    BlueprintError, SourceSpan, UiBlueprint,
    asset::{AssetRef, AssetUri, Visibility},
    patch::CustomTagSpec,
};
use fret_syntax::{
    SyntaxKind as K, SyntaxNode,
    ast::{self, AstNode},
    decode_string_literal,
};
use serde_json::{Value, json};

use crate::project::ProjectCompilation;

/// Semantic design tokens shared by the App and Studio palettes, relative to a token schema.
pub const SEMANTIC_TOKENS: [&str; 36] = [
    "surface.base",
    "surface.raised",
    "surface.elevated",
    "surface.overlay",
    "surface.input",
    "text.primary",
    "text.secondary",
    "text.muted",
    "text.disabled",
    "text.on_accent",
    "accent.primary",
    "accent.hover",
    "accent.active",
    "accent.subtle",
    "border.subtle",
    "border.default",
    "border.strong",
    "border.focus",
    "status.info",
    "status.success",
    "status.warning",
    "status.danger",
    "space.xs",
    "space.sm",
    "space.md",
    "space.lg",
    "space.xl",
    "radius.sm",
    "radius.md",
    "radius.lg",
    "radius.pill",
    "font.ui",
    "font.mono",
    "font.size_sm",
    "font.size_md",
    "font.size_lg",
];

pub(crate) fn expression_docs() -> Vec<Value> {
    const PRELUDE: &[(&str, &str)] = &[
        ("abs", "abs(x)"),
        ("atan2", "atan2(y, x)"),
        ("ceil", "ceil(x)"),
        ("clamp", "clamp(min, val, max)"),
        ("conic_gradient", "conic_gradient(stops, from?, center?)"),
        ("cos", "cos(angle)"),
        ("fit_content", "fit_content(length)"),
        ("flex_fit", "flex_fit(n)"),
        ("floor", "floor(x)"),
        ("fr", "fr(n)"),
        ("input_prompt", "input_prompt(action, seat?)"),
        ("inverse_lerp", "inverse_lerp(a, b, v)"),
        ("is_provided", "is_provided(channel)"),
        ("len", "len(list)"),
        ("lerp", "lerp(a, b, t)"),
        ("linear_gradient", "linear_gradient(angle, stops)"),
        ("linear_rgba", "linear_rgba(r, g, b, a)"),
        ("max", "max(a, b)"),
        ("min", "min(a, b)"),
        ("minmax", "minmax(min, max)"),
        ("mix_color", "mix_color(a, b, t)"),
        ("oklch", "oklch(l, c, h)"),
        ("pct", "pct(n)"),
        ("radial_gradient", "radial_gradient(stops, center?)"),
        ("ratio", "ratio(x)"),
        ("remap", "remap(v, in_lo, in_hi, out_lo, out_hi)"),
        ("repeat", "repeat(n, track)"),
        ("rich", "rich(spans)"),
        ("round", "round(x)"),
        ("sin", "sin(angle)"),
        (
            "span",
            "span(text, font_family?, font_size?, font_weight?, font_style?, font_numeric?, letter_spacing?, lang?, color?)",
        ),
        ("srgba", "srgba(r, g, b, a)"),
        ("t", "t(key, args?, inline?)"),
        ("with_alpha", "with_alpha(color, alpha)"),
    ];
    PRELUDE
        .iter()
        .map(|(name, signature)| json!({"name": name, "signature": signature}))
        .collect()
}

/// Resolves a symbol against the same schema emitted by `check --schema-json`.
pub fn project_symbol_docs(
    schema: &crate::ProjectSchema,
    symbol: &str,
    _tags: &[CustomTagSpec],
) -> Option<String> {
    let query = symbol.strip_prefix('$').unwrap_or(symbol);
    if query == "tokens" {
        return Some(
            SEMANTIC_TOKENS
                .iter()
                .map(|name| format!("$AppTokens.{name}\n"))
                .collect(),
        );
    }
    if query == "expressions" {
        return Some(
            schema
                .expressions()
                .filter_map(|item| item["signature"].as_str())
                .map(|signature| format!("{signature}\n"))
                .collect(),
        );
    }
    if query == "extern" {
        return Some(schema.extern_entries().map(extern_line).collect());
    }
    if let Some(entry) = schema
        .extern_entries()
        .find(|entry| entry["name"] == query || entry["symbol"] == query)
    {
        return Some(extern_line(entry));
    }
    if let Some(item) = schema.expressions().find(|item| item["name"] == query) {
        return Some(format!("{}\n", item["signature"].as_str()?));
    }
    if let Some(tag) = schema.tag(query) {
        return Some(crate::symbol_docs(tag));
    }
    if let Some(property) = schema.property(query) {
        return Some(format!(
            "{} ({})\n",
            property.key,
            crate::docs::source_type(property)
        ));
    }
    let declarations = schema.authored(query);
    if !declarations.is_empty() {
        return serde_json::to_string_pretty(&declarations)
            .ok()
            .map(|output| output + "\n");
    }
    let path = query.strip_prefix("AppTokens.").unwrap_or(query);
    SEMANTIC_TOKENS
        .contains(&path)
        .then(|| format!("$AppTokens.{path} - semantic design token\n"))
}

fn extern_line(entry: &Value) -> String {
    let name = entry["name"].as_str().unwrap_or_default();
    let symbol = entry["symbol"].as_str().unwrap_or(name);
    let kind = entry["kind"].as_str().unwrap_or_default();
    let access = if entry["writable"] == true {
        "read/write"
    } else {
        "read-only"
    };
    let host = if name != symbol {
        format!(" = {}", entry["name"])
    } else {
        String::new()
    };
    format!("extern {symbol}: {kind}{host} ({access})\n")
}

pub(crate) fn name(node: ast::Name) -> String {
    node.segments()
        .map(|token| token.text().to_owned())
        .collect::<Vec<_>>()
        .join("::")
}

pub(crate) fn visibility(node: &SyntaxNode) -> Visibility {
    match ast::child::<ast::PackageVisibility>(node) {
        Some(export) if export.is_package() => Visibility::Package,
        Some(_) => Visibility::Public,
        None => Visibility::Private,
    }
}

pub(crate) fn source_span(file_id: u32, node: &SyntaxNode) -> SourceSpan {
    let range = node.range();
    SourceSpan {
        file_id,
        start: range.start as usize,
        len: (range.end - range.start) as usize,
    }
}

pub(crate) fn parse_module(source: &str) -> Result<ast::Module, BlueprintError> {
    let parsed = fret_syntax::parse(source);
    if let Some(diagnostic) = parsed.diagnostics().first() {
        let range = diagnostic.range;
        return Err(BlueprintError::new(
            SourceSpan {
                file_id: 0,
                start: range.start as usize,
                len: range.len() as usize,
            },
            diagnostic.message.clone(),
        ));
    }
    ast::Module::cast(parsed.root())
        .ok_or_else(|| BlueprintError::new(SourceSpan::default(), "expected an @fret(1) module"))
}

pub(crate) fn host_name(token: Option<fret_syntax::SyntaxToken>, symbol: &str) -> String {
    token
        .and_then(|token| decode_string_literal(token.text()))
        .unwrap_or_else(|| symbol.to_owned())
}

/// Source-only declarations and bindings indexed from the exact snapshots of a checked load.
pub(crate) struct SourceModules {
    files: BTreeMap<u32, SourceModule>,
    scopes: BTreeMap<u32, BTreeMap<String, SourceBinding>>,
    root: u32,
}

struct SourceModule {
    uri: Option<AssetUri>,
    syntax: ast::Module,
}

#[derive(Clone)]
pub(crate) struct SourceBinding {
    pub file: u32,
    pub node: SyntaxNode,
    pub visibility: Visibility,
    exported: Visibility,
}

impl SourceModules {
    pub fn new(blueprint: &UiBlueprint) -> Self {
        let root = if blueprint.source_snapshots.len() == 1 && blueprint.dependencies.is_empty() {
            blueprint
                .declarations
                .first()
                .map_or(0, |decl| decl.span.file_id)
        } else {
            0
        };
        let files = blueprint
            .source_snapshots
            .iter()
            .enumerate()
            .filter_map(|(index, snapshot)| {
                let file = if index == 0 {
                    root
                } else {
                    u32::try_from(index).ok()?
                };
                let source = str::from_utf8(snapshot.bytes()).ok()?;
                let syntax = parse_module(source).ok()?;
                Some((
                    file,
                    SourceModule {
                        uri: snapshot.uri().cloned(),
                        syntax,
                    },
                ))
            })
            .collect();
        let mut modules = Self {
            files,
            scopes: BTreeMap::new(),
            root,
        };
        modules.bind_all(|modules, file, node| modules.blueprint_import(file, node, blueprint));
        modules
    }

    pub fn for_project(project: &ProjectCompilation) -> Self {
        let sources: BTreeMap<_, _> = project.source_file_ids().collect();
        let by_uri: BTreeMap<_, _> = sources
            .iter()
            .map(|(&id, &source)| (source.uri(), id))
            .collect();
        let paths: BTreeMap<_, _> = project
            .sources
            .iter()
            .map(|(path, source)| (source.uri(), path))
            .collect();
        let mut modules = Self {
            files: sources
                .into_iter()
                .filter_map(|(id, source)| {
                    Some((
                        id,
                        SourceModule {
                            uri: AssetUri::new(source.uri()).ok(),
                            syntax: parse_module(source.text()).ok()?,
                        },
                    ))
                })
                .collect(),
            scopes: BTreeMap::new(),
            root: 0,
        };
        modules.bind_all(|modules, file, node| {
            let from = modules.uri(file)?.as_str();
            let target = project.import_target(paths.get(from)?, &import_path(node)?)?;
            by_uri
                .get(target.uri())
                .copied()
                .filter(|id| modules.files.contains_key(id))
        });
        modules
    }

    fn bind_all(&mut self, import: impl Fn(&Self, u32, &SyntaxNode) -> Option<u32>) {
        for file in self.files.keys().copied().collect::<Vec<_>>() {
            self.bind(file, &import);
        }
    }

    pub fn root(&self) -> u32 {
        self.root
    }

    pub fn uri(&self, file: u32) -> Option<&AssetUri> {
        self.files.get(&file)?.uri.as_ref()
    }

    pub fn module(&self, file: u32) -> Option<&ast::Module> {
        self.files.get(&file).map(|module| &module.syntax)
    }

    pub fn files(&self) -> impl Iterator<Item = u32> + '_ {
        self.files.keys().copied()
    }

    pub fn visible(&self, file: u32) -> impl Iterator<Item = (&str, &SourceBinding)> {
        self.scopes
            .get(&file)
            .into_iter()
            .flatten()
            .map(|(name, symbol)| (name.as_str(), symbol))
    }

    pub fn resolve(&self, file: u32, name: &str) -> Option<&SourceBinding> {
        self.scopes.get(&file)?.get(name)
    }

    pub fn local_declarations(&self, file: u32) -> impl Iterator<Item = ast::Item> {
        self.module(file).into_iter().flat_map(ast::Module::items)
    }

    pub fn reachable_components(&self, entry: &str) -> Vec<(u32, ast::Component)> {
        let mut pending: VecDeque<_> = self.resolve(self.root, entry).into_iter().collect();
        let mut seen = BTreeSet::new();
        let mut components = Vec::new();
        while let Some(binding) = pending.pop_front() {
            if !seen.insert((binding.file, binding.node.range().start)) {
                continue;
            }
            if let Some(component) = ast::Component::cast(binding.node.clone()) {
                pending.extend(
                    node_uses(&component).filter_map(|used| self.resolve(binding.file, &used)),
                );
                components.push((binding.file, component));
            }
        }
        components
    }

    fn bind(&mut self, file: u32, import: &impl Fn(&Self, u32, &SyntaxNode) -> Option<u32>) {
        if self.scopes.contains_key(&file) {
            return;
        }
        // The compiler has checked cycles. This also bounds the walk for incomplete snapshots.
        self.scopes.insert(file, BTreeMap::new());
        let module = &self.files[&file].syntax;
        let mut scope = BTreeMap::new();
        let mut imports = Vec::new();
        for item in module.items() {
            let node = item.syntax();
            if matches!(node.kind(), K::Import | K::Reexport) {
                if let Some(target) = import(self, file, node) {
                    imports.push((node.clone(), target));
                }
            } else if let Some(declared) = ast::child::<ast::Name>(node) {
                let binding = SourceBinding {
                    file,
                    node: node.clone(),
                    visibility: visibility(node),
                    exported: visibility(node),
                };
                scope.insert(name(declared), binding.clone());
                if let Some(alias) =
                    ast::Tokens::cast(node.clone()).and_then(|tokens| tokens.alias())
                {
                    scope.insert(name(alias), binding);
                }
            }
        }
        for (node, target) in imports {
            self.bind(target, import);
            let export = visibility(&node);
            let minimum = if self.same_package(file, target) {
                Visibility::Package
            } else {
                Visibility::Public
            };
            let selection = ast::child::<ast::ImportList>(&node);
            let namespace = ast::child::<ast::Name>(&node).map(name);
            for (spelling, binding) in self.visible(target) {
                if binding.exported < minimum
                    || binding.visibility == Visibility::Package
                        && !self.same_package(file, binding.file)
                {
                    continue;
                }
                let binding = |mut binding: SourceBinding| {
                    if export != Visibility::Private {
                        binding.visibility = binding.visibility.min(export);
                    }
                    binding.exported = if namespace.is_some() {
                        export.min(binding.visibility)
                    } else {
                        export
                    };
                    binding
                };
                if let Some(selection) = &selection {
                    for item in selection.items() {
                        let Some(selected) = item.name().map(name) else {
                            continue;
                        };
                        let Some(suffix) = spelling
                            .strip_prefix(&selected)
                            .filter(|suffix| suffix.is_empty() || suffix.starts_with("::"))
                        else {
                            continue;
                        };
                        if export <= self.scopes[&target][spelling].exported {
                            let alias = item.alias().map_or(selected, name);
                            scope
                                .entry(format!("{alias}{suffix}"))
                                .or_insert_with(|| binding(self.scopes[&target][spelling].clone()));
                        }
                    }
                } else if let Some(namespace) = &namespace {
                    scope
                        .entry(format!("{namespace}::{spelling}"))
                        .or_insert_with(|| binding(self.scopes[&target][spelling].clone()));
                } else if export <= self.scopes[&target][spelling].exported {
                    scope
                        .entry(spelling.to_owned())
                        .or_insert_with(|| binding(self.scopes[&target][spelling].clone()));
                }
            }
        }
        self.scopes.insert(file, scope);
    }

    fn blueprint_import(
        &self,
        file: u32,
        node: &SyntaxNode,
        blueprint: &UiBlueprint,
    ) -> Option<u32> {
        if let Some(edge) = blueprint
            .dependencies
            .iter()
            .find(|dep| dep.file_id == file)
            .into_iter()
            .flat_map(|dep| &dep.projection.imports)
            .find(|edge| edge.directive.start == node.range().start as usize)
        {
            return self.files.contains_key(&edge.target).then_some(edge.target);
        }
        let path = import_path(node)?;
        let from = self.uri(file)?;
        if !path.starts_with("./") && !path.starts_with("../") {
            return None;
        }
        let target = blueprint
            .package_roots
            .resolve_ref(from, &AssetRef::new(&path).ok()?)
            .ok()?;
        self.files
            .iter()
            .find_map(|(&file, module)| (module.uri.as_ref() == Some(&target)).then_some(file))
    }

    fn same_package(&self, a: u32, b: u32) -> bool {
        fn package(uri: &AssetUri) -> (Option<&str>, Option<&str>) {
            (
                uri.scheme(),
                uri.package_id()
                    .or_else(|| uri.scheme_path()?.split('/').next()),
            )
        }
        self.uri(a).map(package) == self.uri(b).map(package)
    }
}

fn import_path(node: &SyntaxNode) -> Option<String> {
    let token = match node.kind() {
        K::Import => ast::Import::cast(node.clone())?.source()?,
        K::Reexport => ast::Reexport::cast(node.clone())?.source()?,
        _ => return None,
    };
    decode_string_literal(token.text())
}

pub(crate) fn node_uses(component: &ast::Component) -> impl Iterator<Item = String> {
    component
        .syntax()
        .descendants()
        .filter_map(ast::Node::cast)
        .filter_map(|node| node.name().map(name))
}

/// Returns each nested token or theme leaf with its normalized source path suffix.
pub(crate) fn token_fields(node: &SyntaxNode) -> Vec<(String, SyntaxNode)> {
    fn visit(node: &SyntaxNode, prefix: &mut String, leaves: &mut Vec<(String, SyntaxNode)>) {
        for field in node.children() {
            if !matches!(
                field.kind(),
                K::TokenField | K::TokenGroup | K::ThemeField | K::ThemeGroup
            ) {
                continue;
            }
            let Some(key) = ast::child::<ast::TokenKey>(&field).and_then(|key| key.spelling())
            else {
                continue;
            };
            let Some(segment) = (match key.kind() {
                K::String | K::Raw => decode_string_literal(key.text()),
                _ => Some(key.text().to_owned()),
            }) else {
                continue;
            };
            let end = prefix.len();
            if fret_syntax::is_value_name(&segment) {
                prefix.push('.');
                prefix.push_str(&segment);
            } else if let Ok(quoted) = serde_json::to_string(&segment) {
                prefix.push('[');
                prefix.push_str(&quoted);
                prefix.push(']');
            }
            if matches!(field.kind(), K::TokenGroup | K::ThemeGroup) {
                visit(&field, prefix, leaves);
            } else {
                leaves.push((prefix.clone(), field));
            }
            prefix.truncate(end);
        }
    }
    let mut leaves = Vec::new();
    visit(node, &mut String::new(), &mut leaves);
    leaves
}

pub(crate) fn key_text(key: ast::SurfaceKey) -> String {
    key.identifier()
        .map_or_else(String::new, |token| token.text().to_owned())
}

pub(crate) fn component_slots(node: &SyntaxNode) -> BTreeSet<String> {
    node.descendants()
        .filter_map(ast::Slot::cast)
        .map(|slot| slot.key().map_or_else(String::new, key_text))
        .collect()
}

pub(crate) fn payload_signature(payload: Option<ast::PayloadDecl>) -> String {
    let Some(payload) = payload else {
        return String::new();
    };
    if let Some(ty) = payload.positional() {
        return ty.syntax().text().trim().to_owned();
    }
    payload
        .fields()
        .filter_map(|field| {
            Some(format!(
                "{}: {}",
                key_text(field.key()?),
                field.type_expr()?.syntax().text().trim()
            ))
        })
        .collect::<Vec<_>>()
        .join(", ")
}
