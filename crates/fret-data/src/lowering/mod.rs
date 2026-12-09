//! Source lowering and the shared executable type graph.

#[cfg(feature = "source")]
mod source;
pub(crate) mod types;

#[cfg(feature = "source")]
pub(crate) use source::parse_document_with_limits;
#[cfg(feature = "source")]
pub use source::{
    StoryIdError, parse_blueprint, parse_blueprint_document, parse_blueprint_with_file_id,
    parse_story_id,
};
