#[cfg(feature = "source")]
use super::{
    super::Parsed,
    source::{canonical_name, error, ident, scalar, tokens},
};
use super::{ExprType, UiValue, ValueKind, pattern_matches};
#[cfg(feature = "source")]
use crate::lowering::types::TypeGraph;
use crate::{schema::TypeId, value::UiObject};
use fret_core::layout::Length;
#[cfg(feature = "source")]
use fret_syntax::TextRange;
#[cfg(feature = "source")]
use fret_syntax::ast::{AstNode, Case};
#[cfg(feature = "source")]
use fret_syntax::{SyntaxKind as K, SyntaxNode};
#[cfg(feature = "source")]
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use smallvec::{SmallVec, smallvec};
use smol_str::SmolStr;
use std::{slice, sync::Arc};

const MAX_MATCH_ARITY: usize = 8;
const MAX_MATCH_ALTERNATIVES: usize = 1024;
const MAX_PATTERN_DEPTH: usize = 128;
#[cfg(feature = "source")]
const MAX_PATTERN_WORK: usize = 1024 * 1024;
const MAX_MATRIX_WORK: usize = 16 * 1024 * 1024;
const ALTERNATIVE_LIMIT: &str = "Match alternative limit exceeded";
const MATCH_ARITY: &str = "match requires one to eight scrutinees";
const NON_EXHAUSTIVE: &str = "Match requires an exhaustive set of patterns";
#[cfg(feature = "source")]
const OR_BINDINGS: &str = "OR patterns must bind identical names and types";

/// A linked enum case and its optional single payload type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumCase {
    /// Unqualified case name within its enum.
    pub name: SmolStr,
    /// Optional runtime value type of the case payload.
    pub payload: Option<ExprType>,
}

/// Coverage and constructor information projected from the linked type graph.
#[derive(Debug, Clone, PartialEq)]
pub enum MatchDomain {
    /// An enum with at most one scalar payload per case.
    Enum {
        /// Nominal enum name.
        name: SmolStr,
        /// Cases available to the pattern matcher.
        cases: Vec<EnumCase>,
        /// Whether null belongs to the domain.
        nullable: bool,
    },
    /// A closed set of literal values.
    Literals {
        /// All non-null values admitted by the domain.
        values: Vec<UiValue>,
        /// Whether null belongs to the domain.
        nullable: bool,
    },
    /// An open domain whose values are checked by kind.
    Open {
        /// Expected operand type, if known.
        kind: Option<ExprType>,
        /// Whether null belongs to the domain.
        nullable: bool,
    },
    /// An enum with linked payload domains.
    TypedEnum {
        /// Nominal enum name.
        name: SmolStr,
        /// Case names and their corresponding payload shapes.
        cases: Vec<(SmolStr, CasePayload)>,
        /// Whether null belongs to the domain.
        nullable: bool,
    },
    /// Carries the linked type of a whole scrutinee, including for an open domain.
    Linked(Box<PatternType>),
    /// A shared domain referenced by more than one pattern position.
    Shared(Arc<MatchDomain>),
}

impl MatchDomain {
    #[cfg(feature = "source")]
    pub(super) fn from_type(ty: ExprType) -> Option<Self> {
        let values = match ty.kind {
            ValueKind::Bool => vec![UiValue::Bool(true), UiValue::Bool(false)],
            ValueKind::Null => vec![UiValue::Null],
            ValueKind::Length if ty.is_auto() => vec![UiValue::Length(Length::Auto)],
            _ => return None,
        };
        Some(Self::Literals {
            values,
            nullable: ty.nullable,
        })
    }
}

/// The declared shape of a nominal enum constructor.
#[derive(Debug, Clone, PartialEq)]
pub enum CasePayload {
    /// A unit case.
    None,
    /// One payload with a linked pattern type.
    Value(Box<PatternType>),
    /// A record payload with named, typed fields.
    Fields(Vec<(SmolStr, PatternType)>),
}

/// A type at one pattern position. Its optional domain refines the storage type.
#[derive(Debug, Clone, PartialEq)]
pub struct PatternType {
    /// Runtime representation and nullability.
    pub ty: ExprType,
    /// Optional identifier in the linked type graph.
    pub id: Option<TypeId>,
    /// Optional closed match domain for exhaustiveness checking.
    pub domain: Option<MatchDomain>,
}

/// A lexical binding common to all alternatives of an arm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternBinding {
    /// Name visible to the selected arm's expression.
    pub name: SmolStr,
    /// Runtime type of the bound value.
    pub ty: ExprType,
    /// Optional identifier in the linked type graph.
    pub id: Option<TypeId>,
}

/// Normalized alternative, usable as a structural branch identity.
/// Binders and discards are wildcards, and named fields are in name order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum PatternCase {
    /// Matches any value in the scrutinee domain.
    Wildcard,
    /// Matches an exact scalar literal.
    Scalar(UiValue),
    /// Matches a named case by its payload presence.
    Variant {
        /// Unqualified case name.
        name: SmolStr,
        /// Whether the case must carry a payload.
        payload: bool,
    },
    /// Matches a named case and tests its single payload.
    VariantValue {
        /// Unqualified case name.
        name: SmolStr,
        /// Pattern applied to the payload.
        value: Arc<PatternCase>,
    },
    /// Matches a case with a named record payload.
    VariantFields {
        /// Unqualified case name.
        name: SmolStr,
        /// Field names and the patterns applied to their values.
        fields: Arc<[(SmolStr, PatternCase)]>,
    },
    /// Matches one pattern per scrutinee in order.
    Product(Arc<[PatternCase]>),
}

/// A checked arm, with OR alternatives in source order and bindings in name order.
#[derive(Debug, Clone, PartialEq)]
pub struct TypedPattern {
    alternatives: Vec<PatternCase>,
    bindings: Vec<PatternBinding>,
    captures: Vec<Box<[BindingPath]>>,
    arity: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::expr) struct PortablePattern {
    alternatives: Vec<PatternCase>,
    bindings: Vec<SmolStr>,
    captures: Vec<Box<[BindingPath]>>,
}

impl PortablePattern {
    pub(in crate::expr) fn encode(pattern: &TypedPattern) -> Self {
        Self {
            alternatives: pattern.alternatives.clone(),
            bindings: pattern
                .bindings
                .iter()
                .map(|binding| binding.name.clone())
                .collect(),
            captures: pattern.captures.clone(),
        }
    }

    pub(in crate::expr) fn decode(
        &self,
        arity: usize,
        remaining: &mut usize,
        max_bytes: usize,
    ) -> Option<TypedPattern> {
        if !(1..=MAX_MATCH_ARITY).contains(&arity)
            || !(1..=MAX_MATCH_ALTERNATIVES).contains(&self.alternatives.len())
            || self.alternatives.len() != self.captures.len()
        {
            return None;
        }
        *remaining = remaining.checked_sub(self.bindings.len())?;
        if self
            .bindings
            .iter()
            .any(|name| !portable_name(name, max_bytes) || name == "_")
            || self.bindings.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return None;
        }
        for (case, paths) in self.alternatives.iter().zip(&self.captures) {
            let columns = case.columns();
            if columns.len() != arity
                || matches!(case, PatternCase::Product(_)) != (arity > 1)
                || paths.len() != self.bindings.len()
            {
                return None;
            }
            for case in columns {
                case.admit_portable(remaining, max_bytes, 0)?;
            }
            for path in paths {
                *remaining = remaining.checked_sub(1 + path.steps.len())?;
                path.verify(columns)?;
            }
        }
        Some(TypedPattern {
            alternatives: self.alternatives.clone(),
            bindings: self
                .bindings
                .iter()
                .map(|name| PatternBinding {
                    name: name.clone(),
                    ty: ExprType::new(ValueKind::Null, false),
                    id: None,
                })
                .collect(),
            captures: self.captures.clone(),
            arity,
        })
    }
}

fn portable_name(name: &str, max_bytes: usize) -> bool {
    !name.is_empty() && name.len() <= max_bytes
}

/// The alternative and borrowed payload selected from a single scrutinee.
#[derive(Debug, Clone, Copy)]
pub struct PatternSelection<'p, 'v> {
    /// The matching arm alternative.
    pub alternative: &'p PatternCase,
    /// The case payload when the alternative extracts one.
    pub payload: Option<&'v UiValue>,
}

