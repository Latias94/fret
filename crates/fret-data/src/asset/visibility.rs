#[cfg(feature = "source")]
use std::collections::BTreeMap;

mod tokens;
pub(crate) use tokens::TokenLinks;

use rustc_hash::{FxHashMap, FxHashSet};
use smol_str::{SmolStr, format_smolstr};

use super::{AssetDependency, AssetUri, ImportEdge};
use crate::blueprint::{BlueprintNode, Parsed, SourceSpan, UiBlueprint, invalid};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
/// The scopes in which a source declaration can be imported.
pub enum Visibility {
    #[default]
    /// Visible only in the declaring module.
    Private,
    /// Visible within the declaring package.
    Package,
    /// Visible to importers of the module's public exports.
    Public,
}

/// One item in a selective import, with separate spelling and alias provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportItem {
    /// Exported spelling selected by the import.
    pub name: SmolStr,
    /// Name to introduce in the importing scope, when renamed.
    pub alias: Option<SmolStr>,
    /// Source span of the selected spelling.
    pub span: SourceSpan,
    /// Source span of the optional local alias.
    pub alias_span: SourceSpan,
}

impl ImportItem {
    #[cfg(feature = "source")]
    pub(super) fn lowered(node: &BlueprintNode) -> Parsed<Self> {
        let name = node.require_arg(0)?;
        let alias = node.prop("as");
        Ok(Self {
            name: name.require_text("expected an imported name")?.into(),
            alias: alias.and_then(|entry| entry.as_str()).map(Into::into),
            span: name.span,
            alias_span: alias.map_or(name.span, |entry| entry.span),
        })
    }
}

/// Namespace of a linked module declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SymbolKind {
    /// A component template.
    Template,
    /// A nominal type or type alias.
    Type,
    /// A value or callable declaration.
    Value,
    /// A lexical context declaration.
    Context,
    /// A named theme.
    Theme,
    /// A named animation track.
    Keyframes,
    /// A design token.
    Token,
}

impl SymbolKind {
    pub(crate) fn named(tag: &str) -> Option<Self> {
        Some(match tag {
            "template" => Self::Template,
            "@enum" | "@struct" | "@alias" => Self::Type,
            "@const" | "@fn" => Self::Value,
            "@context" => Self::Context,
            "theme" => Self::Theme,
            "keyframes" => Self::Keyframes,
            _ => return None,
        })
    }

    #[cfg(feature = "source")]
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Template => "template",
            Self::Type => "type",
            Self::Value => "value",
            Self::Context => "context",
            Self::Theme => "theme",
            Self::Keyframes => "keyframes",
            Self::Token => "token",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Symbol {
    pub(crate) kind: SymbolKind,
    pub(crate) name: SmolStr,
    pub(crate) span: SourceSpan,
    pub(crate) visibility: Visibility,
}

/// A local spelling and the declaration selected for it in a file projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisibleBinding<'a> {
    /// Name visible to the importing module, including any alias.
    pub spelling: &'a str,
    /// Kind of declaration this name refers to.
    pub kind: SymbolKind,
    /// Spelling in the declaration's original module.
    pub declaration_name: &'a str,
    /// Source span of the original declaration.
    pub declaration: SourceSpan,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ModuleScope {
    local: FxHashMap<(SymbolKind, SmolStr), Symbol>,
    exported: Vec<Binding>,
    aliases: FxHashMap<SmolStr, (u32, SourceSpan, Visibility)>,
    sheets: FxHashMap<u32, SheetAccess>,
    exported_sheets: FxHashMap<u32, SheetAccess>,
    themes: Vec<(SourceSpan, ModuleScope)>,
}

/// Visibility of the public and package rules in a projected sheet at this hop.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct SheetAccess {
    public: Visibility,
    package: Visibility,
}

impl SheetAccess {
    fn for_rule(self, visibility: Visibility) -> Visibility {
        match visibility {
            Visibility::Public => self.public,
            Visibility::Package => self.package,
            Visibility::Private => Visibility::Private,
        }
    }

    #[cfg(feature = "source")]
    fn merge(&mut self, other: Self) {
        self.public = self.public.max(other.public);
        self.package = self.package.max(other.package);
    }
}

