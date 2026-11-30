//! Host-provided localization for declarative bindings.

use fret_core::layout::Direction;
use smol_str::SmolStr;

use crate::value::{PathId, UiValue, ValueSlots, value_at};

/// A message lookup with borrowed named arguments from the data store.
#[derive(Debug, Clone, Copy)]
pub struct L10nRequest<'a> {
    pub key: &'a str,
    pub attr: Option<&'a str>,
    pub(crate) args: &'a [(SmolStr, PathId)],
    pub(crate) values: &'a [UiValue],
}

impl<'a> L10nRequest<'a> {
    /// Iterates over borrowed argument names and values, using `Null` for missing slots.
    pub fn args(&self) -> impl ExactSizeIterator<Item = (&'a str, &'a UiValue)> + '_ {
        self.args.iter().map(|(name, path)| {
            (
                name.as_str(),
                value_at(ValueSlots::dense(self.values), *path),
            )
        })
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