/// The matched discriminants and borrowed values in [`TypedPattern::bindings`] order.
#[derive(Debug, Clone)]
pub struct ProductSelection<'p, 'v> {
    /// The matching product alternative.
    pub alternative: &'p PatternCase,
    /// Bound values in the order declared by the pattern.
    pub values: SmallVec<[&'v UiValue; MAX_MATCH_ARITY]>,
}

impl TypedPattern {
    #[cfg(feature = "source")]
    pub(crate) fn binding_projections(&self) -> impl Iterator<Item = (&str, String)> {
        self.bindings.iter().enumerate().map(|(index, binding)| {
            let mut paths: SmallVec<[_; 4]> =
                self.captures.iter().map(|paths| &paths[index]).collect();
            paths.sort_unstable();
            paths.dedup();
            (binding.name.as_str(), format!("{paths:?}"))
        })
    }

    /// Read the legacy single-scrutinee Pattern CST.
    #[cfg(feature = "source")]
    pub fn parse(node: &SyntaxNode, domain: Option<&MatchDomain>) -> Parsed<Self> {
        Self::parse_with_integer_policy(node, domain, false)
    }

    #[cfg(feature = "source")]
    pub(super) fn parse_with_integer_policy(
        node: &SyntaxNode,
        domain: Option<&MatchDomain>,
        allow_unsuffixed_unsigned: bool,
    ) -> Parsed<Self> {
        let mut column = Column::new(domain);
        column.loose_literals = matches!(domain, Some(MatchDomain::Open { .. }));
        let branches = PatternParser::new(allow_unsuffixed_unsigned, None, &mut |_, _, _| {})
            .pattern(node, column, 0)?;
        Self::finish(node, branches, 1)
    }

    /// Check an arm's patterns against the scrutinee domains in evaluation order.
    #[cfg(feature = "source")]
    pub fn parse_product(
        node: &SyntaxNode,
        domains: &[MatchDomain],
        allow_unsuffixed_unsigned: bool,
    ) -> Parsed<Self> {
        Self::parse_product_with_references(
            node,
            domains,
            allow_unsuffixed_unsigned,
            None,
            &mut |_, _, _| {},
        )
    }

    #[cfg(feature = "source")]
    pub(crate) fn parse_product_with_references(
        node: &SyntaxNode,
        domains: &[MatchDomain],
        allow_unsuffixed_unsigned: bool,
        graph: Option<(&TypeGraph, u32)>,
        variant_reference: &mut dyn FnMut(TextRange, TypeId, &str),
    ) -> Parsed<Self> {
        let arity = domains.len();
        if !(1..=MAX_MATCH_ARITY).contains(&arity) {
            return Err(error(node, MATCH_ARITY));
        }
        let mut parser = PatternParser::new(allow_unsuffixed_unsigned, graph, variant_reference);
        let columns: Columns<'_> = domains
            .iter()
            .map(|domain| Column::new(Some(domain)))
            .collect();
        let mut patterns = if matches!(node.kind(), K::Pattern | K::TuplePattern) {
            smallvec![node.clone()]
        } else {
            node.children()
                .filter(|child| matches!(child.kind(), K::Pattern | K::TuplePattern))
                .collect::<SmallVec<[_; 1]>>()
        }
        .into_iter();
        let first = patterns
            .next()
            .ok_or_else(|| error(node, "expected match pattern"))?;
        let mut branches = Vec::new();
        if first.kind() == K::Pattern {
            if patterns.next().is_some() {
                return Err(error(node, "expected match pattern"));
            }
            if arity == 1 {
                branches = parser.pattern(&first, columns[0], 0)?;
            } else if bare_wildcard(&first) {
                branches.push(Branch::new(PatternCase::Product(
                    vec![PatternCase::Wildcard; arity].into(),
                )));
            } else {
                return Err(error(
                    &first,
                    "multiple scrutinees require a tuple pattern or `_`",
                ));
            }
        } else {
            if arity == 1 {
                return Err(error(&first, "tuple pattern requires multiple scrutinees"));
            }
            for tuple in std::iter::once(first).chain(patterns) {
                let parts: SmallVec<[_; MAX_MATCH_ARITY]> = tuple
                    .children()
                    .filter(|child| child.kind() == K::Pattern)
                    .collect();
                if parts.len() != arity {
                    return Err(error(
                        &tuple,
                        "tuple pattern arity must match the scrutinee count",
                    ));
                }
                let choices = parts
                    .iter()
                    .zip(&columns)
                    .map(|(part, &column)| parser.pattern(part, column, 0))
                    .collect::<Parsed<Vec<_>>>()?;
                for row in parser.expand(&tuple, choices)? {
                    let mut captures = Vec::new();
                    let mut cells = Vec::with_capacity(arity);
                    for (column, mut branch) in row.into_iter().enumerate() {
                        for capture in &mut branch.captures {
                            capture.path.column = column;
                        }
                        captures.extend(branch.captures);
                        cells.push(branch.case);
                    }
                    branches.push(Branch {
                        case: PatternCase::Product(cells.into()),
                        captures,
                    });
                    if branches.len() > MAX_MATCH_ALTERNATIVES {
                        return Err(error(&tuple, ALTERNATIVE_LIMIT));
                    }
                }
            }
        }
        Self::finish(node, branches, arity)
    }

    #[cfg(feature = "source")]
    fn finish(node: &SyntaxNode, branches: Vec<Branch>, arity: usize) -> Parsed<Self> {
        let mut alternatives = Vec::with_capacity(branches.len());
        let mut captures = Vec::with_capacity(branches.len());
        let mut common = Vec::new();
        for mut branch in branches {
            branch.sort_bindings(node)?;
            let types = branch.binding_types();
            if alternatives.is_empty() {
                common.extend(types.map(|(binding, nominal)| (binding.clone(), nominal.clone())));
            } else if !types.eq(common.iter().map(|(binding, nominal)| (binding, nominal))) {
                return Err(error(node, OR_BINDINGS));
            }
            alternatives.push(branch.case);
            captures.push(
                branch
                    .captures
                    .into_iter()
                    .map(|capture| capture.path)
                    .collect(),
            );
        }
        Ok(Self {
            alternatives,
            bindings: common.into_iter().map(|(binding, _)| binding).collect(),
            captures,
            arity,
        })
    }

    /// Returns the alternatives accepted by this pattern.
    pub fn alternatives(&self) -> &[PatternCase] {
        &self.alternatives
    }

    /// Upper bound on the matching and capture work for one attempted arm.
    pub fn comparison_count(&self) -> usize {
        let tests = self.alternatives.iter().fold(0usize, |cost, case| {
            cost.saturating_add(case.comparison_count())
        });
        let captures = self.captures.iter().map(|paths| {
            paths.iter().fold(0usize, |cost, path| {
                cost.saturating_add(path.steps.len().saturating_add(1))
            })
        });
        tests.saturating_add(captures.max().unwrap_or(0))
    }

    /// Returns the declared bindings in evaluation order.
    pub fn bindings(&self) -> &[PatternBinding] {
        &self.bindings
    }

    pub(in crate::expr) fn direct_captures(&self, slot: usize) -> impl Iterator<Item = usize> + '_ {
        self.captures.iter().filter_map(move |paths| {
            let path = paths.get(slot)?;
            path.steps.is_empty().then_some(path.column)
        })
    }

    /// Returns the name and type when the pattern exposes a single binding.
    pub fn binding(&self) -> Option<(&str, ExprType)> {
        let [binding] = self.bindings() else {
            return None;
        };
        Some((binding.name.as_str(), binding.ty))
    }

    /// Returns the first alternative matching the supplied scrutinee.
    pub fn select<'p, 'v>(&'p self, value: &'v UiValue) -> Option<PatternSelection<'p, 'v>> {
        let selection = self.select_product(slice::from_ref(value))?;
        let payload = match selection.values.as_slice() {
            [bound] => Some(*bound),
            _ => selection.alternative.positional_payload(value),
        };
        Some(PatternSelection {
            alternative: selection.alternative,
            payload,
        })
    }

    /// Select the first matching alternative, borrowing lexical values from the scrutinees.
    pub fn select_product<'p, 'v>(
        &'p self,
        values: &'v [UiValue],
    ) -> Option<ProductSelection<'p, 'v>> {
        if values.len() != self.arity {
            return None;
        }
        self.alternatives
            .iter()
            .zip(&self.captures)
            .find_map(|(alternative, captures)| {
                if !alternative
                    .columns()
                    .iter()
                    .zip(values)
                    .all(|(case, value)| case.matches(value))
                {
                    return None;
                }
                Some(ProductSelection {
                    alternative,
                    values: captures
                        .iter()
                        .map(|path| path.read(values))
                        .collect::<Option<_>>()?,
                })
            })
    }

