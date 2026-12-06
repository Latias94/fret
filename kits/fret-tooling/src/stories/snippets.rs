use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    ops::Range,
};

use fret_data::{
    BlueprintError, BlueprintNode, UiBlueprint, asset::AssetUri, patch::CompiledModule,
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
        let Some(symbol) = self.catalog_symbol(symbol) else {
            return Ok(None);
        };
        let blueprint = module.documents();
        if !blueprint.source_snapshot(0).is_some_and(|snapshot| {
            snapshot.uri() == Some(&self.uri) && snapshot.bytes() == self.source.as_bytes()
        }) {
            return Ok(None);
        }
        let reachable: HashSet<_> = module
            .manifest(STORY_ENTRY)?
            .templates
            .into_iter()
            .map(|template| template.span)
            .collect();
        let mut templates: Vec<_> = blueprint
            .declarations("template")
            .filter(|template| reachable.contains(&template.span))
            .collect();
        templates.sort_unstable_by_key(|template| {
            let file = template.span.file_id;
            (
                file != 0 || node_range(template) != self.entry,
                file,
                template.span.start,
            )
        });
        let (namespace, local) = symbol_parts(symbol);
        let package = namespace
            .or_else(|| story_namespace(&self.uri))
            .and_then(|namespace| {
                let (scope, _) = self.uri.package_id()?.rsplit_once('/')?;
                blueprint
                    .package_roots
                    .iter()
                    .find(|package| package.rsplit_once('/') == Some((scope, namespace)))
            });
        Ok(templates.into_iter().find_map(|template| {
            let uses_symbol = usages(template).any(|(file, reference)| {
                let (qualified, name) = symbol_parts(reference);
                if !normalized_symbol(name).eq(normalized_symbol(local)) {
                    return false;
                }
                let target = resolve_template(blueprint, file, reference);
                if target.is_some_and(|target| {
                    template_name(target) != Some(local) || !reachable.contains(&target.span)
                }) {
                    return false;
                }
                if let Some(package) = package {
                    return target
                        .and_then(|target| blueprint.source_snapshot(target.span.file_id))
                        .and_then(|snapshot| snapshot.uri())
                        .and_then(AssetUri::package_id)
                        == Some(package);
                }
                namespace.is_none_or(|namespace| {
                    qualified == Some(namespace)
                        || target.is_some_and(|target| {
                            blueprint.namespace(target.span.file_id) == namespace
                        })
                })
            });
            if !uses_symbol {
                return None;
            }
            let snapshot = blueprint.source_snapshot(template.span.file_id)?;
            let span = node_range(template);
            Some(StorySnippet {
                uri: snapshot.uri()?,
                text: str::from_utf8(snapshot.bytes().get(span.clone())?).ok()?,
                span,
            })
        }))
    }
}

pub(super) fn local_usages(
    blueprint: &UiBlueprint,
    entry: &BlueprintNode,
) -> BTreeMap<String, Range<usize>> {
    let templates: BTreeMap<_, _> = blueprint
        .declarations("template")
        .filter_map(|template| Some((template_name(template)?, template)))
        .collect();
    let mut pending = VecDeque::from([entry]);
    let mut seen = HashSet::from([entry.span]);
    let mut found = BTreeMap::new();
    while let Some(template) = pending.pop_front() {
        for (_, name) in usages(template) {
            found
                .entry(name.to_owned())
                .or_insert_with(|| node_range(template));
            if let Some(callee) = templates.get(name)
                && seen.insert(callee.span)
            {
                pending.push_back(callee);
            }
        }
    }
    found
}

fn usages(template: &BlueprintNode) -> impl Iterator<Item = (u32, &str)> {
    let mut pending: Vec<_> = template.children.iter().rev().collect();
    std::iter::from_fn(move || {
        while let Some(node) = pending.pop() {
            pending.extend(node.children.iter().rev());
            let name = if node.tag == "use" {
                template_name(node)
            } else {
                Some(node.tag.as_str())
            };
            if let Some(name) = name {
                return Some((node.span.file_id, name));
            }
        }
        None
    })
}

fn template_name(node: &BlueprintNode) -> Option<&str> {
    node.arg(0)?.as_str()
}

fn resolve_template<'source>(
    blueprint: &'source UiBlueprint,
    file: u32,
    reference: &str,
) -> Option<&'source BlueprintNode> {
    if let Some(local) = blueprint
        .declarations("template")
        .find(|node| node.span.file_id == file && template_name(node) == Some(reference))
    {
        return Some(local);
    }
    let canonical = blueprint.canonical_name(file, reference);
    let target = blueprint.declarations("template").find(|node| {
        node.exported
            && template_name(node)
                .is_some_and(|name| blueprint.canonical_name(node.span.file_id, name) == canonical)
    })?;
    let activation = blueprint
        .dependencies
        .get(file as usize)?
        .projection
        .activation;
    let mut pending = vec![file];
    let mut seen = HashSet::new();
    while let Some(next) = pending.pop() {
        if !seen.insert(next) {
            continue;
        }
        if next == target.span.file_id {
            return Some(target);
        }
        let projection = &blueprint.dependencies[next as usize].projection;
        pending.extend(projection.imports.iter().filter_map(|edge| {
            ((next == file || edge.exported)
                && blueprint.dependencies[edge.target as usize]
                    .projection
                    .activation
                    == activation)
                .then_some(edge.target)
        }));
    }
    None
}
