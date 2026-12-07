use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};

use super::{AssetDependency, ImportEdge};
use crate::blueprint::{BlueprintNode, Parsed, SourceSpan, SpanCheck, UiBlueprint, invalid};

/// Declarations can share a canonical spelling when their import scopes are disjoint.
pub(crate) struct ModuleNames {
    kind: &'static str,
    names: FxHashMap<SmolStr, SmallVec<[Definition; 1]>>,
}

struct Definition {
    file: u32,
    exported: bool,
    key: SmolStr,
}

impl ModuleNames {
    pub(crate) fn index(source: &UiBlueprint, kind: &'static str) -> Parsed<Self> {
        let mut names = FxHashMap::<SmolStr, SmallVec<[Definition; 1]>>::default();
        for node in source.declarations(kind) {
            let name = source.canonical_name(node.span.file_id, node.name()?);
            let definitions = names.entry(name.as_ref().into()).or_default();
            let file = node.span.file_id;
            node.span.ensure(
                definitions.iter().all(|definition| definition.file != file),
                "duplicate module declaration",
            )?;
            definitions.push(Definition {
                file,
                exported: node.exported,
                key: name.into(),
            });
        }
        for (name, definitions) in names.iter_mut().filter(|(_, defs)| defs.len() > 1) {
            for definition in definitions {
                definition.key = format_smolstr!("@{}::{name}", definition.file);
            }
        }
        Ok(Self { kind, names })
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
        visible: &[FxHashSet<u32>],
        reference: &str,
        span: SourceSpan,
    ) -> Parsed<&SmolStr> {
        let file = span.file_id;
        let name = source.canonical_name(file, reference);
        let definitions = self.names.get(name.as_ref()).into_iter().flatten();
        if let Some(local) = definitions
            .clone()
            .find(|definition| definition.file == file)
        {
            return Ok(&local.key);
        }
        let mut imported = definitions.filter(|definition| {
            definition.exported
                && visible
                    .get(file as usize)
                    .is_some_and(|files| files.contains(&definition.file))
        });
        let Some(definition) = imported.next() else {
            return Err(invalid(
                span,
                format!("unknown {} `{reference}`", self.kind),
            ));
        };
        if imported.next().is_some() {
            return Err(invalid(
                span,
                format!("ambiguous {} `{reference}`", self.kind),
            ));
        }
        Ok(&definition.key)
    }
}

/// Import projections visible from each defining file. Callers check declaration
/// visibility separately and resolve names relative to the defining namespace.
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
            .map(|dep| &dep.projection)
            .into_iter()
            .flat_map(|projection| &projection.imports)
            .filter(move |edge| {
                (local || edge.exported) && self.activation(edge.target) == activation
            })
    }

    /// Visits each reachable projection once in authored import order.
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