    /// Check legacy arms together, preserving the single-scrutinee diagnostics.
    pub fn validate_match(
        patterns: &[Self],
        domain: Option<&MatchDomain>,
    ) -> Result<(), &'static str> {
        validate(patterns, smallvec![Column::new(domain)], true)
    }

    /// Check ordered arms for usefulness and exhaustive coverage of the product.
    pub fn validate_product(
        patterns: &[Self],
        domains: &[MatchDomain],
    ) -> Result<(), &'static str> {
        if !(1..=MAX_MATCH_ARITY).contains(&domains.len()) {
            return Err(MATCH_ARITY);
        }
        validate(
            patterns,
            domains
                .iter()
                .map(|domain| Column::new(Some(domain)))
                .collect(),
            false,
        )
    }

    #[cfg(feature = "source")]
    pub(crate) fn validate_handler(
        patterns: &[Self],
        domains: &[MatchDomain],
        fallback: bool,
    ) -> Result<(), &'static str> {
        let mut previous = Vec::<&PatternCase>::new();
        let mut budget = Budget(MAX_MATRIX_WORK);
        for pattern in &patterns[..patterns.len() - usize::from(fallback)] {
            for case in pattern.alternatives() {
                for other in &previous {
                    if case.overlaps(other, &mut budget)? {
                        return Err("overlapping match handler patterns");
                    }
                }
                previous.push(case);
            }
        }
        Self::validate_product(patterns, domains)
    }
}

impl PatternCase {
    fn admit_portable(&self, remaining: &mut usize, max_bytes: usize, depth: usize) -> Option<()> {
        if depth > 32 {
            return None;
        }
        *remaining = remaining.checked_sub(1)?;
        match self {
            Self::Wildcard => Some(()),
            Self::Scalar(value) => (crate::expr::wire::portable_literal(value)
                && value.as_str().is_none_or(|value| value.len() <= max_bytes))
            .then_some(()),
            Self::Variant { name, .. } => portable_name(name, max_bytes).then_some(()),
            Self::VariantValue { name, value } if portable_name(name, max_bytes) => {
                value.admit_portable(remaining, max_bytes, depth + 1)
            }
            Self::VariantFields { name, fields } if portable_name(name, max_bytes) => {
                if fields.is_empty() || fields.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
                    return None;
                }
                for (field, case) in fields.iter() {
                    portable_name(field, max_bytes).then_some(())?;
                    case.admit_portable(remaining, max_bytes, depth + 1)?;
                }
                Some(())
            }
            _ => None,
        }
    }

    #[cfg(feature = "source")]
    fn overlaps(&self, other: &Self, budget: &mut Budget) -> Result<bool, &'static str> {
        use PatternCase::*;
        budget.charge(1)?;
        Ok(match (self, other) {
            (Wildcard, _) | (_, Wildcard) => true,
            (Scalar(left), Scalar(right)) => pattern_matches(left, right),
            (
                Variant {
                    name: left,
                    payload: a,
                },
                Variant {
                    name: right,
                    payload: b,
                },
            ) => left == right && a == b,
            (
                Variant {
                    name: left,
                    payload: true,
                },
                VariantValue { name: right, .. },
            )
            | (
                VariantValue { name: left, .. },
                Variant {
                    name: right,
                    payload: true,
                },
            ) => left == right,
            (
                VariantValue {
                    name: left,
                    value: a,
                },
                VariantValue {
                    name: right,
                    value: b,
                },
            ) => left == right && a.overlaps(b, budget)?,
            (
                VariantFields {
                    name: left,
                    fields: a,
                },
                VariantFields {
                    name: right,
                    fields: b,
                },
            ) => {
                if left != right {
                    return Ok(false);
                }
                for ((_, a), (_, b)) in a.iter().zip(b.iter()) {
                    if !a.overlaps(b, budget)? {
                        return Ok(false);
                    }
                }
                true
            }
            (Product(a), Product(b)) => {
                for (a, b) in a.iter().zip(b.iter()) {
                    if !a.overlaps(b, budget)? {
                        return Ok(false);
                    }
                }
                true
            }
            _ => false,
        })
    }

    pub(crate) fn columns(&self) -> &[Self] {
        match self {
            Self::Product(parts) => parts,
            _ => slice::from_ref(self),
        }
    }

    fn positional_payload<'v>(&self, value: &'v UiValue) -> Option<&'v UiValue> {
        match self {
            Self::Variant {
                name,
                payload: true,
            }
            | Self::VariantValue { name, .. } => variant_payload(value, name),
            _ => None,
        }
    }

    fn comparison_count(&self) -> usize {
        match self {
            Self::VariantValue { value, .. } => value.comparison_count().saturating_add(1),
            Self::VariantFields { fields, .. } => fields.iter().fold(1usize, |cost, (_, case)| {
                cost.saturating_add(case.comparison_count())
            }),
            Self::Product(parts) => parts.iter().fold(0usize, |cost, case| {
                cost.saturating_add(case.comparison_count())
            }),
            _ => 1,
        }
    }

    fn matches(&self, value: &UiValue) -> bool {
        match self {
            Self::Wildcard => true,
            Self::Scalar(pattern) => pattern_matches(pattern, value),
            Self::Variant {
                name,
                payload: false,
            } => value.as_str() == Some(name.as_str()),
            Self::Variant { payload: true, .. } => self.positional_payload(value).is_some(),
            Self::VariantValue { value: case, .. } => self
                .positional_payload(value)
                .is_some_and(|payload| case.matches(payload)),
            Self::VariantFields { name, fields } => {
                variant_fields(value, name).is_some_and(|object| {
                    object.len() == fields.len()
                        && fields.iter().all(|(name, case)| {
                            object.get(name).is_some_and(|value| case.matches(value))
                        })
                })
            }
            Self::Product(_) => false,
        }
    }
}

fn variant_payload<'v>(value: &'v UiValue, name: &str) -> Option<&'v UiValue> {
    let object = value.as_object()?;
    (object.len() == 1).then_some(())?;
    object.get(name)
}

fn variant_fields<'v>(value: &'v UiValue, name: &str) -> Option<&'v UiObject> {
    variant_payload(variant_payload(value, name)?, "fields")?.as_object()
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BindingPath {
    column: usize,
    // Steps are stored from the binding outward as recursive cases are built.
    steps: Vec<PayloadStep>,
}

impl BindingPath {
    fn verify(&self, columns: &[PatternCase]) -> Option<()> {
        let mut case = columns.get(self.column)?;
        for (index, step) in self.steps.iter().enumerate().rev() {
            case = match (case, step) {
                // An unconstrained positional payload has no inner pattern node.
                (
                    PatternCase::Variant {
                        name,
                        payload: true,
                    },
                    PayloadStep::Value(step),
                ) if name == step && index == 0 => {
                    return Some(());
                }
                (PatternCase::VariantValue { name, value }, PayloadStep::Value(step))
                    if name == step =>
                {
                    value
                }
                (PatternCase::VariantFields { name, fields }, PayloadStep::Field(step, field))
                    if name == step =>
                {
                    &fields[fields.binary_search_by(|(name, _)| name.cmp(field)).ok()?].1
                }
                _ => return None,
            };
        }
        matches!(case, PatternCase::Wildcard).then_some(())
    }