impl Visibility {
    #[cfg(feature = "source")]
    fn allows(self, same_package: bool) -> bool {
        self == Self::Public || self == Self::Package && same_package
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Binding {
    spelling: SmolStr,
    symbol: Symbol,
    visibility: Visibility,
}

impl ModuleScope {
    pub(crate) fn resolve(&self, kind: SymbolKind, name: &str) -> Option<&Symbol> {
        self.local.get(&(kind, name.into()))
    }

    pub(crate) fn resolve_at(
        &self,
        span: SourceSpan,
        kind: SymbolKind,
        name: &str,
    ) -> Option<&Symbol> {
        self.theme(span)
            .and_then(|theme| theme.resolve(kind, name))
            .or_else(|| self.resolve(kind, name))
    }

    pub(crate) fn bindings(&self, kind: SymbolKind) -> impl Iterator<Item = (&SmolStr, &Symbol)> {
        self.local
            .iter()
            .filter_map(move |((namespace, name), symbol)| {
                (*namespace == kind).then_some((name, symbol))
            })
    }

    fn visible_bindings(&self) -> impl Iterator<Item = VisibleBinding<'_>> {
        self.local
            .iter()
            .map(|((kind, spelling), symbol)| VisibleBinding {
                spelling,
                kind: *kind,
                declaration_name: &symbol.name,
                declaration: symbol.span,
            })
    }

    pub(crate) fn sheet_visible(&self, owner: u32, visibility: Visibility) -> bool {
        self.sheets
            .get(&owner)
            .is_some_and(|access| access.for_rule(visibility) != Visibility::Private)
    }

    #[cfg(feature = "source")]
    pub(super) fn exported_sheet_owners(&self) -> impl Iterator<Item = u32> + '_ {
        self.exported_sheets.keys().copied()
    }

    #[cfg(feature = "source")]
    pub(super) fn exports_rule(&self, owner: u32, visibility: Visibility) -> bool {
        self.exported_sheets
            .get(&owner)
            .is_some_and(|access| access.for_rule(visibility) != Visibility::Private)
    }

    #[cfg(feature = "source")]
    pub(super) fn exported_themes(&self) -> impl Iterator<Item = SourceSpan> + '_ {
        self.exported.iter().filter_map(|binding| {
            (binding.symbol.kind == SymbolKind::Theme).then_some(binding.symbol.span)
        })
    }

    fn theme(&self, span: SourceSpan) -> Option<&Self> {
        let (_, scope) = self
            .themes
            .iter()
            .find(|(theme, _)| span.start >= theme.start && span.start < theme.start + theme.len)?;
        Some(scope)
    }

    #[cfg(feature = "source")]
    fn bind(&mut self, source: &UiBlueprint, binding: &Binding, span: SourceSpan) -> Parsed<()> {
        let symbol = &binding.symbol;
        let name = &binding.spelling;
        let key = (symbol.kind, name.clone());
        if let Some(previous) = self.local.get(&key) {
            if previous.span != symbol.span {
                let kind = symbol.kind.name();
                let message = if previous.span.file_id == symbol.span.file_id {
                    format!("duplicate {kind} `{name}`")
                } else {
                    format!("ambiguous imported {kind} `{name}`")
                };
                return Err(super::conflict(
                    source,
                    span,
                    message,
                    previous.span,
                    format!("other declaration of {kind} `{name}`"),
                ));
            }
        } else {
            self.local.insert(key, symbol.clone());
        }
        Ok(())
    }

    #[cfg(feature = "source")]
    fn publish(&mut self, mut binding: Binding, visibility: Visibility) {
        if visibility == Visibility::Private {
            return;
        }
        binding.visibility = visibility;
        if let Some(previous) = self.exported.iter_mut().find(|previous| {
            previous.spelling == binding.spelling && previous.symbol.span == binding.symbol.span
        }) {
            if visibility == Visibility::Public {
                previous.visibility = visibility;
            }
        } else {
            self.exported.push(binding);
        }
    }
}

