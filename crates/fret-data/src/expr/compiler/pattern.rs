use super::{ExprType, UiValue, ValueKind, pattern_matches};
use crate::{schema::TypeId, value::UiObject};
use fret_core::layout::Length;
use serde::{Deserialize, Serialize};
use smallvec::{SmallVec, smallvec};
use smol_str::SmolStr;
use std::{slice, sync::Arc};

const MAX_MATCH_ARITY: usize = 8;
const MAX_MATCH_ALTERNATIVES: usize = 1024;
const MAX_PATTERN_DEPTH: usize = 128;
const MAX_MATRIX_WORK: usize = 16 * 1024 * 1024;
const ALTERNATIVE_LIMIT: &str = "Match alternative limit exceeded";
const MATCH_ARITY: &str = "match requires one to eight scrutinees";
const NON_EXHAUSTIVE: &str = "Match requires an exhaustive set of patterns";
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
}

impl PatternCase {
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

#[derive(Clone, Copy, Default)]
struct Column<'a> {
    domain: Option<&'a MatchDomain>,
    ty: Option<ExprType>,
    id: Option<TypeId>,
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

fn fields_by_name(fields: &[(SmolStr, PatternType)]) -> Vec<&(SmolStr, PatternType)> {
    let mut fields: Vec<_> = fields.iter().collect();
    fields.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    fields
}