    fn read<'v>(&self, scrutinees: &'v [UiValue]) -> Option<&'v UiValue> {
        self.steps
            .iter()
            .rev()
            .try_fold(scrutinees.get(self.column)?, |value, step| match step {
                PayloadStep::Value(name) => variant_payload(value, name),
                PayloadStep::Field(case, field) => variant_fields(value, case)?.get(field),
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum PayloadStep {
    Value(SmolStr),
    Field(SmolStr, SmolStr),
}

#[cfg(feature = "source")]
#[derive(Clone)]
struct Capture {
    binding: PatternBinding,
    nominal: Option<SmolStr>,
    path: BindingPath,
}

#[cfg(feature = "source")]
#[derive(Clone)]
struct Branch {
    case: PatternCase,
    captures: Vec<Capture>,
}

#[cfg(feature = "source")]
impl Branch {
    fn new(case: PatternCase) -> Self {
        Self {
            case,
            captures: Vec::new(),
        }
    }

    fn bind(node: &SyntaxNode, name: &str, column: Column<'_>) -> Parsed<Self> {
        let mut branch = Self::new(PatternCase::Wildcard);
        if name != "_" {
            let ty = column
                .binding_type()
                .ok_or_else(|| error(node, "match binding requires a known type"))?;
            branch.captures.push(Capture {
                binding: PatternBinding {
                    name: name.into(),
                    ty,
                    id: column.id,
                },
                nominal: column
                    .id
                    .is_none()
                    .then(|| column.enum_name().map(SmolStr::new))
                    .flatten(),
                path: BindingPath {
                    column: 0,
                    steps: Vec::new(),
                },
            });
        }
        Ok(branch)
    }

    fn add_step(&mut self, step: PayloadStep) {
        for capture in &mut self.captures {
            capture.path.steps.push(step.clone());
        }
    }

    fn sort_bindings(&mut self, node: &SyntaxNode) -> Parsed<()> {
        self.captures
            .sort_unstable_by(|a, b| a.binding.name.cmp(&b.binding.name));
        if self
            .captures
            .windows(2)
            .any(|pair| pair[0].binding.name == pair[1].binding.name)
        {
            return Err(error(node, "duplicate match binding"));
        }
        Ok(())
    }

    fn binding_types(&self) -> impl Iterator<Item = (&PatternBinding, &Option<SmolStr>)> {
        self.captures
            .iter()
            .map(|capture| (&capture.binding, &capture.nominal))
    }
}

#[cfg(feature = "source")]
struct PatternParser<'a> {
    allow_unsuffixed_unsigned: bool,
    budget: Budget,
    graph: Option<(&'a TypeGraph, u32)>,
    variant_reference: &'a mut dyn FnMut(TextRange, TypeId, &str),
}

#[cfg(feature = "source")]
impl<'a> PatternParser<'a> {
    fn new(
        allow_unsuffixed_unsigned: bool,
        graph: Option<(&'a TypeGraph, u32)>,
        variant_reference: &'a mut dyn FnMut(TextRange, TypeId, &str),
    ) -> Self {
        Self {
            allow_unsuffixed_unsigned,
            budget: Budget(MAX_PATTERN_WORK),
            graph,
            variant_reference,
        }
    }

    fn charge(&mut self, node: &SyntaxNode, work: usize) -> Parsed<()> {
        self.budget
            .charge(work)
            .map_err(|_| error(node, "Match pattern size limit exceeded"))
    }

    fn pattern(
        &mut self,
        node: &SyntaxNode,
        column: Column<'_>,
        depth: usize,
    ) -> Parsed<Vec<Branch>> {
        if depth == MAX_PATTERN_DEPTH {
            return Err(error(node, "Match pattern depth limit exceeded"));
        }
        let mut branches = Vec::new();
        for case in node.children().filter(|case| case.kind() == K::Case) {
            self.charge(&case, 1)?;
            let mut alternatives = self.case(&case, column, depth)?;
            if branches.len() + alternatives.len() > MAX_MATCH_ALTERNATIVES {
                return Err(error(&case, ALTERNATIVE_LIMIT));
            }
            for alternative in &mut alternatives {
                alternative.sort_bindings(&case)?;
            }
            if let Some(first) = branches.first().or_else(|| alternatives.first())
                && alternatives
                    .iter()
                    .any(|branch| !first.binding_types().eq(branch.binding_types()))
            {
                return Err(error(&case, OR_BINDINGS));
            }
            branches.extend(alternatives);
        }
        if branches.is_empty() {
            return Err(error(node, "expected match pattern"));
        }
        Ok(branches)
    }

    fn case(&mut self, node: &SyntaxNode, column: Column<'_>, depth: usize) -> Parsed<Vec<Branch>> {
        let invalid = || error(node, "invalid enum pattern");
        if node.children().any(|child| child.kind() == K::Name) {
            let full = canonical_name(node)?;
            let qualified = full.rsplit_once("::");
            let qualifier_matches = |qualifier| {
                self.graph.zip(column.id).map_or_else(
                    || column.enum_name() == Some(qualifier),
                    |((graph, file), id)| graph.pattern_qualifier(file, id, qualifier),
                )
            };
            let label = match qualified {
                Some((qualifier, label)) if qualifier_matches(qualifier) => label,
                Some(_) => return Err(invalid()),
                None => &full,
            };
            let parenthesized = tokens(node).any(|token| token.kind() == K::LParen);
            if let Some(payload) = column.variant(label) {
                if let Some(ty) = column.id {
                    (self.variant_reference)(node.range(), ty, label);
                }
                return self.variant(node, label, payload, parenthesized, depth);
            }
            if qualified.is_none() && !parenthesized && bindable(label) {
                return Ok(vec![Branch::bind(node, label, column)?]);
            }
            return Err(invalid());
        }
        if let Ok(token) = ident(node) {
            let name = token.text();
            if name == "_" || name.strip_prefix('_').is_some_and(value_name) {
                return Ok(vec![Branch::bind(node, name, column)?]);
            }
        }
        let value = scalar(node, self.allow_unsuffixed_unsigned)?;
        if !self.graph.zip(column.id).map_or_else(
            || column.accepts_literal(&value),
            |((graph, _), id)| graph.pattern_literal(id, node, &value),
        ) {
            return Err(error(node, "pattern is outside the match domain"));
        }
        Ok(vec![Branch::new(PatternCase::Scalar(value))])
    }

    fn variant(
        &mut self,
        node: &SyntaxNode,
        label: &str,
        payload: Payload<'_>,
        parenthesized: bool,
        depth: usize,
    ) -> Parsed<Vec<Branch>> {
        let invalid = || error(node, "invalid enum pattern");
        let name = SmolStr::new(label);
        if matches!(payload, Payload::None) {
            return if parenthesized {
                Err(invalid())
            } else {
                Ok(vec![Branch::new(PatternCase::Variant {
                    name,
                    payload: false,
                })])
            };
        }
        if !parenthesized {
            return Err(invalid());
        }
        let mut args = node.children().filter(|child| child.kind() == K::PatArg);
        if let Payload::Fields(fields) = payload {
            return self.fields(node, name, fields, args, depth + 1);
        }
        let column = payload.positional_column().ok_or_else(invalid)?;
        let choices = if matches!(payload, Payload::Legacy(_))
            && let Some(binder) = Case::cast(node.clone())
                .and_then(|case| case.payload_binder())
                .filter(|binder| binder.text() == "_" || bindable(binder.text()))
        {
            vec![Branch::bind(node, binder.text(), column)?]
        } else {
            let arg = args.next().ok_or_else(invalid)?;
            if args.next().is_some()
                || tokens(&arg).any(|token| matches!(token.kind(), K::Colon | K::Ellipsis))
            {
                return Err(invalid());
            }
            let pattern = arg
                .children()
                .find(|child| child.kind() == K::Pattern)
                .ok_or_else(invalid)?;
            self.pattern(&pattern, column, depth + 1)?
        };
        Ok(choices
            .into_iter()
            .map(|mut choice| {
                choice.add_step(PayloadStep::Value(name.clone()));
                choice.case = if matches!(choice.case, PatternCase::Wildcard) {
                    PatternCase::Variant {
                        name: name.clone(),
                        payload: true,
                    }
                } else {
                    PatternCase::VariantValue {
                        name: name.clone(),
                        value: Arc::new(choice.case),
                    }
                };
                choice
            })
            .collect())
    }

    fn fields(
        &mut self,
        node: &SyntaxNode,
        case: SmolStr,
        fields: &[(SmolStr, PatternType)],
        args: impl Iterator<Item = SyntaxNode>,
        depth: usize,
    ) -> Parsed<Vec<Branch>> {
        self.charge(node, fields.len())?;
        let mut args = args.peekable();
        let mut choices = FxHashMap::default();
        let declared: FxHashMap<_, _> = fields
            .iter()
            .map(|(name, ty)| (name.as_str(), ty))
            .collect();
        let mut rest = false;
        while let Some(arg) = args.next() {
            if tokens(&arg).any(|token| token.kind() == K::Ellipsis) {
                if args.peek().is_some() {
                    return Err(error(&arg, "rest pattern must be the final argument"));
                }
                rest = true;
                break;
            }
            let pattern = arg
                .children()
                .find(|child| child.kind() == K::Pattern)
                .ok_or_else(|| error(&arg, "expected enum payload field pattern"))?;
            let explicit = tokens(&arg).any(|token| token.kind() == K::Colon);
            if !explicit && choices.is_empty() && args.peek().is_none() && bare_wildcard(&pattern) {
                rest = true;
                break;
            }
            let name = if explicit {
                SmolStr::new(ident(&arg)?.text())
            } else {
                let name = single_case(&pattern)
                    .and_then(|case| {
                        canonical_name(&case).ok().filter(|name| {
                            bindable(name) && !tokens(&case).any(|token| token.kind() == K::LParen)
                        })
                    })
                    .ok_or_else(|| error(&arg, "named enum payload requires a field pattern"))?;
                SmolStr::new(name)
            };
            let ty = declared
                .get(name.as_str())
                .ok_or_else(|| error(&arg, "unknown enum payload field"))?;
            if choices.contains_key(&name) {
                return Err(error(&arg, "duplicate enum payload field pattern"));
            }
            let column = Column::typed(ty);
            let checked = if explicit {
                self.pattern(&pattern, column, depth)?
            } else {
                vec![Branch::bind(&pattern, &name, column)?]
            };
            choices.insert(name, checked);
        }
        if !rest && choices.len() != fields.len() {
            return Err(error(
                node,
                "missing enum payload field pattern (use `...` to ignore remaining fields)",
            ));
        }
        let fields = fields_by_name(fields);
        let patterns = fields
            .iter()
            .map(|(name, _)| {
                choices
                    .remove(name)
                    .unwrap_or_else(|| vec![Branch::new(PatternCase::Wildcard)])
            })
            .collect();
        Ok(self
            .expand(node, patterns)?
            .into_iter()
            .map(|row| {
                let mut captures = Vec::new();
                let fields = fields
                    .iter()
                    .zip(row)
                    .map(|((field, _), mut branch)| {
                        branch.add_step(PayloadStep::Field(case.clone(), field.clone()));
                        captures.extend(branch.captures);
                        (field.clone(), branch.case)
                    })
                    .collect();
                Branch {
                    case: PatternCase::VariantFields {
                        name: case.clone(),
                        fields,
                    },
                    captures,
                }
            })
            .collect())
    }

    fn expand(&mut self, node: &SyntaxNode, columns: Vec<Vec<Branch>>) -> Parsed<Vec<Vec<Branch>>> {
        let count = columns
            .iter()
            .try_fold(1usize, |count, choices| {
                count
                    .checked_mul(choices.len())
                    .filter(|&count| count <= MAX_MATCH_ALTERNATIVES)
            })
            .ok_or_else(|| error(node, ALTERNATIVE_LIMIT))?;
        self.charge(node, count.saturating_mul(columns.len()))?;

        let mut rows = vec![Vec::with_capacity(columns.len())];
        for mut choices in columns {
            if choices.len() == 1 {
                let choice = choices.remove(0);
                for row in &mut rows {
                    row.push(choice.clone());
                }
            } else {
                let mut expanded = Vec::with_capacity(rows.len() * choices.len());
                for row in rows {
                    for choice in &choices {
                        let mut next = row.clone();
                        next.push(choice.clone());
                        expanded.push(next);
                    }
                }
                rows = expanded;
            }
        }
        Ok(rows)
    }
}

#[cfg(feature = "source")]
fn single_case(node: &SyntaxNode) -> Option<SyntaxNode> {
    if tokens(node).any(|token| token.kind() == K::Pipe) {
        return None;
    }
    let mut cases = node.children().filter(|child| child.kind() == K::Case);
    let case = cases.next()?;
    cases.next().is_none().then_some(case)
}

#[cfg(feature = "source")]
fn bare_wildcard(node: &SyntaxNode) -> bool {
    single_case(node).is_some_and(|case| {
        let mut parts = tokens(&case);
        parts.next().is_some_and(|token| token.text() == "_") && parts.next().is_none()
    })
}

#[cfg(feature = "source")]
fn bindable(name: &str) -> bool {
    value_name(name) && !matches!(name, "true" | "false" | "null" | "auto" | "let" | "match")
}

#[cfg(feature = "source")]
fn value_name(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name.split('_').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn fields_by_name(fields: &[(SmolStr, PatternType)]) -> Vec<&(SmolStr, PatternType)> {
    let mut fields: Vec<_> = fields.iter().collect();
    fields.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    fields
}

#[derive(Clone, Copy, Default)]
struct Column<'a> {
    domain: Option<&'a MatchDomain>,
    ty: Option<ExprType>,
    id: Option<TypeId>,
    // Legacy compiled expressions allowed open-domain literal comparisons at any kind.
    #[cfg(feature = "source")]
    loose_literals: bool,
}

impl<'a> Column<'a> {
    fn new(domain: Option<&'a MatchDomain>) -> Self {
        Self {
            domain,
            ..Self::default()
        }
        .unlinked()
    }

    fn typed(ty: &'a PatternType) -> Self {
        Self {
            domain: ty.domain.as_ref(),
            ty: Some(ty.ty),
            id: ty.id,
            #[cfg(feature = "source")]
            loose_literals: false,
        }
        .unlinked()
    }

    fn unlinked(mut self) -> Self {
        loop {
            match self.domain {
                Some(MatchDomain::Linked(ty)) => {
                    self.ty = self.ty.or(Some(ty.ty));
                    self.id = self.id.or(ty.id);
                    self.domain = ty.domain.as_ref();
                }
                Some(MatchDomain::Shared(domain)) => self.domain = Some(domain),
                _ => return self,
            }
        }
    }

    fn kind(self) -> Option<ExprType> {
        match self.domain {
            Some(MatchDomain::Open { kind, .. }) => *kind,
            _ => self.ty,
        }
    }

    fn nullable(self) -> bool {
        match self.domain {
            Some(
                MatchDomain::Enum { nullable, .. }
                | MatchDomain::TypedEnum { nullable, .. }
                | MatchDomain::Literals { nullable, .. }
                | MatchDomain::Open { nullable, .. },
            ) => *nullable,
            _ => self
                .ty
                .is_none_or(|ty| ty.nullable || ty.kind == ValueKind::Null),
        }
    }

    #[cfg(feature = "source")]
    fn binding_type(self) -> Option<ExprType> {
        if let Some(ty) = self.ty {
            return Some(ty);
        }
        let nullable = self.nullable();
        match self.domain {
            Some(MatchDomain::Enum { cases, .. }) => Some(enum_type(
                cases.iter().all(|case| case.payload.is_none()),
                nullable,
            )),
            Some(MatchDomain::TypedEnum { cases, .. }) => Some(enum_type(
                cases
                    .iter()
                    .all(|(_, payload)| matches!(payload, CasePayload::None)),
                nullable,
            )),
            Some(MatchDomain::Literals { values, .. }) => {
                let mut types = values.iter().map(ExprType::from_value);
                let first = types.next()?;
                let ty = types.try_fold(first, ExprType::unify)?;
                Some(ExprType::new(ty.kind, nullable || ty.nullable))
            }
            _ => self.kind().map(|ty| ExprType::new(ty.kind, nullable)),
        }
    }

    #[cfg(feature = "source")]
    fn enum_name(self) -> Option<&'a str> {
        match self.domain {
            Some(MatchDomain::Enum { name, .. } | MatchDomain::TypedEnum { name, .. }) => {
                Some(name)
            }
            _ => None,
        }
    }

    fn variant(self, label: &str) -> Option<Payload<'a>> {
        match self.domain {
            Some(MatchDomain::Enum { cases, .. }) => cases
                .iter()
                .find(|case| case.name == label)
                .map(|case| Payload::legacy(case.payload)),
            Some(MatchDomain::TypedEnum { cases, .. }) => cases
                .iter()
                .find(|(name, _)| name == label)
                .map(|(_, payload)| Payload::from(payload)),
            _ => None,
        }
    }

    #[cfg(feature = "source")]
    fn accepts_literal(self, value: &UiValue) -> bool {
        if self.loose_literals {
            return true;
        }
        if matches!(value, UiValue::Null) && self.nullable() {
            return true;
        }
        match self.domain {
            Some(MatchDomain::Literals { values, .. }) => values
                .iter()
                .any(|candidate| pattern_matches(candidate, value)),
            Some(MatchDomain::Enum { .. } | MatchDomain::TypedEnum { .. }) => false,
            _ => self.kind().map_or(value != &UiValue::Null, |ty| {
                ty.accepts(ExprType::from_value(value))
                    || ty.kind == ValueKind::F64
                        && matches!(value, UiValue::I64(value) if value.unsigned_abs() <= 1 << 53)
            }),
        }
    }
}

#[cfg(feature = "source")]
fn enum_type(unit_only: bool, nullable: bool) -> ExprType {
    ExprType::new(
        if unit_only {
            ValueKind::Str
        } else {
            ValueKind::Object
        },
        nullable,
    )
}

#[derive(Clone, Copy)]
enum Payload<'a> {
    None,
    Legacy(ExprType),
    Value(&'a PatternType),
    Fields(&'a [(SmolStr, PatternType)]),
}

impl<'a> From<&'a CasePayload> for Payload<'a> {
    fn from(payload: &'a CasePayload) -> Self {
        match payload {
            CasePayload::None => Self::None,
            CasePayload::Value(value) => Self::Value(value),
            CasePayload::Fields(fields) => Self::Fields(fields),
        }
    }
}

impl<'a> Payload<'a> {
    fn legacy(payload: Option<ExprType>) -> Self {
        payload.map_or(Self::None, Self::Legacy)
    }

    fn positional_column(self) -> Option<Column<'a>> {
        match self {
            Self::Legacy(ty) => Some(Column {
                ty: Some(ty),
                ..Column::default()
            }),
            Self::Value(ty) => Some(Column::typed(ty)),
            _ => None,
        }
    }

    fn arity(self) -> usize {
        match self {
            Self::None => 0,
            Self::Legacy(_) | Self::Value(_) => 1,
            Self::Fields(fields) => fields.len(),
        }
    }

    fn columns(self) -> Columns<'a> {
        match self {
            Self::Fields(fields) => fields_by_name(fields)
                .into_iter()
                .map(|(_, ty)| Column::typed(ty))
                .collect(),
            _ => self.positional_column().into_iter().collect(),
        }
    }
}

