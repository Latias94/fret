use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use crate::{EditError, Source, TextEdit};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceEditBatch {
    pub files: Vec<FileEdits>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileEdits {
    pub uri: String,
    /// SHA-256 of the exact source bytes the offsets refer to.
    pub version: String,
    pub edits: Vec<TextEdit>,
}

#[derive(Debug, thiserror::Error)]
pub enum BatchError {
    #[error("duplicate edit target {0}")]
    Duplicate(String),
    #[error("edit target {0} has no source snapshot")]
    Missing(String),
    #[error("{uri}: {error}")]
    Edit { uri: String, error: EditError },
}

/// Plans a complete batch against caller-supplied snapshots without altering any input.
/// An empty result means the requested edits produced no byte changes.
pub fn plan_source_edits(
    sources: &BTreeMap<String, Source>,
    batch: &SourceEditBatch,
) -> Result<BTreeMap<String, Source>, BatchError> {
    let mut written = BTreeSet::new();
    let mut drafts = BTreeMap::new();
    for file in &batch.files {
        if !written.insert(&file.uri) {
            return Err(BatchError::Duplicate(file.uri.clone()));
        }
        let original = sources
            .get(&file.uri)
            .ok_or_else(|| BatchError::Missing(file.uri.clone()))?;
        let draft = original
            .apply(&file.version, &file.edits)
            .map_err(|error| BatchError::Edit {
                uri: file.uri.clone(),
                error,
            })?;
        if draft.version() != original.version() {
            drafts.insert(file.uri.clone(), draft);
        }
    }
    Ok(drafts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_stale_member_after_a_valid_member_without_changing_the_sources() {
        let sources: BTreeMap<_, _> = ["main.fret", "helper.fret"]
            .map(|uri| (uri.to_owned(), Source::new(uri, "@fret(1)\n")))
            .into();
        let batch = SourceEditBatch {
            files: ["main.fret", "helper.fret"]
                .map(|uri| FileEdits {
                    uri: uri.to_owned(),
                    version: if uri == "main.fret" {
                        sources[uri].version().to_owned()
                    } else {
                        String::new()
                    },
                    edits: vec![TextEdit {
                        start: 9,
                        end: 9,
                        replacement: "// draft\n".into(),
                    }],
                })
                .into(),
        };
        assert!(matches!(
            plan_source_edits(&sources, &batch),
            Err(BatchError::Edit {
                error: EditError::Stale,
                ..
            })
        ));
        assert_eq!(sources["main.fret"].text(), "@fret(1)\n");
    }
}