#[derive(Clone, Default)]
#[cfg(feature = "source")]
pub(super) struct ScopeDeclarations {
    bindings: Vec<Binding>,
    themes: Vec<(SourceSpan, Vec<Binding>)>,
    alias_spans: FxHashMap<SourceSpan, SourceSpan>,
}

#[cfg(feature = "source")]
impl ScopeDeclarations {
    pub(super) fn collect(nodes: &[BlueprintNode], file: u32) -> Parsed<Self> {
        let mut declarations = Self::default();
        for node in nodes {
            if let Some(kind) = SymbolKind::named(&node.tag) {
                declarations
                    .bindings
                    .push(Binding::declaration(kind, node.name()?, node, file));
            }
            match node.tag.as_str() {
                "theme" => {
                    let span = SourceSpan {
                        file_id: file,
                        ..node.span
                    };
                    let bindings: Vec<_> = node
                        .children
                        .iter()
                        .flat_map(|block| token_bindings(block, file))
                        .collect();
                    declarations
                        .bindings
                        .extend(bindings.iter().filter_map(|binding| {
                            let visibility = node.visibility().min(binding.visibility);
                            (visibility != Visibility::Private).then(|| Binding {
                                visibility,
                                ..binding.clone()
                            })
                        }));
                    declarations.themes.push((span, bindings));
                    for child in &node.children {
                        declarations.record_alias(child, file);
                    }
                }
                "import" => declarations.record_alias(node, file),
                "tokens" => declarations.bindings.extend(token_bindings(node, file)),
                _ => {}
            }
        }
        Ok(declarations)
    }

    fn record_alias(&mut self, node: &BlueprintNode, file_id: u32) {
        if node.tag == "import"
            && let Some(alias) = node.prop("as")
        {
            self.alias_spans.insert(
                SourceSpan {
                    file_id,
                    ..node.span
                },
                SourceSpan {
                    file_id,
                    ..alias.span
                },
            );
        }
    }
}

#[cfg(feature = "source")]
fn token_bindings(block: &BlueprintNode, file: u32) -> impl Iterator<Item = Binding> + '_ {
    block
        .children
        .iter()
        .filter(move |token| block.tag == "tokens" && !token.flag("@token-override"))
        .map(move |token| Binding::declaration(SymbolKind::Token, &token.tag, token, file))
}

impl Binding {
    #[cfg(feature = "source")]
    fn declaration(kind: SymbolKind, name: &str, node: &BlueprintNode, file: u32) -> Self {
        let name = SmolStr::new(name);
        let visibility = node.visibility();
        Self {
            spelling: name.clone(),
            symbol: Symbol {
                kind,
                name,
                span: SourceSpan {
                    file_id: file,
                    ..node.span
                },
                visibility,
            },
            visibility,
        }
    }
}

#[cfg(feature = "source")]
pub(super) fn link_scopes(
    source: &UiBlueprint,
    mut declarations: Vec<ScopeDeclarations>,
    postorder: &[u32],
) -> Parsed<Vec<ModuleScope>> {
    let mut scopes = vec![ModuleScope::default(); declarations.len()];
    for &file in postorder {
        let index = file as usize;
        let definition = &source.dependencies[index];
        let ScopeDeclarations {
            bindings,
            themes,
            alias_spans,
        } = std::mem::take(&mut declarations[index]);
        let mut scope = ModuleScope::default();
        scope.exported_sheets.insert(
            file,
            SheetAccess {
                public: Visibility::Public,
                package: Visibility::Package,
            },
        );
        for binding in bindings {
            scope.bind(source, &binding, binding.symbol.span)?;
            let visibility = binding.visibility;
            scope.publish(binding, visibility);
        }
        let edges = &definition.projection.imports;
        let activation_of = |edge: &ImportEdge| {
            source.dependencies[edge.target as usize]
                .projection
                .activation
        };
        let alias_span = |edge: &ImportEdge| {
            alias_spans
                .get(&edge.directive)
                .copied()
                .unwrap_or(edge.directive)
        };
        for edge in edges
            .iter()
            .filter(|edge| activation_of(edge) == definition.projection.activation)
        {
            scope.import(
                source,
                edge,
                alias_span(edge),
                &scopes[edge.target as usize],
            )?;
        }
        for (span, bindings) in themes {
            let mut theme = ModuleScope::default();
            for binding in bindings {
                theme.bind(source, &binding, binding.symbol.span)?;
            }
            for edge in edges
                .iter()
                .filter(|edge| activation_of(edge) == Some(span))
            {
                if let Some(alias) = &edge.alias {
                    theme.bind_alias(
                        source,
                        alias.clone(),
                        edge.target,
                        alias_span(edge),
                        edge.visibility,
                    )?;
                }
                theme.import(
                    source,
                    edge,
                    alias_span(edge),
                    &scopes[edge.target as usize],
                )?;
            }
            scope.themes.push((span, theme));
        }
        scopes[index] = scope;
    }
    Ok(scopes)
}

