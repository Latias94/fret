//! Host-provided localization for declarative bindings.

use fret_core::layout::Direction;
use smol_str::SmolStr;

use crate::value::UiValue;

/// A message lookup with borrowed metadata and evaluated arguments.
#[derive(Debug, Clone, Copy)]
pub struct L10nRequest<'a> {
    pub key: &'a str,
    pub attr: Option<&'a str>,
    /// The optional message catalog name.
    pub domain: Option<&'a str>,
    /// Optional wording context for the localizer.
    pub context: Option<&'a str>,
    /// The explicit plural count as an integer or a finite floating-point value.
    pub plural: Option<&'a UiValue>,
    pub(crate) names: &'a [SmolStr],
    pub(crate) values: &'a [UiValue],
}

impl<'a> L10nRequest<'a> {
    /// Iterates over named arguments. Missing paths evaluate to `Null`.
    pub fn args(&self) -> impl ExactSizeIterator<Item = (&'a str, &'a UiValue)> + '_ {
        self.names.iter().map(SmolStr::as_str).zip(self.values)
    }
}

/// Locale metadata and message formatting supplied by the host.
pub trait Localizer: Send + Sync {
    /// Changes when the active locale or its message data changes.
    fn revision(&self) -> u64;

    /// Returns the active BCP 47 language tag.
    fn locale(&self) -> &str;

    fn direction(&self) -> Direction;

    /// Formats into an empty, reusable buffer. Returns `false` to use the fallback.
    fn format(&self, req: &L10nRequest<'_>, out: &mut String) -> bool;
}
