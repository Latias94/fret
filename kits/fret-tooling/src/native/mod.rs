//! Hostless authoring tools for Native `.fret` source revisions.

pub mod catalog;
pub mod diagnostics;
pub mod docs;
pub mod format;
mod parts;
pub mod patch;
pub mod semantic;

pub use catalog::{
    load_descriptor_catalog_json, merge_descriptor_catalogs, standard_descriptor_catalog,
};
pub use diagnostics::{NativeDiagnostic, native_diagnostics, native_projection_diagnostics};
pub use docs::{minimal_native_skin, native_symbol_docs};
pub use format::{NativeFormatError, format_native_edits, format_native_source};
pub use patch::{plan_native_patch, plan_native_patch_checked, validate_native_patch_compile};
pub use semantic::{
    NativeDocumentIndex, complete_native, hover_native, hover_native_projection,
    plan_native_rename, plan_native_rename_with_catalog,
};
