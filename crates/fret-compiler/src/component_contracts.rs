//! Source contract metadata from the compiler's structure and type checks.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

/// Component contracts keyed by source file path and declaration start byte.
pub type ComponentContracts = BTreeMap<String, BTreeMap<u32, ComponentContract>>;

/// The checked slots and exported parts of a component declaration.
#[derive(Debug, Default)]
pub struct ComponentContract {
    /// Declaration-level slot signatures, with generic type parameters left symbolic.
    pub slots: BTreeSet<SlotContract>,
    /// Capability masks keyed by exported part name, including forwarded masks.
    pub parts: BTreeMap<String, u8>,
}

/// A checked slot payload in positional binding order.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct SlotContract {
    /// Name targeted by a fill.
    pub name: String,
    /// Payload fields in declaration order.
    pub fields: Vec<SlotField>,
}

/// A named field and its resolved type in a slot payload.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct SlotField {
    /// Name used by a named fill binder.
    pub name: String,
    /// The resolved type's source spelling or `<unresolved>` for a symbolic expression.
    #[serde(rename = "type")]
    pub ty: String,
}
