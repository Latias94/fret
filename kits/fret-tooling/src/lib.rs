#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

mod diagnostics;
mod docs;
mod format;
mod lint;
pub mod native;
mod overlay;
pub mod patch;
pub mod registry_lock;
mod schema;
pub mod semantic;
mod source;
pub mod stories;

pub use diagnostics::{Diagnostic, Severity, apply_fixes, check_blueprint, check_error};
pub use docs::{SEMANTIC_TOKENS, symbol_docs};
pub use format::{FormatError, format_source};
pub use overlay::SourceOverlay;
pub use schema::ProjectSchema;
pub use source::{ByteSpan, EditError, Position, Source, TextEdit, sha256};

/// Control tags and extension tags shared by Fret's authoring tools.
pub fn standard_tags() -> Vec<fret_data::patch::CustomTagSpec> {
    fret_base::CONTROL_TAGS
        .iter()
        .copied()
        .chain([
            fret_table::DATA_TABLE_TAG,
            fret_grid::DATA_GRID_TAG,
            fret_inspector::InspectorParts::TAG_SPEC,
            fret_inspector::color::ColorPickerParts::tag("hdr_color_picker"),
            fret_inspector::asset::ASSET_PICKER_TAG,
        ])
        .chain(fret_devtools::DevToolsParts::TAGS.iter().copied())
        .collect()
}
