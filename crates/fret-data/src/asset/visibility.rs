use rustc_hash::FxHashSet;

use super::{AssetDependency, NativeImport};
use crate::blueprint::{SourceSpan, UiBlueprint};

/// Import projections visible from each defining file. Callers check declaration
/// visibility separately and resolve names relative to the defining namespace.
pub(crate) fn native_visibility(source: &UiBlueprint) -> Vec<FxHashSet<u32>> {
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
        self.0.get(file as usize)?.native.as_ref()?.activation
    }

    pub(super) fn edges(
        &self,
        file: u32,
        activation: Option<SourceSpan>,
        local: bool,
    ) -> impl DoubleEndedIterator<Item = &'a NativeImport> {
        self.0
            .get(file as usize)
            .and_then(|dep| dep.native.as_ref())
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
