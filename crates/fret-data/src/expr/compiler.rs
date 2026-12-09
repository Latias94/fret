use super::{CompiledExpr, EvalError, PathId, Program, UiValue, ValueKind, ops::ExprOp::*};
use UiValue::Bool;
use fret_core::layout::Length;
use smol_str::SmolStr;
use std::sync::Arc;

#[cfg(feature = "source")]
mod source;
#[cfg(feature = "source")]
pub(crate) use source::{
    LinkContext, decode_string, leaf_literal, parse_body, query_path,
    requires_concrete_intrinsic_args, validate_expression_fragment,
};

pub(super) const MAX_COLLECTION_ITEMS: usize = 1024;

mod intrinsic;
mod pattern;
#[cfg(feature = "source")]
pub(crate) use intrinsic::valid_track_bound;
pub(crate) use intrinsic::{encode_grid_tracks, valid_calc_length, valid_track_text};
pub(super) use pattern::PortablePattern;
pub use pattern::{
    CasePayload, EnumCase, MatchDomain, PatternBinding, PatternCase, PatternSelection, PatternType,
    ProductSelection, TypedPattern,
};

pub(super) use intrinsic::{ColorSpace, Intrinsic};

/// The value kind and nullability of a declared expression input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExprType {
    /// Runtime representation of a non-null value.
    pub kind: ValueKind,
    /// Whether evaluation may produce null.
    pub nullable: bool,
    length_domain: LengthDomain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LengthDomain {
    Length,
    Auto,
    Size,
}

impl ExprType {
    /// Creates an expression type with the given representation and nullability.
    pub const fn new(kind: ValueKind, nullable: bool) -> Self {
        Self {
            kind,
            nullable,
            length_domain: LengthDomain::Length,
        }
    }

    pub(crate) const fn auto(nullable: bool) -> Self {
        Self {
            length_domain: LengthDomain::Auto,
            ..Self::new(ValueKind::Length, nullable)
        }
    }

    pub(crate) const fn size(nullable: bool) -> Self {
        Self {
            length_domain: LengthDomain::Size,
            ..Self::new(ValueKind::Length, nullable)
        }
    }

    pub(super) fn from_value(value: &UiValue) -> Self {
        if matches!(value, UiValue::Length(Length::Auto)) {
            Self::auto(false)
        } else {
            Self::from_kind(super::value_kind(value))
        }
    }

    #[cfg(feature = "source")]
    pub(super) fn allows_auto(self) -> bool {
        self.length_domain != LengthDomain::Length
    }

    pub(super) fn is_auto(self) -> bool {
        self.length_domain == LengthDomain::Auto
    }

    pub(super) const fn from_kind(kind: ValueKind) -> Self {
        Self::new(kind, false)
    }

    pub(super) fn unify(self, other: Self) -> Option<Self> {
        let nullable = self.nullable || other.nullable;
        match (self.kind, other.kind) {
            (ValueKind::Null, ValueKind::Null) => Some(Self::from_kind(ValueKind::Null)),
            (ValueKind::Null, _) => Some(Self {
                nullable: true,
                ..other
            }),
            (_, ValueKind::Null) => Some(Self {
                nullable: true,
                ..self
            }),
            (ValueKind::Length, ValueKind::Length) if self.length_domain != other.length_domain => {
                Some(Self::size(nullable))
            }
            (left, right) if left == right => Some(Self { nullable, ..self }),
            _ => None,
        }
    }

    #[cfg(feature = "source")]
    fn accepts(self, actual: Self) -> bool {
        self.nullable && actual.kind == ValueKind::Null
            || self.kind == actual.kind
                && (self.nullable || !actual.nullable)
                && (self.length_domain == actual.length_domain
                    || self.length_domain == LengthDomain::Size)
    }
}

/// The pinned base-catalog contract for one message value or attribute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogSignature {
    /// Catalog domain, or the profile's default when omitted.
    pub domain: Option<SmolStr>,
    /// Catalog key of the message.
    pub key: SmolStr,
    /// Optional attribute of the catalog message.
    pub attr: Option<SmolStr>,
    /// Whether the catalog declares a base message for this key.
    pub has_base_message: bool,
    /// Named message arguments. A non-null Object argument declares an inline prompt slot.
    pub arguments: Arc<[(SmolStr, ExprType)]>,
}

