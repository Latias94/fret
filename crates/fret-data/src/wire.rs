//! Primitives shared by action wire encoders and generated bindings.

pub use crate::schema::canonical_json::{
    canonical_u64 as parse_tagged_u64, compare_keys as compare_json_keys,
    quote as write_json_string,
};

use crate::UiValue;

/// Checks whether a dynamic value can cross the generic action wire boundary.
///
/// Accepts finite JSON scalars, tagged unsigned integers, lists, and plain objects within
/// the wire nesting budget. A plain object cannot contain a key reserved for the `$u64` tag.
pub fn valid_value(value: &UiValue) -> bool {
    crate::action_wire::valid_dynamic_payload(value, 0)
}
