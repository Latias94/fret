//! Identifiers and path contracts shared by the reactive store.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
/// A reactive graph update was rejected before publication.
pub enum StoreError {
    #[error("invalid computed path {0:?}")]
    /// The path is outside this store's interner.
    InvalidPath(PathId),
    #[error("computed paths contain a dependency cycle")]
    /// The proposed computed dependencies contain a cycle.
    Cycle,
    #[error("computed path {0:?} reads node-local layout metrics")]
    /// A node-local layout dependency would make the layout recursive.
    NodeLocalLayout(PathId),
    #[error("path {0:?} conflicts with an active extern contract")]
    /// The computed declaration conflicts with a mounted extern contract.
    Extern(PathId),
}
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Identity of the store that owns paths and mounts.
pub struct StoreId(pub(super) u64);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct MountToken(pub(crate) u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LocalKind {
    pub kind: ValueKind,
    pub nullable: bool,
}

impl LocalKind {
    pub(crate) fn accepts(self, kind: ValueKind) -> bool {
        kind == self.kind || self.nullable && kind == ValueKind::Null
    }
}

data_records! {
    [Clone, PartialEq, Eq] pub(crate) struct Extern {
        pub kind: ValueKind, pub read_only: bool, pub secret: bool,
        pub codec: Option<crate::action_wire::WireCodec>, pub nullable: bool,
        pub linked: Option<crate::lowering::types::LinkedType>,
        pub bundle_type: Option<crate::runtime::ExternType>,
    }
    [Clone, Default] pub(crate) struct PathState {
        pub(super) computed: Option<Arc<Computed>>, pub(super) revision: u64, pub(super) rank_index: u32, pub(super) origin: PathOrigin,
        pub(super) initialized: bool, pub(super) queued: bool, pub(super) secret: Option<UiValue>, pub(super) extern_refs: Option<(Extern, u32)>, pub(super) local_kind: Option<LocalKind>, pub(super) local_type: Option<crate::lowering::types::LinkedType>,
        pub(super) state_default: Option<Arc<Expr>>, pub(super) state_edited: bool, pub(super) input_generation: u64, pub(crate) fault: Option<crate::expr::EvalFault>,
    }
}

impl PathState {
    pub(super) fn values_equal(&self, left: &UiValue, right: &UiValue) -> bool {
        if self.computed.is_some() {
            computed_values_equal(left, right)
        } else {
            values_equal(left, right)
        }
    }

    pub(crate) fn check_read_fault(&self) -> Result<(), EvalError> {
        match self.fault {
            Some(fault) if self.secret.is_none() => Err(EvalError::Arithmetic(fault)),
            _ => Ok(()),
        }
    }

    pub(super) fn can_buffer_format(&self) -> bool {
        use crate::lowering::types::Type;

        self.secret.is_none()
            && self.local_type.as_ref().is_none_or(|ty| {
                matches!(
                    ty.graph.get_type(ty.graph.nonnull(ty.id)),
                    Some(Type::Scalar(_, ValueKind::Str) | Type::Value | Type::RowKey)
                ) && ty.accepts_kind(ValueKind::Str)
            })
    }
}

impl Extern {
    pub(super) fn accepts_kind(&self, kind: ValueKind) -> bool {
        if let Some(bundle_type) = &self.bundle_type {
            return bundle_type.accepts_kind(kind);
        }
        self.linked.as_ref().map_or_else(
            || self.kind == kind || self.nullable && kind == ValueKind::Null,
            |linked| linked.accepts_kind(kind),
        )
    }

    pub(crate) fn accepts_value(&self, value: &UiValue) -> bool {
        if let Some(bundle_type) = &self.bundle_type {
            return bundle_type.accepts_value(value);
        }
        self.linked.as_ref().map_or_else(
            || self.kind == crate::expr::value_kind(value) || self.nullable && *value == Null,
            |linked| linked.accepts(value),
        )
    }
}

pub(super) fn decode_extern(
    codec: crate::action_wire::WireCodec,
    value: &UiValue,
) -> Option<UiValue> {
    if matches!(codec, crate::action_wire::WireCodec::LengthText)
        && fret_core::layout::CalcLengths::is_expression(value)
    {
        Some(value.clone())
    } else {
        codec.decode(value)
    }
}

pub(crate) fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}
