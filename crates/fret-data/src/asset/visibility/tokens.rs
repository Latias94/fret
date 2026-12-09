use std::borrow::Cow;

use rustc_hash::{FxHashMap, FxHashSet};
use smol_str::{SmolStr, format_smolstr};

use super::{SymbolKind, Visibility};
use crate::asset::{AssetUri, ImportEdge};
use crate::blueprint::{BlueprintNode, Parsed, SourceSpan, UiBlueprint, invalid};
use crate::value::is_system_token;

/// The data-store addresses of resolved declarations, indexed by projected source identity.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct TokenLinks {
    paths: FxHashMap<SourceSpan, SmolStr>,
    shadowed: FxHashSet<SourceSpan>,
    override_targets: FxHashMap<SourceSpan, SourceSpan>,
    definitions: FxHashMap<SourceSpan, SourceSpan>,
    names: FxHashSet<SmolStr>,
    host_defaults: FxHashMap<SmolStr, SmolStr>,
    local_palettes: FxHashMap<(u32, SmolStr), Option<SmolStr>>,
    package_palettes: FxHashMap<(SmolStr, SmolStr), Option<SmolStr>>,
}

#[derive(Clone, Copy)]
struct Token<'a> {
    node: &'a BlueprintNode,
    theme: Option<&'a BlueprintNode>,
}

fn tokens(source: &UiBlueprint) -> impl Iterator<Item = Token<'_>> {
    source.declarations.iter().flat_map(|node| {
        let (blocks, theme) = if node.tag == "theme" {
            (node.children.as_slice(), Some(node))
        } else {
            (std::slice::from_ref(node), None)
        };
        blocks
            .iter()
            .filter(|node| node.tag == "tokens")
            .flat_map(move |block| block.children.iter().map(move |node| Token { node, theme }))
    })
}

fn companion_sources<'a>(
    source: &'a UiBlueprint,
    tokens: impl Iterator<Item = Token<'a>>,
) -> FxHashMap<&'a AssetUri, &'a str> {
    // A file-form import in a theme declares a palette. The themes directory
    // also admits standalone token palettes used as package defaults.
    let mut declared = FxHashSet::default();
    for origin in &source.dependencies {
        if origin.projection.activation.is_some() {
            continue;
        }
        for edge in &origin.projection.imports {
            let dependency = &source.dependencies[edge.target as usize];
            if allows_companion(edge) && dependency.projection.activation.is_some() {
                declared.insert(&dependency.uri);
            }
        }
    }
    tokens
        .filter_map(|token| {
            let file = token.node.span.file_id;
            if token.node.visibility() != Visibility::Public
                || token.theme.is_some_and(|theme| theme.span.file_id == file)
            {
                return None;
            }
            let uri = &source.dependencies.get(file as usize)?.uri;
            let root = uri
                .companion_palette_directory_scope()
                .or_else(|| declared.contains(uri).then(|| uri.package_scope()))?;
            Some((uri, root))
        })
        .collect()
}

fn allows_companion(edge: &ImportEdge) -> bool {
    edge.selection.is_none() && edge.visibility != Visibility::Package
}

impl AssetUri {
    /// Identifies conventional palette paths. A loaded module must also export tokens
    /// to supply a companion palette.
    pub fn companion_palette_directory_scope(&self) -> Option<&str> {
        let (directory, name) = self.as_str().rsplit_once('/')?;
        if !name.ends_with(".fret") {
            return None;
        }
        let root = if directory == "themes" {
            ""
        } else {
            directory.strip_suffix("/themes")?
        };
        let scope = self.package_scope();
        (root.len() >= scope.len()).then_some(if scope.is_empty() { root } else { scope })
    }
}

fn story_package_root(uri: &AssetUri) -> Option<SmolStr> {
    let organization = uri.package_id()?.strip_suffix("/stories")?;
    let (package, _) = uri.rel_path().split_once('/')?;
    Some(format_smolstr!("{organization}/{package}"))
}

fn copied_package_root(path: &str) -> Option<SmolStr> {
    if let Some((prefix, story)) = path
        .split_once("/stories/")
        .or_else(|| path.strip_prefix("stories/").map(|story| ("", story)))
    {
        Some(match story.split_once('/') {
            Some((package, _)) if prefix.is_empty() => package.into(),
            Some((package, _)) => format_smolstr!("{prefix}/{package}"),
            None => prefix.into(),
        })
    } else if let Some((prefix, _)) = path.split_once("/components/") {
        Some(SmolStr::from(prefix))
    } else {
        None
    }
}