/// Host-injected localization settings for one source projection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalizationProfile {
    /// Domain used for unqualified localization calls.
    pub default_domain: Option<SmolStr>,
    /// Signatures from pinned catalogs, with `None` denoting an unverified catalog set.
    pub catalogs: Option<Arc<[CatalogSignature]>>,
    /// Whether linking rejects absent messages and undeclared arguments.
    pub strict: bool,
}

/// Context and runtime scan budgets used when compiling expressions.
#[derive(Clone, Copy, Debug)]
pub struct ExprOptions<'a> {
    /// Optional catalog metadata used to validate localization calls.
    pub localization: Option<&'a LocalizationProfile>,
    /// Maximum list items a filter may scan per evaluation.
    pub max_filter_items: usize,
    /// Maximum input bytes a filter may examine per evaluation.
    pub max_filter_bytes: usize,
}

impl Default for ExprOptions<'_> {
    fn default() -> Self {
        Self {
            localization: None,
            max_filter_items: usize::MAX,
            max_filter_bytes: usize::MAX,
        }
    }
}

fn pattern_matches(pattern: &UiValue, scrutinee: &UiValue) -> bool {
    matches!(
        Eq.evaluate(&[pattern.clone(), scrutinee.clone()]),
        Bool(true)
    )
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct MatchTable {
    pub(super) program: Program<Box<[TypedPattern]>>,
    pub(super) arity: usize,
    // An inner None is a linked type without a single storage kind.
    pub(super) result: Option<Option<ExprType>>,
}

impl MatchTable {
    pub(super) fn comparison_count(&self) -> usize {
        self.program
            .names
            .iter()
            .map(TypedPattern::comparison_count)
            .sum()
    }

    pub(super) fn branches(&self) -> impl Iterator<Item = &CompiledExpr> {
        self.program.ops.iter().filter_map(|op| match op {
            Nested(expr) => Some(expr.as_ref()),
            _ => None,
        })
    }

    pub(super) fn select<'a, 'v>(
        &'a self,
        scrutinees: &'v [UiValue],
    ) -> Result<(&'a CompiledExpr, ProductSelection<'a, 'v>), EvalError> {
        self.program
            .names
            .iter()
            .zip(self.branches())
            .find_map(|(pattern, branch)| Some((branch, pattern.select_product(scrutinees)?)))
            .ok_or(EvalError::InvalidOperand)
    }

    pub(super) fn substitute(&self, map: &mut impl FnMut(PathId) -> CompiledExpr) -> Self {
        let branches = self
            .branches()
            .map(|branch| Nested(Arc::new(branch.substitute(map))))
            .collect();
        Self {
            program: Program::pack(branches, self.program.names.clone(), false),
            arity: self.arity,
            result: self.result,
        }
    }

    pub(super) fn result_type(
        &self,
        declared_type: &mut impl FnMut(PathId) -> Option<ExprType>,
        strict: bool,
        inputs: &[Option<ExprType>],
        outer: &[Option<ExprType>],
    ) -> Option<ExprType> {
        if let Some(result) = self.result {
            return result;
        }
        let mut branches =
            self.program
                .names
                .iter()
                .zip(self.branches())
                .map(|(pattern, branch)| {
                    let mut locals = smallvec::SmallVec::<[_; 8]>::from_slice(outer);
                    for slot in 0..pattern.bindings().len() {
                        let mut columns = pattern.direct_captures(slot);
                        let ty = columns
                            .next()
                            .and_then(|column| inputs.get(column).copied().flatten());
                        let ty = ty.filter(|ty| {
                            columns.all(|column| inputs.get(column) == Some(&Some(*ty)))
                        });
                        locals.push(ty);
                    }
                    branch.infer_type_in(declared_type, strict, &locals)
                });
        let first = branches.next()??;
        branches.try_fold(first, |result, branch| result.unify(branch?))
    }
}