// These are the constructors yielded by finite built-in domains and by nullable columns.
static ANY: PatternCase = PatternCase::Wildcard;
static NULL: UiValue = UiValue::Null;
static TRUE: UiValue = UiValue::Bool(true);
static FALSE: UiValue = UiValue::Bool(false);
static AUTO: UiValue = UiValue::Length(Length::Auto);

#[derive(Clone, Copy)]
enum Head<'a> {
    Literal(&'a UiValue),
    Variant(&'a str),
}

impl<'a> Head<'a> {
    fn of(case: &'a PatternCase) -> Option<Self> {
        match case {
            PatternCase::Scalar(value) => Some(Self::Literal(value)),
            PatternCase::Variant { name, .. }
            | PatternCase::VariantValue { name, .. }
            | PatternCase::VariantFields { name, .. } => Some(Self::Variant(name)),
            _ => None,
        }
    }

    fn matches(self, other: Self) -> bool {
        match (self, other) {
            (Self::Literal(a), Self::Literal(b)) => pattern_matches(a, b),
            (Self::Variant(a), Self::Variant(b)) => a == b,
            _ => false,
        }
    }
}

impl<'a> Column<'a> {
    fn finite_constructors(
        self,
        budget: &mut Budget,
    ) -> Result<Option<Vec<(Head<'a>, Payload<'a>)>>, &'static str> {
        let mut constructors = match self.domain {
            Some(MatchDomain::Enum { cases, .. }) => {
                budget.charge(cases.len())?;
                cases
                    .iter()
                    .map(|case| (Head::Variant(&case.name), Payload::legacy(case.payload)))
                    .collect::<Vec<_>>()
            }
            Some(MatchDomain::TypedEnum { cases, .. }) => {
                budget.charge(cases.len())?;
                cases
                    .iter()
                    .map(|(name, payload)| (Head::Variant(name), Payload::from(payload)))
                    .collect()
            }
            Some(MatchDomain::Literals { values, .. }) => {
                budget.charge(values.len())?;
                values
                    .iter()
                    .map(|value| (Head::Literal(value), Payload::None))
                    .collect()
            }
            _ => match self.kind() {
                Some(ExprType {
                    kind: ValueKind::Bool,
                    ..
                }) => vec![
                    (Head::Literal(&TRUE), Payload::None),
                    (Head::Literal(&FALSE), Payload::None),
                ],
                Some(ExprType {
                    kind: ValueKind::Null,
                    ..
                }) => vec![(Head::Literal(&NULL), Payload::None)],
                Some(ty) if ty.is_auto() => vec![(Head::Literal(&AUTO), Payload::None)],
                _ => return Ok(None),
            },
        };
        if self.nullable()
            && !constructors
                .iter()
                .any(|(head, _)| matches!(head, Head::Literal(UiValue::Null)))
        {
            constructors.push((Head::Literal(&NULL), Payload::None));
        }
        Ok(Some(constructors))
    }

    fn inhabited(self, budget: &mut Budget, depth: usize) -> Result<bool, &'static str> {
        budget.charge(1)?;
        if depth == MAX_PATTERN_DEPTH {
            return Err("Match pattern depth limit exceeded");
        }
        if self.nullable() {
            return Ok(true);
        }
        let Some(constructors) = self.finite_constructors(budget)? else {
            return Ok(true);
        };
        for (_, payload) in constructors {
            if payload.inhabited(budget, depth + 1)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl Payload<'_> {
    fn inhabited(self, budget: &mut Budget, depth: usize) -> Result<bool, &'static str> {
        budget.charge(self.arity())?;
        for column in self.columns() {
            if !column.inhabited(budget, depth)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

type Row<'a> = SmallVec<[&'a PatternCase; MAX_MATCH_ARITY]>;
type Columns<'a> = SmallVec<[Column<'a>; MAX_MATCH_ARITY]>;

struct Budget(usize);

impl Budget {
    fn charge(&mut self, work: usize) -> Result<(), &'static str> {
        self.0 = self
            .0
            .checked_sub(work)
            .ok_or("Match pattern matrix limit exceeded")?;
        Ok(())
    }
}