fn palette_key(source: &UiBlueprint, file: u32, name: SmolStr) -> (SmolStr, SmolStr) {
    let uri = &source.dependencies[file as usize].uri;
    let scope = uri
        .companion_palette_directory_scope()
        .map(SmolStr::from)
        .or_else(|| story_package_root(uri))
        .or_else(|| {
            (uri.package_id().is_none() && uri.scheme().is_none())
                .then(|| copied_package_root(uri.as_str()))
                .flatten()
        })
        .unwrap_or_else(|| uri.package_scope().into());
    (scope, name)
}

fn override_target(source: &UiBlueprint, span: SourceSpan, name: &str) -> Parsed<SourceSpan> {
    source
        .resolve_at(span, SymbolKind::Token, name)
        .filter(|symbol| symbol.visibility != Visibility::Private)
        .map(|symbol| symbol.span)
        .ok_or_else(|| invalid(span, format!("unknown or private token override `{name}`")))
}

impl UiBlueprint {
    /// Lists the physical palette modules and their scopes in the linked import graph.
    pub fn companion_palette_sources(&self) -> Vec<(&AssetUri, &str)> {
        let mut palettes: Vec<_> = companion_sources(self, tokens(self)).into_iter().collect();
        palettes.sort_unstable();
        palettes
    }

    pub(crate) fn token_reference_at(&self, span: SourceSpan, name: &str) -> Option<&str> {
        let symbol = self.resolve_at(span, SymbolKind::Token, name)?;
        self.token_links
            .paths
            .get(&symbol.span)
            .map(SmolStr::as_str)
    }

    pub(crate) fn token_reference(&self, file: u32, name: &str) -> Option<Cow<'_, str>> {
        let symbol = self.module_scope(file)?.resolve(SymbolKind::Token, name)?;
        self.token_links
            .paths
            .get(&symbol.span)
            .map(|path| Cow::Borrowed(path.as_str()))
    }

    pub(crate) fn token_declaration_at<'a>(&self, span: SourceSpan, name: &'a str) -> Cow<'a, str> {
        self.token_links
            .paths
            .get(&span)
            .map(|path| Cow::Owned(path.to_string()))
            .unwrap_or_else(|| self.qualified_token(span.file_id, name))
    }

    pub(crate) fn token_override(&self, span: SourceSpan, name: &str) -> Parsed<Cow<'_, str>> {
        let target = override_target(self, span, name)?;
        self.token_links
            .paths
            .get(&target)
            .map(|path| Cow::Borrowed(path.as_str()))
            .ok_or_else(|| invalid(span, format!("unknown token override `{name}`")))
    }

    pub(crate) fn token_is_shadowed(&self, span: SourceSpan) -> bool {
        self.token_links.shadowed.contains(&span)
    }

    pub(crate) fn token_override_shadows(
        &self,
        override_value: SourceSpan,
        declaration_value: SourceSpan,
    ) -> bool {
        self.token_links
            .override_targets
            .get(&override_value)
            .is_some_and(|target| {
                self.token_links.definitions.get(&declaration_value) == Some(target)
            })
    }

    pub(crate) fn known_token(&self, name: &str) -> bool {
        self.token_links.names.contains(name)
            || name.rsplit_once("::").is_some_and(|(_, bare)| {
                self.token_links
                    .names
                    .contains(format_smolstr!("${bare}").as_str())
            })
    }

    pub(crate) fn has_linked_tokens(&self) -> bool {
        !self.token_links.names.is_empty()
    }

    pub(crate) fn host_palette_token(&self, span: SourceSpan, name: &str) -> Option<&str> {
        if is_system_token(name) {
            return None;
        }
        let file = span.file_id;
        let uri = &self.dependencies.get(file as usize)?.uri;
        let local = self
            .token_links
            .local_palettes
            .get(&(file, name.into()))
            .and_then(Option::as_ref);
        let projected = self.qualified_token(file, name);
        let palette = local.map(SmolStr::as_str).or_else(|| {
            if uri.package_id().is_none() && uri.scheme().is_none() {
                let projected: SmolStr = projected.as_ref().into();
                std::iter::successors(Some(uri.as_str()), |path| {
                    (!path.is_empty()).then(|| path.rsplit_once('/').map_or("", |(dir, _)| dir))
                })
                .find_map(|dir| {
                    self.token_links
                        .package_palettes
                        .get(&(dir.into(), projected.clone()))
                        .and_then(Option::as_ref)
                        .map(SmolStr::as_str)
                })
            } else {
                self.token_links
                    .package_palettes
                    .get(&palette_key(self, file, projected.as_ref().into()))
                    .and_then(Option::as_ref)
                    .map(SmolStr::as_str)
            }
        });
        palette.or_else(|| {
            self.token_links
                .host_defaults
                .get(name)
                .map(SmolStr::as_str)
        })
    }
}
