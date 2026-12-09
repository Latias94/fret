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
            "component" | "template" => Self::Template,
            "@enum" | "@struct" | "@alias" => Self::Type,
            "@const" | "@fn" => Self::Value,
            "@context" => Self::Context,
            "theme" => Self::Theme,
            "keyframes" => Self::Keyframes,
            _ => return None,
        })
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
    themes: Vec<(SourceSpan, ModuleScope)>,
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

    fn theme(&self, span: SourceSpan) -> Option<&Self> {
        let (_, scope) = self
            .themes
            .iter()
            .find(|(theme, _)| span.start >= theme.start && span.start < theme.start + theme.len)?;
        Some(scope)
    }
}

impl UiBlueprint {
    pub(crate) fn module_scope(&self, file: u32) -> Option<&ModuleScope> {
        self.module_scopes.get(file as usize)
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

/// Visible dependencies for each source projection.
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