#[cfg(feature = "source")]
pub(super) fn retain_theme_styles(source: &UiBlueprint, theme: &mut BlueprintNode) {
    let approved = |node: &BlueprintNode| {
        node.tag != "style"
            || node.span.file_id == theme.span.file_id
            || source.theme_sheet_visible(theme.span, node.span.file_id, node.visibility())
    };
    for layer in theme.children.iter_mut().filter(|node| node.tag == "layer") {
        layer.children.retain(&approved);
    }
    theme.children.retain(approved);
}

impl ModuleScope {
    #[cfg(feature = "source")]
    fn import(
        &mut self,
        source: &UiBlueprint,
        edge: &ImportEdge,
        alias_span: SourceSpan,
        target: &Self,
    ) -> Parsed<()> {
        let file = edge.directive.file_id;
        let same_package = source.same_package(file, edge.target);
        let exposed = |visibility: Visibility| visibility.allows(same_package);
        let reexport = |visibility, span| {
            if visibility == Visibility::Package && edge.visibility == Visibility::Public {
                Err(invalid(
                    span,
                    "public import cannot re-export an `export(package)` declaration",
                ))
            } else {
                Ok(edge.visibility)
            }
        };

        if let Some(items) = &edge.selection {
            for item in items.iter() {
                let mut restricted = false;
                let mut found = target.exported.iter().filter(|binding| {
                    if binding.symbol.kind == SymbolKind::Token || binding.spelling != item.name {
                        return false;
                    }
                    let visible = exposed(binding.visibility);
                    restricted |= !visible;
                    visible
                });
                let Some(binding) = found.next() else {
                    let private = target.local.keys().any(|(_, name)| *name == item.name);
                    let message = if restricted {
                        format!("symbol `{}` is restricted to its package", item.name)
                    } else if private {
                        format!("private imported symbol `{}`", item.name)
                    } else {
                        format!("unknown imported symbol `{}`", item.name)
                    };
                    return Err(invalid(item.span, message));
                };
                if found.next().is_some() {
                    return Err(invalid(
                        item.span,
                        format!("ambiguous imported symbol `{}`", item.name),
                    ));
                }
                let visibility = reexport(binding.visibility, item.span)?;
                let mut binding = binding.clone();
                if let Some(alias) = &item.alias {
                    if binding.symbol.kind == SymbolKind::Type
                        && crate::lowering::types::is_reserved_type_name(alias)
                    {
                        return Err(invalid(
                            item.alias_span,
                            format!("type alias `{alias}` conflicts with a built-in type"),
                        ));
                    }
                    binding.spelling = alias.clone();
                }
                self.bind(source, &binding, item.alias_span)?;
                self.publish(binding, visibility);
            }
        } else {
            let bindings: Parsed<()> = target
                .exported
                .iter()
                .filter(|item| exposed(item.visibility))
                .try_for_each(|item| {
                    let visibility = reexport(item.visibility, edge.directive)?;
                    let mut binding = item.clone();
                    binding.spelling = if binding.symbol.kind == SymbolKind::Token {
                        prefixed_token(edge.alias.as_deref(), &binding.spelling)
                    } else {
                        prefixed(edge.alias.as_deref(), &binding.spelling)
                    };
                    self.bind(source, &binding, binding.symbol.span)?;
                    self.publish(binding, visibility);
                    Ok(())
                });
            let aliases = (|| -> Parsed<()> {
                if let Some(alias) = &edge.alias {
                    self.bind_alias(
                        source,
                        alias.clone(),
                        edge.target,
                        alias_span,
                        edge.visibility,
                    )?;
                }
                for (name, &(owner, span, visibility)) in &target.aliases {
                    if exposed(visibility) {
                        self.bind_alias(
                            source,
                            prefixed(edge.alias.as_deref(), name),
                            owner,
                            span,
                            visibility.min(edge.visibility),
                        )?;
                    }
                }
                Ok(())
            })();
            if let Err(error) = bindings {
                // Keep the symbol diagnostic and attach the import sites for alias fixes.
                let mut error = source.attach_error_source(error);
                if let Err(alias) = aliases {
                    error.diagnostics.extend(alias.diagnostics);
                }
                return Err(error);
            }
            aliases?;
        }

        // Selection restricts symbols independently of sheet activation. A public
        // barrel carries only public rules, and each package hop must admit the rule.
        for (&owner, &access) in &target.exported_sheets {
            let public = access.public.allows(same_package);
            let package = access.package.allows(same_package) && source.same_package(file, owner);
            self.sheets.entry(owner).or_default().merge(SheetAccess {
                public: if public {
                    Visibility::Public
                } else {
                    Visibility::Private
                },
                package: if package {
                    Visibility::Package
                } else {
                    Visibility::Private
                },
            });
            let public = if public
                && (access.public == Visibility::Public || edge.visibility == Visibility::Package)
            {
                edge.visibility
            } else {
                Visibility::Private
            };
            let package = if package && edge.visibility == Visibility::Package {
                Visibility::Package
            } else {
                Visibility::Private
            };
            if public != Visibility::Private || package != Visibility::Private {
                self.exported_sheets
                    .entry(owner)
                    .or_default()
                    .merge(SheetAccess { public, package });
            }
        }
        Ok(())
    }

