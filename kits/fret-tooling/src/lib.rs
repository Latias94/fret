#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

pub mod catalog;
mod compiler_diagnostics;
pub mod context_pack;
pub mod diagnostics;
pub mod docs;
pub mod edit_batch;
pub mod format;
mod kit_tags;
mod lint;
pub mod machine_fix;
pub mod oracle;
mod overlay;
mod parts;
pub mod patch;
pub mod project;
mod project_docs;
pub mod registry_lock;
pub mod sandbox;
mod schema;
pub mod semantic;
mod source;
pub mod stories;
pub mod stress;
pub mod upgrade;
pub mod workbench;

pub use catalog::{
    load_descriptor_catalog_json, merge_descriptor_catalogs, standard_descriptor_catalog,
};
pub use compiler_diagnostics::check_error_with_file_uris;
pub use diagnostics::{
    Applicability, Diagnostic, RelatedSpan, Severity, SourceDiagnostic, apply_fixes,
    check_blueprint, check_error, projection_diagnostics, source_diagnostics,
};
pub use docs::{minimal_skin, symbol_docs};
pub use format::{FormatError, format_edits, format_source};
pub use fret_syntax as syntax;
pub use overlay::SourceOverlay;
pub use patch::{plan_patch, plan_patch_checked, validate_patch_compile};
pub use project_docs::{SEMANTIC_TOKENS, project_symbol_docs};
pub use schema::ProjectSchema;
pub use semantic::{
    DocumentIndex, complete, hover, hover_projection, plan_rename, plan_rename_with_catalog,
};
pub use source::{ByteSpan, EditError, Position, Source, TextEdit, sha256};

/// Built-in runtime registrations for callers without a project manifest.
pub fn standard_tags() -> Vec<fret_data::patch::CustomTagSpec> {
    catalog::ProjectCatalog::standard().tags().to_vec()
}