fn validate(
    patterns: &[TypedPattern],
    columns: Columns<'_>,
    legacy: bool,
) -> Result<(), &'static str> {
    if patterns
        .iter()
        .map(|pattern| pattern.alternatives.len())
        .sum::<usize>()
        > MAX_MATCH_ALTERNATIVES
    {
        return Err(ALTERNATIVE_LIMIT);
    }
    let mut matrix: Vec<Row<'_>> = Vec::new();
    let mut wildcard = false;
    let mut budget = Budget(MAX_MATRIX_WORK);
    let unreachable = if legacy {
        "overlapping match patterns"
    } else {
        "unreachable match pattern"
    };
    for pattern in patterns {
        if pattern.arity != columns.len() {
            return Err("tuple pattern arity must match the scrutinee count");
        }
        for case in &pattern.alternatives {
            if wildcard {
                return Err("wildcard must be the final match pattern");
            }
            if legacy && matches!(case, PatternCase::Wildcard) {
                if pattern.alternatives.len() != 1 {
                    return Err("wildcard must be a standalone match pattern");
                }
                wildcard = true;
            }
            let row: Row<'_> = case.columns().iter().collect();
            if !wildcard && !useful(&matrix, &row, &columns, &mut budget)? {
                return Err(unreachable);
            }
            matrix.push(row);
        }
    }
    if legacy && wildcard
        || !useful(
            &matrix,
            &smallvec![&ANY; columns.len()],
            &columns,
            &mut budget,
        )?
    {
        Ok(())
    } else {
        Err(NON_EXHAUSTIVE)
    }
}

struct MatrixState<'p, 'd> {
    rows: Vec<Row<'p>>,
    query: Row<'p>,
    columns: Columns<'d>,
}