    #[cfg(feature = "source")]
    fn bind_alias(
        &mut self,
        source: &UiBlueprint,
        name: SmolStr,
        target: u32,
        span: SourceSpan,
        visibility: Visibility,
    ) -> Parsed<()> {
        if let Some(&(other, previous, _)) = self.aliases.get(&name)
            && target != other
        {
            return Err(super::conflict(
                source,
                span,
                format!("ambiguous import alias `{name}`"),
                previous,
                format!("other import of alias `{name}`"),
            ));
        }
        self.aliases
            .entry(name)
            .and_modify(|(_, _, previous)| {
                if *previous == Visibility::Private || visibility == Visibility::Public {
                    *previous = visibility;
                }
            })
            .or_insert((target, span, visibility));
        Ok(())
    }
}

#[cfg(feature = "source")]
fn prefixed(alias: Option<&str>, name: &str) -> SmolStr {
    alias.map_or_else(|| name.into(), |alias| format_smolstr!("{alias}::{name}"))
}

#[cfg(feature = "source")]
fn prefixed_token(alias: Option<&str>, name: &str) -> SmolStr {
    alias.map_or_else(
        || name.into(),
        |alias| format_smolstr!("${alias}::{}", name.trim_start_matches('$')),
    )
}

impl UiBlueprint {
    pub(crate) fn module_scope(&self, file: u32) -> Option<&ModuleScope> {
        self.module_scopes.get(file as usize)
    }

    pub(crate) fn same_package(&self, importer: u32, definition: u32) -> bool {
        match (
            self.dependencies.get(importer as usize),
            self.dependencies.get(definition as usize),
        ) {
            (Some(importer), Some(definition)) => {
                importer.uri.package_scope() == definition.uri.package_scope()
            }
            _ => importer == definition,
        }
    }

    pub(crate) fn resolve_at(
        &self,
        span: SourceSpan,
        kind: SymbolKind,
        name: &str,
    ) -> Option<&Symbol> {
        self.module_scope(span.file_id)?
            .resolve_at(span, kind, name)
    }

    #[cfg(feature = "source")]
    pub(crate) fn theme_sheet_visible(
        &self,
        theme: SourceSpan,
        owner: u32,
        visibility: Visibility,
    ) -> bool {
        self.module_scope(theme.file_id)
            .and_then(|scope| scope.theme(theme))
            .is_some_and(|scope| scope.sheet_visible(owner, visibility))
    }

