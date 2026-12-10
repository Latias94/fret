use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    ops::Range,
};

use fret_data::{BlueprintError, asset::AssetUri, patch::CompiledModule};
use fret_syntax::{
    SyntaxKind as K,
    ast::{self, AstNode},
};

use crate::{
    project::ProjectCompilation,
    project_docs::{SourceModules, name, node_uses},
};

use super::{
    STORY_ENTRY, Story, StorySnippet, node_range, normalized_symbol, story_namespace, symbol_parts,
};

impl Story<'_> {
    /// Finds a symbol use reachable from this story's entry in its compiled module.
    pub fn linked_snippet_for_symbol<'module>(
        &self,
        symbol: &str,
        module: &'module CompiledModule,
    ) -> Result<Option<StorySnippet<'module>>, BlueprintError> {
        let blueprint = module.documents();
        if !blueprint.source_snapshot(0).is_some_and(|snapshot| {
            snapshot.uri() == Some(&self.uri) && snapshot.bytes() == self.source.as_bytes()
        }) {
            return Ok(None);
        }
        module.manifest(STORY_ENTRY)?;
        let modules = SourceModules::new(blueprint);
        Ok(self.find_usage(symbol, &modules).and_then(|(file, span)| {
            let snapshot = blueprint.source_snapshot(file)?;
            Some(StorySnippet {
                uri: modules.uri(file)?.clone(),
                text: str::from_utf8(snapshot.bytes().get(span.clone())?).ok()?,
                span,
            })
        }))
    }

    /// Finds the original component excerpt through manifest-resolved imports.
    pub fn project_snippet_for_symbol<'project>(
        &self,
        symbol: &str,
        project: &'project ProjectCompilation,
    ) -> Option<StorySnippet<'project>> {
        let entry = project.entry_source()?;
        if entry.uri() != self.uri.as_str() || entry.text() != self.source {
            return None;
        }
        let modules = SourceModules::for_project(project);
        let (file, span) = self.find_usage(symbol, &modules)?;
        let (_, source) = project.source_file_ids().find(|(id, _)| *id == file)?;
        Some(StorySnippet {
            uri: modules.uri(file)?.clone(),
            text: source.text().get(span.clone())?,
            span,
        })
    }

    fn find_usage(&self, symbol: &str, modules: &SourceModules) -> Option<(u32, Range<usize>)> {
        let symbol = self.catalog_symbol(symbol)?;
        let (namespace, local) = symbol_parts(symbol);
        let package = namespace
            .or_else(|| story_namespace(&self.uri))
            .and_then(|namespace| {
                let (scope, _) = self.uri.package_id()?.rsplit_once('/')?;
                modules
                    .files()
                    .filter_map(|file| modules.uri(file)?.package_id())
                    .find(|package| package.rsplit_once('/') == Some((scope, namespace)))
            });
        let matches = |file, reference: &str| {
            let (qualifier, spelling) = symbol_parts(reference);
            let target = modules.resolve(file, reference);
            if target.is_some_and(|target| target.node.kind() != K::Component) {
                return false;
            }
            let declared = target
                .and_then(|target| ast::child::<ast::Name>(&target.node))
                .map(name);
            if !normalized_symbol(declared.as_deref().unwrap_or(spelling))
                .eq(normalized_symbol(local))
            {
                return false;
            }
            if let Some(package) = package {
                return target
                    .and_then(|target| modules.uri(target.file))
                    .and_then(AssetUri::package_id)
                    == Some(package);
            }
            namespace.is_none_or(|namespace| qualifier == Some(namespace))
        };
        modules
            .reachable_components(STORY_ENTRY)
            .into_iter()
            .find_map(|(file, component)| {
                node_uses(&component)
                    .any(|reference| matches(file, &reference))
                    .then(|| (file, node_range(component.syntax())))
            })
    }
}

pub(super) fn local_usages(
    module: &ast::Module,
    entry: ast::Component,
) -> BTreeMap<String, Range<usize>> {
    let components: BTreeMap<_, _> = module
        .components()
        .filter_map(|component| Some((name(component.name()?), component)))
        .collect();
    let mut pending = VecDeque::from([&entry]);
    let mut seen = BTreeSet::from([entry.syntax().range().start]);
    let mut found = BTreeMap::new();
    while let Some(component) = pending.pop_front() {
        for used in node_uses(component) {
            if let Some(callee) = components.get(&used)
                && seen.insert(callee.syntax().range().start)
            {
                pending.push_back(callee);
            }
            found
                .entry(used)
                .or_insert_with(|| node_range(component.syntax()));
        }
    }
    found
}