fn useful<'p, 'd>(
    matrix: &[Row<'p>],
    query: &Row<'p>,
    columns: &Columns<'d>,
    budget: &mut Budget,
) -> Result<bool, &'static str> {
    // Work through specialized matrices on the heap, since payloads can widen
    // a row by more than the number of authored scrutinees.
    budget.charge(matrix.len().saturating_mul(query.len()))?;
    let mut pending = vec![MatrixState {
        rows: matrix.to_vec(),
        query: query.clone(),
        columns: columns.clone(),
    }];
    while let Some(state) = pending.pop() {
        budget.charge(state.rows.len().saturating_mul(state.query.len()))?;
        if state
            .rows
            .iter()
            .any(|row| row.iter().all(|case| matches!(case, PatternCase::Wildcard)))
        {
            continue;
        }
        let Some(&first) = state.query.first() else {
            return Ok(true);
        };
        let column = state.columns[0];
        if let Some(head) = Head::of(first) {
            let payload = match head {
                Head::Variant(name) => column.variant(name).ok_or("invalid enum pattern")?,
                Head::Literal(_) => Payload::None,
            };
            pending.push(state.specialize(head, payload, budget)?);
            continue;
        }
        if let Some(constructors) = column.finite_constructors(budget)? {
            // Where an inhabited constructor is missing, only wildcard rows can cover it.
            // A covered default also covers the same suffix for every present constructor.
            let mut present = Vec::new();
            let mut missing = false;
            for (head, payload) in constructors {
                let mut seen = false;
                for row in &state.rows {
                    budget.charge(1)?;
                    if Head::of(row[0]).is_some_and(|other| head.matches(other)) {
                        seen = true;
                        break;
                    }
                }
                if seen {
                    present.push((head, payload));
                } else if payload.inhabited(budget, 0)? {
                    missing = true;
                    break;
                }
            }
            if !missing {
                for (head, payload) in present {
                    pending.push(state.specialize(head, payload, budget)?);
                }
                continue;
            }
        }
        pending.push(state.default(budget)?);
    }
    Ok(false)
}

impl<'p, 'd> MatrixState<'p, 'd> {
    fn default(mut self, budget: &mut Budget) -> Result<Self, &'static str> {
        budget.charge((self.rows.len() + 2).saturating_mul(self.query.len()))?;
        self.rows.retain_mut(|row| {
            if matches!(row[0], PatternCase::Wildcard) {
                row.remove(0);
                true
            } else {
                false
            }
        });
        self.query.remove(0);
        self.columns.remove(0);
        Ok(self)
    }

    fn specialize(
        &self,
        head: Head<'_>,
        payload: Payload<'d>,
        budget: &mut Budget,
    ) -> Result<Self, &'static str> {
        let arity = payload.arity();
        let width = self.query.len() + arity;
        budget.charge((self.rows.len() + 2).saturating_mul(width))?;
        let specialize = |row: &Row<'p>| {
            let first = row[0];
            let mut output = Row::new();
            if matches!(first, PatternCase::Wildcard) {
                output.resize(arity, &ANY);
            } else if Head::of(first).is_some_and(|other| head.matches(other)) {
                match first {
                    PatternCase::Variant { payload: true, .. } => output.push(&ANY),
                    PatternCase::VariantValue { value, .. } => output.push(value),
                    PatternCase::VariantFields { fields, .. } => {
                        output.extend(fields.iter().map(|(_, case)| case))
                    }
                    _ => {}
                }
            } else {
                return None;
            }
            if output.len() != arity {
                return None;
            }
            output.extend_from_slice(&row[1..]);
            Some(output)
        };
        let query = specialize(&self.query).ok_or("invalid enum pattern")?;
        let mut columns = payload.columns();
        columns.extend_from_slice(&self.columns[1..]);
        Ok(Self {
            rows: self.rows.iter().filter_map(specialize).collect(),
            query,
            columns,
        })
    }
}

#[cfg(all(test, feature = "source"))]
mod tests {
    use super::*;
    use fret_syntax::parse_expr;

    fn open(kind: ValueKind, nullable: bool) -> MatchDomain {
        MatchDomain::Open {
            kind: Some(ExprType::new(kind, nullable)),
            nullable,
        }
    }

    fn arms(source: &str, domains: &[MatchDomain]) -> Vec<TypedPattern> {
        let tree = parse_expr(source);
        assert!(
            tree.diagnostics().is_empty(),
            "{source}: {:?}",
            tree.diagnostics()
        );
        tree.root()
            .descendants()
            .filter(|node| node.kind() == K::ValueArm)
            .map(|arm| TypedPattern::parse_product(&arm, domains, false).unwrap())
            .collect()
    }

    fn reject(source: &str, domains: &[MatchDomain], message: &str) {
        let tree = parse_expr(source);
        let arm = tree
            .root()
            .descendants()
            .find(|node| node.kind() == K::ValueArm)
            .unwrap();
        assert_eq!(
            TypedPattern::parse_product(&arm, domains, false)
                .unwrap_err()
                .message,
            message,
            "{source}"
        );
    }

    fn object(fields: &[(&str, UiValue)]) -> UiValue {
        UiValue::Object(Arc::new(
            fields
                .iter()
                .map(|(name, value)| ((*name).into(), value.clone()))
                .collect(),
        ))
    }

    fn ty(kind: ValueKind, domain: Option<MatchDomain>) -> PatternType {
        PatternType {
            ty: ExprType::new(kind, false),
            id: None,
            domain,
        }
    }

    #[test]
    fn product_matrix_tracks_coverage_across_columns() {
        let domains = [open(ValueKind::Bool, false), open(ValueKind::Bool, false)];
        let diagonal = arms(
            "match (x, y) { (true, true) | (false, false) => 0 }",
            &domains,
        );
        assert_eq!(
            TypedPattern::validate_product(&diagonal, &domains),
            Err(NON_EXHAUSTIVE)
        );

        let rows = arms(
            "match (x, y) { (true, _) => 0, (_, true) => 1, _ => 2 }",
            &domains,
        );
        assert_eq!(TypedPattern::validate_product(&rows, &domains), Ok(()));
        assert!(
            rows[0]
                .select_product(&[true.into(), true.into()])
                .is_some()
        );
        assert!(
            rows[1]
                .select_product(&[false.into(), true.into()])
                .is_some()
        );

        let unreachable = arms(
            "match (x, y) { (_, true) | (_, false) => 0, (false, _) => 1 }",
            &domains,
        );
        assert_eq!(
            TypedPattern::validate_product(&unreachable, &domains),
            Err("unreachable match pattern")
        );
        let fallback = arms("match (x, y) { (_, _) => 0 }", &domains);
        assert_eq!(rows[2].alternatives(), fallback[0].alternatives());
    }

    #[test]
    fn wildcard_or_alternatives_use_matrix_coverage_in_the_product_api() {
        let domains = [open(ValueKind::Bool, false)];
        let rows = arms("match (x) { true | _ => 0 }", &domains);
        assert_eq!(TypedPattern::validate_product(&rows, &domains), Ok(()));
        assert_eq!(
            TypedPattern::validate_match(&rows, domains.first()),
            Err("wildcard must be a standalone match pattern")
        );
        let rows = arms("match (x) { _ | true => 0 }", &domains);
        assert_eq!(
            TypedPattern::validate_product(&rows, &domains),
            Err("unreachable match pattern")
        );
    }

    #[test]
    fn nullable_and_open_product_domains_have_distinct_default_columns() {
        let domains = [open(ValueKind::Bool, true), open(ValueKind::Str, false)];
        let rows = arms(
            r#"match (x, y) { (true | false, _) => 0, (null, "string") => 1 }"#,
            &domains,
        );
        assert_eq!(
            TypedPattern::validate_product(&rows, &domains),
            Err(NON_EXHAUSTIVE)
        );
        let rows = arms(
            "match (x, y) { (true | false, _) => 0, (null, _) => 1 }",
            &domains,
        );
        assert_eq!(TypedPattern::validate_product(&rows, &domains), Ok(()));
        reject(
            "match (x, y) { (true, null) => 0 }",
            &domains,
            "pattern is outside the match domain",
        );
    }

    #[test]
    fn linked_size_matches_auto_and_length_literals() {
        let length = open(ValueKind::Length, false);
        let domains = [MatchDomain::Open {
            kind: Some(ExprType::size(false)),
            nullable: false,
        }];
        let rows = arms("match (x) { auto => 0, 10px => 1, _ => 2 }", &domains);
        assert_eq!(TypedPattern::validate_product(&rows, &domains), Ok(()));
        assert_eq!(
            TypedPattern::validate_product(&rows[..2], &domains),
            Err(NON_EXHAUSTIVE)
        );
        assert!(rows[0].select(&AUTO).is_some());
        assert!(rows[1].select(&UiValue::Length(Length::Px(10.0))).is_some());
        for source in ["match (x) { true => 0 }", "match (x) { 42 => 0 }"] {
            reject(source, &domains, "pattern is outside the match domain");
        }
        reject(
            "match (x) { auto => 0 }",
            &[length],
            "pattern is outside the match domain",
        );
    }