    #[cfg(feature = "source")]
    fn theme_token_visible(&self, theme: SourceSpan, token: SourceSpan) -> bool {
        self.module_scope(theme.file_id)
            .and_then(|scope| scope.theme(theme))
            .is_some_and(|scope| {
                scope
                    .bindings(SymbolKind::Token)
                    .any(|(_, symbol)| symbol.span == token)
            })
    }

    /// Lists the unambiguous bindings visible in this file projection, ordered by
    /// namespace and local spelling. Declaration spans identify the exact projection.
    pub fn visible_bindings(&self, file_id: u32) -> Vec<VisibleBinding<'_>> {
        let mut bindings = if let Some(scope) = self.module_scope(file_id) {
            scope.visible_bindings().collect::<Vec<_>>()
        } else {
            let mut bindings = Vec::new();
            for node in self
                .declarations
                .iter()
                .filter(|node| node.span.file_id == file_id)
            {
                if let Some(kind) = SymbolKind::named(&node.tag)
                    && let Ok(name) = node.name()
                {
                    bindings.push(VisibleBinding {
                        spelling: name,
                        kind,
                        declaration_name: name,
                        declaration: node.span,
                    });
                }
                let blocks = match node.tag.as_str() {
                    "tokens" => std::slice::from_ref(node),
                    "theme" if node.exported => &node.children,
                    _ => continue,
                };
                for token in blocks
                    .iter()
                    .filter(|block| block.tag == "tokens")
                    .flat_map(|block| &block.children)
                {
                    if !token.flag("@token-override") && (node.tag == "tokens" || token.exported) {
                        bindings.push(VisibleBinding {
                            spelling: &token.tag,
                            kind: SymbolKind::Token,
                            declaration_name: &token.tag,
                            declaration: token.span,
                        });
                    }
                }
            }
            bindings
        };
        bindings.sort_unstable_by_key(|binding| {
            (binding.kind, binding.spelling, binding.declaration.start)
        });
        bindings
    }
}

impl AssetUri {
    fn package_scope(&self) -> &str {
        self.package_id().unwrap_or_else(|| {
            if let Some(path) = self.scheme_path() {
                let root = path.split('/').next().unwrap_or(path);
                &self.as_str()[..self.as_str().len() - path.len() + root.len()]
            } else {
                ""
            }
        })
    }
}

/// Reachability and a stable linear extension over canonical physical modules.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ImportDag {
    modules: Vec<usize>,
    dependencies: Vec<FxHashSet<usize>>,
    depth: Vec<usize>,
}

impl ImportDag {
    #[cfg(feature = "source")]
    pub(super) fn build(files: &[AssetDependency]) -> Self {
        let mut ids: BTreeMap<_, _> = files.iter().map(|file| (&file.uri, 0)).collect();
        for (index, id) in ids.values_mut().enumerate() {
            *id = index;
        }
        let modules: Vec<_> = files.iter().map(|file| ids[&file.uri]).collect();
        let mut direct = vec![FxHashSet::default(); ids.len()];
        for file in files {
            direct[modules[file.file_id as usize]].extend(
                file.projection
                    .imports
                    .iter()
                    .map(|edge| modules[edge.target as usize]),
            );
        }
        let dependencies: Vec<_> = direct
            .iter()
            .map(|edges| {
                let mut found = FxHashSet::default();
                let mut pending: Vec<_> = edges.iter().copied().collect();
                while let Some(module) = pending.pop() {
                    if found.insert(module) {
                        pending.extend(direct[module].iter().copied());
                    }
                }
                found
            })
            .collect();
        // Every predecessor has a strictly smaller predecessor set.
        let depth = dependencies.iter().map(FxHashSet::len).collect();
        Self {
            modules,
            dependencies,
            depth,
        }
    }

    pub(crate) fn order(&self, file: u32) -> (usize, usize) {
        self.modules
            .get(file as usize)
            .map_or((0, 0), |&module| (self.depth[module], module))
    }

    pub(crate) fn incomparable(&self, left: u32, right: u32) -> bool {
        let Some((&left, &right)) = self
            .modules
            .get(left as usize)
            .zip(self.modules.get(right as usize))
        else {
            return false;
        };
        left != right
            && !self.dependencies[left].contains(&right)
            && !self.dependencies[right].contains(&left)
    }

    #[cfg(feature = "source")]
    fn depends_on(&self, dependent: u32, dependency: u32) -> bool {
        let Some((&dependent, &dependency)) = self
            .modules
            .get(dependent as usize)
            .zip(self.modules.get(dependency as usize))
        else {
            return false;
        };
        self.dependencies[dependent].contains(&dependency)
    }
}

/// Declarations can share a canonical spelling when their import scopes are disjoint.
pub(crate) struct ModuleNames {
    kind: &'static str,
    by_file: FxHashMap<(u32, SmolStr), SmolStr>,
}

impl ModuleNames {
    pub(crate) fn index(source: &UiBlueprint, kind: &'static str) -> Parsed<Self> {
        let mut by_file = FxHashMap::default();
        let mut counts = FxHashMap::default();
        for node in source.declarations(kind) {
            let name = node.name()?;
            let file = node.span.file_id;
            let canonical = SmolStr::from(source.canonical_name(file, name));
            if by_file
                .insert((file, name.into()), canonical.clone())
                .is_some()
            {
                return Err(invalid(node.span, "duplicate module declaration"));
            }
            *counts.entry(canonical).or_insert(0usize) += 1;
        }
        for ((file, _), canonical) in &mut by_file {
            if counts[canonical] > 1 {
                *canonical = format_smolstr!("@{file}::{canonical}");
            }
        }
        Ok(Self { kind, by_file })
    }

    pub(crate) fn declaration(
        &self,
        source: &UiBlueprint,
        node: &BlueprintNode,
    ) -> Parsed<SmolStr> {
        self.resolve(source, &[], node.name()?, node.span).cloned()
    }

    pub(crate) fn resolve(
        &self,
        source: &UiBlueprint,
        _visible: &[FxHashSet<u32>],
        reference: &str,
        span: SourceSpan,
    ) -> Parsed<&SmolStr> {
        let symbol = source
            .module_scope(span.file_id)
            .and_then(|scope| scope.resolve(SymbolKind::named(self.kind)?, reference));
        let key = symbol.map_or_else(
            || (span.file_id, SmolStr::new(reference)),
            |symbol| (symbol.span.file_id, symbol.name.clone()),
        );
        self.by_file
            .get(&key)
            .ok_or_else(|| invalid(span, format!("unknown {} `{reference}`", self.kind)))
    }
}

/// Legacy file projections for clients that operate on whole documents.
pub(crate) fn visibility(source: &UiBlueprint) -> Vec<FxHashSet<u32>> {
    let scopes = Scopes(&source.dependencies);
    source
        .dependencies
        .iter()
        .map(|file| {
            scopes
                .files(file.file_id, scopes.activation(file.file_id), true)
                .into_iter()
                .collect()
        })
        .collect()
}

pub(super) struct Scopes<'a>(pub &'a [AssetDependency]);

impl<'a> Scopes<'a> {
    pub(super) fn activation(&self, file: u32) -> Option<SourceSpan> {
        self.0.get(file as usize)?.projection.activation
    }

    pub(super) fn edges(
        &self,
        file: u32,
        activation: Option<SourceSpan>,
        local: bool,
    ) -> impl DoubleEndedIterator<Item = &'a ImportEdge> {
        self.0
            .get(file as usize)
            .into_iter()
            .flat_map(|dep| &dep.projection.imports)
            .filter(move |edge| {
                (local || edge.exported) && self.activation(edge.target) == activation
            })
    }

    pub(super) fn files(&self, root: u32, activation: Option<SourceSpan>, local: bool) -> Vec<u32> {
        let mut seen = FxHashSet::default();
        let mut files = Vec::new();
        let mut pending = vec![root];
        while let Some(file) = pending.pop() {
            if !seen.insert(file) {
                continue;
            }
            if file != root {
                files.push(file);
            }
            pending.extend(
                self.edges(file, activation, local && file == root)
                    .rev()
                    .map(|edge| edge.target),
            );
        }
        files
    }
}