    #[test]
    fn product_matches_the_eight_column_limit() {
        let domains =
            std::array::from_fn::<_, MAX_MATCH_ARITY, _>(|_| open(ValueKind::Bool, false));
        let rows = arms(
            "match (a, b, c, d, e, f, g, h) { (_, _, _, _, _, _, _, last) => 0 }",
            &domains,
        );
        assert_eq!(TypedPattern::validate_product(&rows, &domains), Ok(()));
        assert!(rows[0].select_product(&[]).is_none());
        let mut values = std::array::from_fn::<_, MAX_MATCH_ARITY, _>(|_| UiValue::Bool(false));
        values[MAX_MATCH_ARITY - 1] = true.into();
        let selected = rows[0].select_product(&values).unwrap();
        assert_eq!(selected.values.as_slice(), [&UiValue::Bool(true)]);
        assert!(std::ptr::eq(
            selected.values[0],
            &values[MAX_MATCH_ARITY - 1]
        ));
    }

    #[test]
    fn recursive_enum_payloads_are_specialized_and_borrowed() {
        let phase = MatchDomain::TypedEnum {
            name: "Phase".into(),
            nullable: false,
            cases: vec![
                ("Idle".into(), CasePayload::None),
                (
                    "Active".into(),
                    CasePayload::Value(Box::new(ty(ValueKind::Bool, None))),
                ),
            ],
        };
        let domains = [MatchDomain::TypedEnum {
            name: "Result".into(),
            nullable: true,
            cases: vec![
                (
                    "Ok".into(),
                    CasePayload::Value(Box::new(ty(ValueKind::Object, Some(phase)))),
                ),
                ("failed".into(), CasePayload::None),
            ],
        }];
        let rows = arms(
            "match (x) { Result::Ok(Phase::Active(true)) => 0, Ok(Idle) | failed => 1, null => 2 }",
            &domains,
        );
        assert_eq!(
            TypedPattern::validate_product(&rows, &domains),
            Err(NON_EXHAUSTIVE)
        );
        let rows = arms(
            "match (x) { Result::Ok(Phase::Active(true)) => 0, Ok(Active(_flag)) => 1, Ok(Idle) | failed => 2, null => 3 }",
            &domains,
        );
        assert_eq!(TypedPattern::validate_product(&rows, &domains), Ok(()));
        let value = object(&[("Ok", object(&[("Active", false.into())]))]);
        let selected = rows[1].select_product(slice::from_ref(&value)).unwrap();
        let target = &value.as_object().unwrap()["Ok"].as_object().unwrap()["Active"];
        assert!(std::ptr::eq(selected.values[0], target));
        assert_eq!(rows[1].bindings()[0].name, "_flag");
        assert!(rows[2].select(&"failed".into()).is_some());
        reject(
            "match (x) { Ok(Other::Active(_)) => 0 }",
            &domains,
            "invalid enum pattern",
        );
    }

    #[test]
    fn named_payload_patterns_follow_names_and_normalize_ignored_fields() {
        let domains = [MatchDomain::TypedEnum {
            name: "Drag".into(),
            nullable: false,
            cases: vec![(
                "Drop".into(),
                CasePayload::Fields(vec![
                    ("src".into(), ty(ValueKind::Str, None)),
                    ("dst".into(), ty(ValueKind::Bool, None)),
                ]),
            )],
        }];
        let pattern = |source: &str| arms(source, &domains).remove(0);
        let value = object(&[(
            "Drop",
            object(&[(
                "fields",
                object(&[("src", "S".into()), ("dst", true.into())]),
            )]),
        )]);
        let shorthand = pattern("match (x) { Drop(dst, src) => 0 }");
        let reordered = pattern("match (x) { Drag::Drop(src: src, dst: dst) => 0 }");
        let whole_discard = pattern("match (x) { Drop(_) => 0 }");
        let rest = pattern("match (x) { Drop(src, ...) => 0 }");
        let swapped = pattern("match (x) { Drop(src: dst, dst: src) => 0 }");
        for other in [&reordered, &whole_discard, &rest, &swapped] {
            assert_eq!(shorthand.alternatives(), other.alternatives());
        }
        let bindings: Vec<_> = shorthand
            .bindings()
            .iter()
            .map(|binding| binding.name.as_str())
            .collect();
        assert_eq!(bindings, ["dst", "src"]);
        let selected = shorthand.select_product(slice::from_ref(&value)).unwrap();
        assert_eq!(
            selected.values.as_slice(),
            [&UiValue::Bool(true), &UiValue::from("S")]
        );
        let selected = swapped.select_product(slice::from_ref(&value)).unwrap();
        assert_eq!(
            selected.values.as_slice(),
            [&UiValue::from("S"), &UiValue::Bool(true)]
        );
        assert_eq!(TypedPattern::validate_product(&[rest], &domains), Ok(()));
        let rows = arms(
            "match (x) { Drop(dst: false, ...) => 0, Drop(dst: true, ...) => 1 }",
            &domains,
        );
        assert_eq!(TypedPattern::validate_product(&rows, &domains), Ok(()));
        assert!(rows[1].select(&value).is_some());
        assert!(
            whole_discard
                .select(&object(&[(
                    "Drop",
                    object(&[("src", "S".into()), ("dst", "D".into())])
                )]))
                .is_none()
        );

        for (source, message) in [
            (
                r#"match (x) { Drop("a", "b") => 0 }"#,
                "named enum payload requires a field pattern",
            ),
            (
                "match (x) { Drop(src, src: _) => 0 }",
                "duplicate enum payload field pattern",
            ),
            (
                "match (x) { Drop(src) => 0 }",
                "missing enum payload field pattern (use `...` to ignore remaining fields)",
            ),
            (
                "match (x) { Drop(..., src) => 0 }",
                "rest pattern must be the final argument",
            ),
            (
                "match (x) { Drop(unknown, ...) => 0 }",
                "unknown enum payload field",
            ),
        ] {
            reject(source, &domains, message);
        }
    }

    #[test]
    fn product_or_binders_require_the_same_nominal_type() {
        let source = "@fret(1)
struct Left { v: Int }
struct Right { v: Int }
extern left: Left
extern right: Right
template Main { box {} }
";
        let blueprint = crate::parse_blueprint(source).unwrap();
        let compiled = blueprint.clone().compile(&[]).unwrap();
        let graph = compiled.type_graph();
        let ids: Vec<_> = blueprint
            .declarations
            .iter()
            .filter(|decl| decl.tag == "extern")
            .map(|decl| graph.declaration_type(decl.span).unwrap())
            .collect();
        assert_eq!(ids.len(), 2);
        let left = MatchDomain::Linked(Box::new(PatternType {
            id: Some(ids[0]),
            ..ty(ValueKind::Object, None)
        }));
        let right = MatchDomain::Linked(Box::new(PatternType {
            id: Some(ids[1]),
            ..ty(ValueKind::Object, None)
        }));
        reject(
            "match (a, b) { (x, _) | (_, x) => 0 }",
            &[left.clone(), right],
            OR_BINDINGS,
        );
        reject(
            "match (a, b) { (x, x) => 0 }",
            &[left.clone(), left.clone()],
            "duplicate match binding",
        );
        let rows = arms("match (a, b) { (_, x) => 0 }", &[left.clone(), left]);
        assert_eq!(rows[0].bindings()[0].id, Some(ids[0]));
    }

    #[test]
    fn destructuring_requires_the_correct_arity_and_caps_or_expansion() {
        let bools = open(ValueKind::Bool, false);
        reject(
            "match (x) { (_) => 0 }",
            slice::from_ref(&bools),
            "tuple pattern requires multiple scrutinees",
        );
        reject(
            "match (x, y) { (_, _, _) => 0 }",
            &[bools.clone(), bools.clone()],
            "tuple pattern arity must match the scrutinee count",
        );
        reject(
            "match (x, y) { value => 0 }",
            &[bools.clone(), bools.clone()],
            "multiple scrutinees require a tuple pattern or `_`",
        );
        reject("match (x) { _ => 0 }", &vec![bools.clone(); 9], MATCH_ARITY);
        reject("match (x) { _ => 0 }", &[], MATCH_ARITY);
        let values = [open(ValueKind::I64, false), open(ValueKind::I64, false)];
        let alternatives = (0..33)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(" |");
        reject(
            &format!("match (x, y) {{ ({alternatives}, {alternatives}) => 0 }}"),
            &values,
            ALTERNATIVE_LIMIT,
        );
    }
}
