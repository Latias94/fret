//! Links authored value declarations before the retained compiler consumes their storage kinds.

use std::collections::BTreeMap;

use rustc_hash::{FxHashMap, FxHashSet};

use std::sync::Arc;

use crate::{
    BlueprintEntry as Entry, BlueprintNode as Node, PropExpr, SourceSpan, UiBlueprint, UiValue,
    blueprint::{Diagnostic, Parsed, SpanCheck, invalid, need},
};

#[cfg(feature = "source")]
use super::source::{
    aliases, bindable, child, children, compact, expressions, has_token, material, output_cycles,
    strings, tokens,
};
use crate::{
    ValueKind,
    action_wire::MAX_WIRE_DEPTH,
    expr::{EnumCase, ExprType, MatchDomain, TypedPattern},
    patch::CustomTagSpec,
};
#[cfg(feature = "source")]
use crate::{
    blueprint::parameter_name,
    expr::{
        CasePayload, CompiledExpr, ExprOptions, ExpressionScope, LinkContext, PathAccess,
        PathAccessError, PatternType, index_key_error, parse_body,
    },
};
use fret_core::layout::Length;
#[cfg(feature = "source")]
use fret_syntax::{SyntaxKind as K, SyntaxNode, TextRange};
use smol_str::SmolStr;

#[cfg(feature = "source")]
mod source;
#[cfg(feature = "source")]
use source::TagArguments;
#[cfg(feature = "source")]
pub(crate) use source::link;
#[cfg(feature = "source")]
pub(super) use source::{entry_body, literal_unit};

mod portable;
pub(crate) use portable::link as portable_link;
mod wire;
pub(crate) use wire::{WireNominal, WireType};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ContextId(pub(crate) u32);

pub(crate) fn context_id(node: &Node) -> Option<ContextId> {
    let PropExpr::Literal(UiValue::U64(value)) = node.prop("@context-id")?.value else {
        return None;
    };
    Some(ContextId(u32::try_from(value).ok()?))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
/// Opaque type identifier scoped to one linked type graph.
pub struct TypeId(usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FactId(usize);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
/// A linked `.fret` type and its author-facing shape.
pub enum Type {
    /// A named scalar with its runtime representation.
    Scalar(SmolStr, ValueKind),
    /// A generic dynamically represented value.
    Value,
    /// A stable row identifier.
    RowKey,
    /// A lexical reference to an authored node handle.
    NodeRef,
    /// A homogeneous list of values of the identified type.
    List(TypeId),
    /// A homogeneous map with the identified value type.
    Map(TypeId),
    /// A structural record of named fields.
    Record(Vec<(SmolStr, TypeId)>),
    /// Named fields used as a case payload.
    PayloadFields(Vec<(SmolStr, TypeId)>),
    /// The `auto` layout value.
    Auto,
    /// An authored layout size.
    Size,
    /// A grid track size.
    TrackSize,
    /// A type that also admits null.
    Nullable(TypeId),
    /// An application action with its optional payload type.
    Action(Option<TypeId>),
    /// A closed union of string literals.
    Union(Vec<SmolStr>),
    /// An index into the nominal declaration table of the linked graph.
    Nominal(usize),
    /// The consensus projection of a reflected channel.
    Consensus(TypeId),
}

#[derive(Clone, Debug)]
/// Declared members of a linked nominal type.
pub enum Members {
    /// Case names with optional payload types.
    Enum(Vec<(SmolStr, Option<TypeId>)>),
    /// Tag field and named payload types of a discriminated union.
    Tagged(SmolStr, Vec<(SmolStr, TypeId)>),
    /// Each field carries its name, type and requiredness.
    Struct(Vec<(SmolStr, TypeId, bool)>),
}

/// Immutable linked value types scoped to one compiled module and its registrations.
#[derive(Debug, Default)]
pub struct TypeGraph {
    types: Vec<Type>,
    nominal: Vec<(SmolStr, Members)>,
    nominal_modules: FxHashMap<usize, SmolStr>,
    nominal_qualified: FxHashMap<usize, SmolStr>,
    nominal_arguments: FxHashMap<usize, Vec<TypeId>>,
    #[cfg(feature = "source")]
    generic_qualifiers: FxHashMap<(u32, SmolStr), (usize, bool)>,
    #[cfg(feature = "source")]
    generic_origins: FxHashMap<TypeId, usize>,
    declarations: FxHashMap<SourceSpan, TypeId>,
    event_codecs: FxHashMap<SourceSpan, crate::action_wire::WireCodec>,
    facts: FxHashMap<(u32, SmolStr), (FactId, TypeId)>,
    #[cfg(feature = "source")]
    value_patterns: FxHashMap<(SourceSpan, TextRange), TypedPattern>,
    type_names: FxHashMap<(u32, SmolStr), (TypeId, bool)>,
    #[cfg(feature = "source")]
    constructors: FxHashMap<(SourceSpan, TextRange), (SmolStr, bool)>,
    #[cfg(feature = "source")]
    action_values: FxHashMap<(SourceSpan, TextRange), SmolStr>,
    patterns: FxHashMap<SourceSpan, TypedPattern>,
    match_columns: FxHashMap<SourceSpan, Vec<Option<TypeId>>>,
    material_layouts: FxHashMap<SmolStr, crate::asset::material::MaterialLayoutDigest>,
    controller_outputs: FxHashMap<(SourceSpan, SmolStr), TypeId>,
    #[cfg(feature = "source")]
    constants: FxHashMap<(u32, SmolStr), (UiValue, bool)>,
    #[cfg(feature = "source")]
    functions: FxHashMap<(u32, SmolStr), (Arc<ExpressionScope>, bool)>,
    #[cfg(feature = "source")]
    generic_calls: FxHashMap<(SourceSpan, TextRange), Arc<ExpressionScope>>,
    #[cfg(feature = "source")]
    generic_defaults: FxHashMap<(SourceSpan, TextRange), Vec<(SmolStr, UiValue)>>,
    authored_spans: BTreeMap<(u32, usize), SourceSpan>,
    context_defaults: Vec<Option<UiValue>>,
    #[cfg(feature = "source")]
    module_scopes: Arc<[crate::asset::ModuleScope]>,
    #[cfg(feature = "source")]
    expr_types: FxHashMap<(SourceSpan, TextRange), TypeId>,
    warnings: Vec<Diagnostic>,
}

#[derive(Clone, Debug)]
pub(crate) struct LinkedType {
    pub(crate) graph: Arc<TypeGraph>,
    pub(crate) id: TypeId,
}

impl PartialEq for LinkedType {
    fn eq(&self, other: &Self) -> bool {
        self.graph.same(self.id, &other.graph, other.id)
    }
}
impl Eq for LinkedType {}

impl LinkedType {
    pub(crate) fn accepts(&self, value: &UiValue) -> bool {
        self.graph.accepts(self.id, value, 0)
    }

    pub(crate) fn storage(&self) -> (Option<ValueKind>, bool) {
        let (name, nullable) = self.graph.storage(self.id);
        (ValueKind::named(name), nullable)
    }

    pub(crate) fn is_row_key(&self) -> bool {
        self.graph.types[self.graph.nonnull(self.id).0] == Type::RowKey
    }

    pub(crate) fn accepts_kind(&self, kind: ValueKind) -> bool {
        self.graph.accepts_kind(self.id, kind)
    }

    pub(crate) fn assignable_to(&self, expected: &Self) -> bool {
        self == expected
            || std::ptr::eq(self.graph.as_ref(), expected.graph.as_ref())
                && self.graph.assignable(self.id, expected.id)
    }

    pub(crate) fn list_item(&self) -> Option<Self> {
        let Type::List(id) = *self.graph.get_type(self.id)? else {
            return None;
        };
        Some(Self {
            graph: Arc::clone(&self.graph),
            id,
        })
    }

    pub(crate) fn accepts_list_item(&self, value: &UiValue) -> bool {
        match self.graph.types[self.graph.nonnull(self.id).0] {
            Type::List(item) => self.graph.accepts(item, value, 1),
            Type::Value | Type::Scalar(_, ValueKind::List) => {
                crate::action_wire::valid_dynamic_payload(value, 1)
            }
            _ => false,
        }
    }

    pub(crate) fn member(&self, name: &str) -> Option<Self> {
        Some(Self {
            graph: Arc::clone(&self.graph),
            id: self.graph.member_type(self.id, name)?,
        })
    }

    pub(crate) fn field(&self, name: &str) -> Option<Self> {
        let Type::PayloadFields(fields) = self.graph.get_type(self.id)? else {
            return None;
        };
        let &(_, id) = fields.iter().find(|(field, _)| field == name)?;
        Some(Self {
            graph: Arc::clone(&self.graph),
            id,
        })
    }

    pub(crate) fn contains_node_ref(&self) -> bool {
        let mut pending = vec![self.id];
        let mut seen = FxHashSet::default();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            match &self.graph.types[id.0] {
                Type::NodeRef => return true,
                Type::List(item)
                | Type::Map(item)
                | Type::Nullable(item)
                | Type::Consensus(item) => {
                    pending.push(*item);
                }
                Type::Nominal(index) => pending.extend(member_types(&self.graph.nominal[*index].1)),
                Type::PayloadFields(fields) | Type::Record(fields) => {
                    pending.extend(fields.iter().map(|(_, ty)| *ty))
                }
                _ => {}
            }
        }
        false
    }

    pub(crate) fn contains_nominal(&self) -> bool {
        self.graph
            .type_contains(self.id, |ty| matches!(ty, Type::Nominal(_)))
    }
}

impl TypeGraph {
    /// Non-fatal source diagnostics emitted while linking this module.
    pub fn warnings(&self) -> &[Diagnostic] {
        &self.warnings
    }

    pub(crate) fn authored_span(&self, span: SourceSpan) -> SourceSpan {
        if let Some((&(file, start), authored)) = self
            .authored_spans
            .range(..=(span.file_id, span.start))
            .next_back()
            && file == span.file_id
        {
            let offset = span.start - start;
            if offset <= authored.len && span.len <= authored.len - offset {
                return SourceSpan {
                    start: authored.start + offset,
                    ..span
                };
            }
        }
        span
    }

    pub(crate) fn context_default(&self, id: ContextId) -> Option<&UiValue> {
        self.context_defaults.get(id.0 as usize)?.as_ref()
    }

    /// Returns the linked type of a declaration, including its source projection.
    pub fn declaration_type(&self, span: SourceSpan) -> Option<TypeId> {
        self.declarations.get(&span).copied()
    }

    /// Resolves an ID obtained from this graph.
    pub fn get_type(&self, id: TypeId) -> Option<&Type> {
        self.types.get(id.0)
    }

    /// Returns the name and members of a nominal record or enum in this graph.
    pub fn nominal_type(&self, id: TypeId) -> Option<(&str, &Members)> {
        let Type::Nominal(index) = self.get_type(id)? else {
            return None;
        };
        let (name, members) = &self.nominal[*index];
        Some((name, members))
    }

    /// Resolves a module-private style fact in its definition projection.
    pub fn style_fact_type(&self, file: u32, name: &str) -> Option<TypeId> {
        self.fact(file, name).map(|(_, ty)| ty)
    }

    pub(crate) fn accepts_controller_output(
        &self,
        span: SourceSpan,
        name: &str,
        value: &UiValue,
    ) -> bool {
        self.controller_outputs
            .get(&(span, name.into()))
            .is_some_and(|&ty| self.accepts(ty, value, 0))
    }

    pub(crate) fn material_layout(
        &self,
        tag: &str,
    ) -> Option<&crate::asset::material::MaterialLayoutDigest> {
        self.material_layouts.get(tag)
    }

    pub(crate) fn event_codec(&self, span: SourceSpan) -> Option<crate::action_wire::WireCodec> {
        self.event_codecs.get(&span).copied()
    }

    pub(crate) fn get(self: &Arc<Self>, span: SourceSpan) -> Option<LinkedType> {
        Some(LinkedType {
            graph: Arc::clone(self),
            id: self.declaration_type(span)?,
        })
    }

    pub(crate) fn fact(&self, file: u32, name: &str) -> Option<(FactId, TypeId)> {
        self.facts.get(&(file, name.into())).copied()
    }

    pub(crate) fn normalize_fact_value(&self, ty: TypeId, value: &mut UiValue) -> bool {
        if !self.accepts(ty, value, 0) {
            return false;
        }
        if let UiValue::I64(integer) = *value
            && matches!(
                self.types[self.nonnull(ty).0],
                Type::Scalar(_, ValueKind::F64)
            )
        {
            // Type validation already checked that the integer fits exactly.
            *value = UiValue::F64(integer as f64);
        }
        true
    }

    pub(crate) fn pattern(&self, span: SourceSpan) -> Option<&TypedPattern> {
        self.patterns.get(&span)
    }

    pub(crate) fn match_columns(&self, span: SourceSpan) -> &[Option<TypeId>] {
        self.match_columns.get(&span).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn stable_type_name(&self, id: TypeId) -> String {
        let wrap = |name, inner| format!("{name}<{}>", self.stable_type_name(inner));
        match &self.types[id.0] {
            Type::Nominal(index) => {
                let name = self.nominal[*index].0.split('<').next().unwrap_or_default();
                let module = self.nominal_modules.get(index);
                let mut name = format!("{module:?}::{name}");
                if let Some(arguments) = self.nominal_arguments.get(index) {
                    name.push('<');
                    name.push_str(
                        &arguments
                            .iter()
                            .map(|&ty| self.stable_type_name(ty))
                            .collect::<Vec<_>>()
                            .join(","),
                    );
                    name.push('>');
                }
                name
            }
            Type::List(inner) => wrap("List", *inner),
            Type::Map(inner) => wrap("Map", *inner),
            Type::Consensus(inner) => wrap("Consensus", *inner),
            Type::Action(Some(inner)) => wrap("Action", *inner),
            Type::Nullable(inner) => format!("{}?", self.stable_type_name(*inner)),
            _ => self.portable_spelling(id).unwrap_or_default(),
        }
    }

    pub(crate) fn nonnull(&self, id: TypeId) -> TypeId {
        match self.types[id.0] {
            Type::Nullable(inner) => inner,
            _ => id,
        }
    }

    fn opaque(&self, id: TypeId) -> bool {
        matches!(&self.types[self.nonnull(id).0], Type::Scalar(name, _) if name.starts_with(TYPE_PARAMETER))
    }

    pub(crate) fn member_type(&self, id: TypeId, field: &str) -> Option<TypeId> {
        match &self.types[id.0] {
            Type::Nominal(index) => match &self.nominal[*index].1 {
                Members::Struct(fields) => fields
                    .iter()
                    .find_map(|(name, ty, _)| (name == field).then_some(*ty)),
                _ => None,
            },
            Type::Record(fields) | Type::PayloadFields(fields) => fields
                .iter()
                .find_map(|(name, ty)| (name == field).then_some(*ty)),
            _ => None,
        }
    }

    fn has_capability(&self, id: TypeId) -> bool {
        self.type_contains(id, |ty| match ty {
            Type::NodeRef | Type::Action(_) => true,
            Type::Scalar(name, _) => matches!(name.as_str(), "Texture" | "Material"),
            _ => false,
        })
    }

    fn type_contains(&self, id: TypeId, predicate: impl Fn(&Type) -> bool) -> bool {
        let mut pending = vec![id];
        let mut seen = FxHashSet::default();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            let ty = &self.types[id.0];
            if predicate(ty) {
                return true;
            }
            match ty {
                Type::List(inner)
                | Type::Map(inner)
                | Type::Nullable(inner)
                | Type::Consensus(inner) => {
                    pending.push(*inner);
                }
                Type::Nominal(index) => {
                    pending.extend(member_types(&self.nominal[*index].1));
                    pending.extend(
                        self.nominal_arguments
                            .get(index)
                            .into_iter()
                            .flatten()
                            .copied(),
                    );
                }
                Type::PayloadFields(fields) | Type::Record(fields) => {
                    pending.extend(fields.iter().map(|(_, ty)| *ty));
                }
                _ => {}
            }
        }
        false
    }

    fn assignable(&self, actual: TypeId, expected: TypeId) -> bool {
        let base = self.nonnull(expected);
        if self.types[base.0] == Type::Value {
            return true;
        }
        let actual_base = self.nonnull(actual);
        if actual == expected || actual == base {
            return true;
        }
        if expected == base && actual != actual_base {
            return false;
        }
        if self.opaque(actual) || self.opaque(expected) {
            return matches!(&self.types[actual_base.0], Type::Scalar(name, ValueKind::Null) if name == "Null")
                && expected != base;
        }
        match (&self.types[actual_base.0], &self.types[base.0]) {
            (Type::Scalar(_, ValueKind::Null), _) => expected != base,
            (Type::List(actual), Type::List(expected))
            | (Type::Map(actual), Type::Map(expected)) => self.assignable(*actual, *expected),
            (Type::Scalar(_, ValueKind::I64 | ValueKind::U64 | ValueKind::Str), Type::RowKey) => {
                true
            }
            (Type::Scalar(_, ValueKind::I64), Type::Scalar(_, ValueKind::F64)) => true,
            (Type::Scalar(_, ValueKind::Length) | Type::Auto, Type::Size | Type::TrackSize) => true,
            (Type::Size, Type::TrackSize) => true,
            (Type::Union(_), Type::Scalar(name, ValueKind::Str)) => name == "String",
            (Type::Scalar(name, ValueKind::Str), Type::Action(payload)) if name == "String" => {
                payload.is_none_or(|ty| self.types[ty.0] == Type::Value)
            }
            (Type::Record(fields), Type::Map(item)) => {
                fields.iter().all(|(_, ty)| self.assignable(*ty, *item))
            }
            (Type::Record(_), Type::Scalar(_, ValueKind::Object)) => true,
            (Type::Scalar(name, ValueKind::Object), Type::Scalar(expected, ValueKind::Object)) => {
                matches!(name.as_str(), "@prompt" | "@span")
                    && matches!(expected.as_str(), "Object" | "@inline")
                    || name == "@inline" && expected == "Object"
            }
            (Type::Scalar(name, ValueKind::Str), Type::Scalar(expected, ValueKind::Object)) => {
                name == "RichText" && expected == "@inline"
            }
            (Type::Scalar(name, ValueKind::Str), Type::Scalar(expected, ValueKind::Str)) => {
                name == "String" && expected == "RichText"
            }
            _ => false,
        }
    }

    fn same(&self, left: TypeId, other: &Self, right: TypeId) -> bool {
        if std::ptr::eq(self, other) {
            return left == right;
        }
        self.same_inner(left, other, right, &mut FxHashSet::default())
    }

    fn same_inner(
        &self,
        left: TypeId,
        other: &Self,
        right: TypeId,
        visited: &mut FxHashSet<(TypeId, TypeId)>,
    ) -> bool {
        if !visited.insert((left, right)) {
            return true;
        }
        match (&self.types[left.0], &other.types[right.0]) {
            (Type::List(a), Type::List(b))
            | (Type::Map(a), Type::Map(b))
            | (Type::Nullable(a), Type::Nullable(b))
            | (Type::Consensus(a), Type::Consensus(b))
            | (Type::Action(Some(a)), Type::Action(Some(b))) => {
                self.same_inner(*a, other, *b, visited)
            }
            (Type::PayloadFields(a), Type::PayloadFields(b))
            | (Type::Record(a), Type::Record(b)) => {
                a.len() == b.len()
                    && a.iter().zip(b).all(|((name, a), (other_name, b))| {
                        name == other_name && self.same_inner(*a, other, *b, visited)
                    })
            }
            (Type::Nominal(a), Type::Nominal(b)) => {
                let (left, members) = &self.nominal[*a];
                let (right, other_members) = &other.nominal[*b];
                left == right
                    && self.nominal_modules.get(a) == other.nominal_modules.get(b)
                    && match (
                        self.nominal_arguments.get(a),
                        other.nominal_arguments.get(b),
                    ) {
                        (Some(a), Some(b)) => {
                            a.len() == b.len()
                                && a.iter()
                                    .zip(b)
                                    .all(|(&a, &b)| self.same_inner(a, other, b, visited))
                        }
                        (None, None) => true,
                        _ => false,
                    }
                    && match (members, other_members) {
                        (Members::Enum(a), Members::Enum(b)) => {
                            a.len() == b.len()
                                && a.iter().zip(b).all(|((a, ty), (b, other_ty))| {
                                    a == b
                                        && match (ty, other_ty) {
                                            (Some(a), Some(b)) => {
                                                self.same_inner(*a, other, *b, visited)
                                            }
                                            (None, None) => true,
                                            _ => false,
                                        }
                                })
                        }
                        (Members::Struct(a), Members::Struct(b)) => {
                            a.len() == b.len()
                                && a.iter().zip(b).all(
                                    |((a, ty, req), (b, other_ty, other_req))| {
                                        a == b
                                            && req == other_req
                                            && self.same_inner(*ty, other, *other_ty, visited)
                                    },
                                )
                        }
                        (Members::Tagged(tag, a), Members::Tagged(other_tag, b)) => {
                            tag == other_tag
                                && a.len() == b.len()
                                && a.iter().zip(b).all(|((name, ty), (other_name, other_ty))| {
                                    name == other_name
                                        && self.same_inner(*ty, other, *other_ty, visited)
                                })
                        }
                        _ => false,
                    }
            }
            (a, b) => a == b,
        }
    }

    fn storage(&self, id: TypeId) -> (&'static str, bool) {
        let id_ = self.nonnull(id);
        let base = match &self.types[id_.0] {
            Type::Scalar(name, _) if name.starts_with(TYPE_PARAMETER) => "any",
            Type::Scalar(name, _) if name == "RichText" => "any",
            Type::Scalar(_, kind) => kind.storage_name(),
            Type::Action(_) => "action",
            Type::Union(_) | Type::NodeRef => "string",
            Type::List(_) => "list",
            Type::Map(_) | Type::Record(_) | Type::PayloadFields(_) => "object",
            Type::Auto => "length",
            Type::Size | Type::TrackSize => "any",
            Type::Nominal(index) => match &self.nominal[*index].1 {
                Members::Enum(cases) if cases.iter().all(|(_, payload)| payload.is_none()) => {
                    "string"
                }
                Members::Enum(_) => "any",
                Members::Struct(_) | Members::Tagged(..) => "object",
            },
            Type::Value | Type::RowKey | Type::Consensus(_) => "any",
            Type::Nullable(_) => unreachable!("nullable type is normalized"),
        };
        (base, id != id_)
    }

    pub(crate) fn case(&self, id: TypeId, name: &str) -> Option<Option<TypeId>> {
        match &self.types[self.nonnull(id).0] {
            Type::Nominal(index) => match &self.nominal[*index].1 {
                Members::Enum(cases) => cases
                    .iter()
                    .find_map(|(case, ty)| (case == name).then_some(*ty)),
                Members::Struct(_) | Members::Tagged(..) => None,
            },
            Type::Consensus(inner) => match name {
                "Same" => Some(Some(*inner)),
                "SameNull" | "Mixed" => Some(None),
                "Unavailable" => self
                    .types
                    .iter()
                    .position(
                        |ty| matches!(ty, Type::Scalar(name, ValueKind::Str) if name == "String"),
                    )
                    .map(|index| Some(TypeId(index))),
                _ => None,
            },
            _ => None,
        }
    }

    #[cfg(feature = "source")]
    pub(crate) fn has_cases(&self, id: TypeId) -> bool {
        matches!(self.types[self.nonnull(id).0], Type::Consensus(_))
            || matches!(self.types[self.nonnull(id).0], Type::Nominal(index) if matches!(self.nominal[index].1, Members::Enum(_)))
    }

    fn accepts_kind(&self, id: TypeId, kind: ValueKind) -> bool {
        let base = self.nonnull(id);
        if kind == ValueKind::Null && base != id {
            return true;
        }
        if self.opaque(id) {
            return false;
        }
        match &self.types[base.0] {
            Type::Value => matches!(
                kind,
                ValueKind::Null
                    | ValueKind::Bool
                    | ValueKind::I64
                    | ValueKind::U64
                    | ValueKind::F64
                    | ValueKind::Str
                    | ValueKind::List
                    | ValueKind::Object
            ),
            Type::RowKey => matches!(kind, ValueKind::Str | ValueKind::I64 | ValueKind::U64),
            Type::Scalar(name, ValueKind::Str) if name == "RichText" => {
                matches!(kind, ValueKind::Str | ValueKind::Object)
            }
            Type::Scalar(_, ValueKind::Length) | Type::Size => {
                matches!(kind, ValueKind::Length | ValueKind::Str)
            }
            Type::Scalar(_, expected) => {
                *expected == kind || *expected == ValueKind::F64 && kind == ValueKind::I64
            }
            Type::Action(_) | Type::Union(_) | Type::NodeRef => kind == ValueKind::Str,
            Type::List(_) => kind == ValueKind::List,
            Type::Map(_) | Type::Record(_) | Type::PayloadFields(_) => kind == ValueKind::Object,
            Type::Auto => kind == ValueKind::Length,
            Type::TrackSize => matches!(kind, ValueKind::Length | ValueKind::Str),
            Type::Nominal(index) => match &self.nominal[*index].1 {
                Members::Enum(cases) => match kind {
                    ValueKind::Str => cases.iter().any(|(_, payload)| payload.is_none()),
                    ValueKind::Object => cases.iter().any(|(_, payload)| payload.is_some()),
                    _ => false,
                },
                Members::Struct(_) | Members::Tagged(..) => kind == ValueKind::Object,
            },
            Type::Consensus(_) => matches!(kind, ValueKind::Str | ValueKind::Object),
            Type::Nullable(_) => false,
        }
    }

    pub(crate) fn accepts(&self, id: TypeId, value: &UiValue, depth: usize) -> bool {
        if depth >= MAX_WIRE_DEPTH || !self.accepts_kind(id, crate::expr::value_kind(value)) {
            return false;
        }
        if fret_core::layout::CalcLengths::has_expression_tag(value) {
            return matches!(
                self.types[self.nonnull(id).0],
                Type::Scalar(_, ValueKind::Length) | Type::Size | Type::TrackSize
            ) && fret_core::layout::CalcLengths::is_expression(value);
        }
        if matches!(value, UiValue::Length(Length::Calc(_))) {
            return false;
        }
        let next = depth + 1;
        match (&self.types[self.nonnull(id).0], value) {
            (Type::Auto, UiValue::Length(length)) => *length == Length::Auto,
            (ty @ (Type::Scalar(_, ValueKind::Length) | Type::Size), value)
                if *value != UiValue::Null =>
            {
                crate::value::valid_layout_length(value, *ty == Type::Size)
            }
            (Type::Scalar(name, ValueKind::Str), UiValue::Object(_)) if name == "RichText" => {
                crate::patch::rich_text::valid_structured(value)
            }
            (Type::List(item), UiValue::List(values)) => {
                values.iter().all(|value| self.accepts(*item, value, next))
            }
            (Type::Map(item), UiValue::Object(values)) => values
                .values()
                .all(|value| self.accepts(*item, value, next)),
            (Type::PayloadFields(fields) | Type::Record(fields), UiValue::Object(values)) => {
                fields.len() == values.len()
                    && fields.iter().all(|(name, ty)| {
                        values
                            .get(name)
                            .is_some_and(|value| self.accepts(*ty, value, next))
                    })
            }
            (Type::TrackSize, UiValue::Str(value)) => crate::expr::valid_track_text(value),
            (Type::Nominal(index), UiValue::Object(values)) => match &self.nominal[*index].1 {
                Members::Struct(fields) => {
                    values
                        .keys()
                        .all(|key| fields.iter().any(|(field, ..)| field == key))
                        && fields.iter().all(|(name, ty, required)| {
                            values
                                .get(name)
                                .map_or(!required, |value| self.accepts(*ty, value, next))
                        })
                }
                Members::Enum(_) => self.accepts_variant(id, values.iter(), values.len(), next),
                Members::Tagged(tag, cases) => values
                    .get(tag)
                    .and_then(UiValue::as_str)
                    .and_then(|case| cases.iter().find(|(name, _)| name == case))
                    .is_some_and(|(_, ty)| self.accepts(*ty, value, next)),
            },
            (Type::Consensus(_), UiValue::Object(values)) => {
                values.get("Same") != Some(&UiValue::Null)
                    && self.accepts_variant(id, values.iter(), values.len(), next)
            }
            (Type::Nominal(_) | Type::Consensus(_), UiValue::Str(name)) => {
                self.case(id, name) == Some(None)
            }
            (Type::Union(values), UiValue::Str(value)) => {
                values.iter().any(|expected| expected == value.as_ref())
            }
            (Type::Scalar(_, ValueKind::F64), UiValue::I64(value)) => {
                value.unsigned_abs() <= 1 << 53
            }
            (Type::Value | Type::Scalar(_, ValueKind::List | ValueKind::Object), _) => {
                crate::action_wire::valid_dynamic_payload(value, depth)
            }
            _ => crate::value::value_is_finite(value),
        }
    }

    fn accepts_variant<'a>(
        &self,
        id: TypeId,
        mut fields: impl Iterator<Item = (&'a SmolStr, &'a UiValue)>,
        len: usize,
        depth: usize,
    ) -> bool {
        len == 1
            && fields.next().is_some_and(|(key, value)| {
                self.case(id, key).flatten().is_some_and(|ty| {
                    if matches!(self.types[ty.0], Type::PayloadFields(_)) {
                        value
                            .as_object()
                            .filter(|fields| fields.len() == 1)
                            .and_then(|fields| fields.get("fields"))
                            .is_some_and(|fields| self.accepts(ty, fields, depth + 1))
                    } else {
                        self.accepts(ty, value, depth)
                    }
                })
            })
    }
}

#[derive(Default)]
struct Linker {
    graph: TypeGraph,
    interned: FxHashMap<Type, TypeId>,
    names: FxHashMap<(u32, SmolStr), (TypeId, bool)>,
    #[cfg(feature = "source")]
    aliases: FxHashMap<(u32, SmolStr), (Node, bool)>,
    #[cfg(feature = "source")]
    active_aliases: FxHashSet<SourceSpan>,
    #[cfg(feature = "source")]
    pure_names: FxHashMap<(u32, SmolStr), (PureSignature, bool)>,
    #[cfg(feature = "source")]
    pure_nodes: Vec<Node>,
    #[cfg(feature = "source")]
    active_pure: FxHashSet<SourceSpan>,
    #[cfg(feature = "source")]
    pure_depths: FxHashMap<usize, usize>,
    #[cfg(feature = "source")]
    style_alias_sites: FxHashSet<SourceSpan>,
    #[cfg(feature = "source")]
    constant_sites: FxHashMap<SourceSpan, Entry>,
    #[cfg(feature = "source")]
    pattern_references: FxHashMap<SourceSpan, Vec<PatternReference>>,
    module_scopes: Arc<[crate::asset::ModuleScope]>,
    module_names: Vec<SmolStr>,
    #[cfg(feature = "source")]
    module_uris: Vec<SmolStr>,
    #[cfg(feature = "source")]
    generic_symbols: FxHashMap<(u32, SmolStr), (usize, bool)>,
    #[cfg(feature = "source")]
    physical_generics: FxHashMap<(SmolStr, SmolStr, SmolStr), usize>,
    #[cfg(feature = "source")]
    generics: Vec<GenericDecl>,
    #[cfg(feature = "source")]
    type_arguments: Locals,
    #[cfg(feature = "source")]
    active_instances: Vec<InstanceKey>,
    #[cfg(feature = "source")]
    instances: FxHashSet<InstanceKey>,
    #[cfg(feature = "source")]
    type_instances: FxHashMap<InstanceKey, TypeId>,
    #[cfg(feature = "source")]
    instance_types: FxHashMap<TypeId, InstanceKey>,
    #[cfg(feature = "source")]
    instance_spellings: FxHashMap<SmolStr, TypeId>,
    #[cfg(feature = "source")]
    alias_arguments: FxHashMap<InstanceKey, FxHashSet<TypeId>>,
    #[cfg(feature = "source")]
    type_site_arguments: FxHashMap<SourceSpan, FxHashSet<TypeId>>,
    #[cfg(feature = "source")]
    applied_alias_arguments: FxHashSet<TypeId>,
    #[cfg(feature = "source")]
    nominal_defaults: FxHashMap<TypeId, Vec<FieldDefault>>,
    #[cfg(feature = "source")]
    default_types: Vec<TypeId>,
    #[cfg(feature = "source")]
    active_field_defaults: FxHashSet<(TypeId, SmolStr)>,
    #[cfg(feature = "source")]
    checked_field_defaults: FxHashMap<(TypeId, SmolStr), Option<UiValue>>,
    #[cfg(feature = "source")]
    template_instances: FxHashMap<InstanceKey, usize>,
    #[cfg(feature = "source")]
    specialized_templates: Vec<(Node, bool)>,
    #[cfg(feature = "source")]
    specialized_types: Vec<Node>,
    #[cfg(feature = "source")]
    specialized_functions: FxHashMap<InstanceKey, Arc<ExpressionScope>>,
    #[cfg(feature = "source")]
    next_instance_span: usize,
    #[cfg(feature = "source")]
    source_template_count: usize,
    #[cfg(feature = "source")]
    templates: TemplateNames,
    #[cfg(feature = "source")]
    signatures: FxHashMap<usize, Locals>,
    #[cfg(feature = "source")]
    globals: FxHashMap<u32, Locals>,
    #[cfg(feature = "source")]
    contexts: FxHashMap<(u32, SmolStr), (ContextId, bool)>,
    #[cfg(feature = "source")]
    context_decls: Vec<ContextDecl>,
    #[cfg(feature = "source")]
    output_signatures: FxHashMap<usize, Locals>,
    #[cfg(feature = "source")]
    slot_signatures: FxHashMap<usize, FxHashMap<SmolStr, Locals>>,
    #[cfg(feature = "source")]
    slot_exports: FxHashMap<SourceSpan, Locals>,
    #[cfg(feature = "source")]
    grid_receivers: FxHashSet<usize>,
    #[cfg(feature = "source")]
    event_signatures: FxHashMap<usize, FxHashMap<SmolStr, Option<TypeId>>>,
    #[cfg(feature = "source")]
    action_aliases: FxHashMap<(u32, SmolStr), SmolStr>,
    action_signatures: FxHashMap<SmolStr, Option<TypeId>>,
    #[cfg(feature = "source")]
    tag_events: FxHashMap<SmolStr, Vec<crate::schema::EventDescriptor>>,
    #[cfg(feature = "source")]
    tag_parts: FxHashMap<SmolStr, Vec<String>>,
    #[cfg(feature = "source")]
    tag_uniforms: FxHashMap<SmolStr, Vec<crate::schema::UniformDescriptor>>,
    #[cfg(feature = "source")]
    tag_arguments: FxHashMap<SmolStr, TagArguments>,
    adapters: FxHashMap<SmolStr, crate::schema::AdapterDescriptor>,
    cells: FxHashMap<TypeId, TypeId>,
    cell_region: Option<TypeId>,
    #[cfg(feature = "source")]
    tag_outputs: FxHashMap<SmolStr, Vec<crate::schema::OutputDescriptor>>,
    #[cfg(feature = "source")]
    exported_tokens: FxHashMap<SourceSpan, TypeId>,
    #[cfg(feature = "source")]
    pattern_domains: FxHashMap<TypeId, Arc<MatchDomain>>,
    #[cfg(feature = "source")]
    pattern_domain_work: usize,
    wire_types: Option<FxHashMap<SourceSpan, Arc<WireType>>>,
}

#[cfg(feature = "source")]
type TemplateNames = FxHashMap<(u32, SmolStr), usize>;

#[cfg(feature = "source")]
struct GenericDecl {
    node: Arc<Node>,
    parameters: Vec<(SmolStr, TypeId)>,
    spelling: SmolStr,
}

#[cfg(feature = "source")]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct InstanceKey {
    symbol: usize,
    arguments: Vec<TypeId>,
}

#[cfg(feature = "source")]
struct ContextDecl {
    ty: TypeId,
    default: Option<Entry>,
}

#[cfg(feature = "source")]
#[derive(Clone)]
struct FieldDefault {
    name: SmolStr,
    ty: TypeId,
    entry: Entry,
}

#[cfg(feature = "source")]
fn formal_instance_variables(decl: &GenericDecl) -> Vec<TypeId> {
    decl.parameters.iter().map(|&(_, id)| id).collect()
}

#[cfg(feature = "source")]
struct PatternReference {
    offset: u32,
    ty: TypeId,
    case: SmolStr,
}

#[cfg(feature = "source")]
#[derive(Clone)]
struct PureSignature {
    index: usize,
    params: Vec<(SmolStr, TypeId)>,
    result: Option<TypeId>,
    function: bool,
}

fn visible_symbol<'a, T>(
    symbols: &'a FxHashMap<(u32, SmolStr), (T, bool)>,
    scopes: &[crate::asset::ModuleScope],
    file: u32,
    name: &str,
    kind: crate::asset::SymbolKind,
) -> Option<&'a (T, bool)> {
    symbols
        .get(&(file, name.into()))
        .or_else(|| {
            let symbol = scopes.get(file as usize)?.resolve(kind, name)?;
            symbols.get(&(symbol.span.file_id, symbol.name.clone()))
        })
        .or_else(|| symbols.get(&(u32::MAX, name.into())))
}

impl Linker {
    fn check_host_type(&self, node: &Node, ty: TypeId) -> Parsed<()> {
        // Direct host resource declarations have their existing typed capability contracts.
        // Instantiations and context values travel through the value representation.
        let monomorphized = self.graph.type_contains(ty, |ty| match ty {
            Type::Nominal(index) => self.graph.nominal_arguments.contains_key(index),
            Type::List(_) | Type::Map(_) | Type::Consensus(_) => true,
            _ => false,
        });
        #[cfg(feature = "source")]
        let alias_capability = std::iter::once(node)
            .chain(&node.children)
            .filter_map(|node| node.prop("@type"))
            .filter_map(|entry| self.type_site_arguments.get(&entry.span))
            .flatten()
            .any(|&argument| self.graph.has_capability(argument));
        #[cfg(not(feature = "source"))]
        let alias_capability = false;
        node.span.ensure(
            !(monomorphized && self.graph.has_capability(ty) || alias_capability),
            "non-wire capability at a monomorphized host boundary",
        )
    }

    fn qualified_type(&self, file: u32, name: &str) -> SmolStr {
        let module = self
            .module_names
            .get(file as usize)
            .map_or("main", SmolStr::as_str);
        format!("{module}::{name}").into()
    }

    fn canonical_argument(&self, id: TypeId) -> Option<String> {
        Some(match &self.graph.types[id.0] {
            Type::Nominal(index) if self.graph.nominal[*index].0 == "VirtualCell" => {
                let value = *self.graph.nominal_arguments.get(index)?.first()?;
                format!("VirtualCell<{}>", self.canonical_argument(value)?)
            }
            Type::Nominal(index) => self
                .graph
                .nominal_qualified
                .get(index)
                .unwrap_or(&self.graph.nominal[*index].0)
                .to_string(),
            Type::Scalar(name, _) => match name.as_str() {
                "u64" | "U64" | "UInt" => "UInt",
                "Number" | "F64" | "Float" => "Float",
                "I64" => "Int",
                _ => name,
            }
            .to_owned(),
            Type::List(inner) => format!("List<{}>", self.canonical_argument(*inner)?),
            Type::Map(inner) => format!("Map<{}>", self.canonical_argument(*inner)?),
            Type::Consensus(inner) => format!("Consensus<{}>", self.canonical_argument(*inner)?),
            Type::Action(Some(inner)) => format!("Action<{}>", self.canonical_argument(*inner)?),
            Type::Nullable(inner) => format!("{}?", self.canonical_argument(*inner)?),
            Type::Union(_) => self.graph.portable_spelling(id)?,
            _ => self.graph.portable_spelling(id)?,
        })
    }

    fn virtual_region(&mut self) -> TypeId {
        if let Some(region) = self.cell_region {
            return region;
        }
        use crate::patch::VirtualRegion::{Body, ColumnHeader, Corner, RowHeader};
        let index = self.graph.nominal.len();
        self.graph.nominal.push((
            "VirtualRegion".into(),
            Members::Enum(
                [Corner, ColumnHeader, RowHeader, Body]
                    .into_iter()
                    .map(|region| (region.name().into(), None))
                    .collect(),
            ),
        ));
        let region = self.intern(Type::Nominal(index));
        self.cell_region = Some(region);
        region
    }

    fn virtual_cell(&mut self, value: TypeId) -> TypeId {
        if let Some(&cell) = self.cells.get(&value) {
            return cell;
        }
        let region = self.virtual_region();
        let key = self.intern(Type::RowKey);
        let index_ty = self.intern(Type::Scalar("Int".into(), ValueKind::I64));
        let index = self.graph.nominal.len();
        self.graph.nominal.push((
            "VirtualCell".into(),
            Members::Struct(
                [
                    ("row_key", key),
                    ("col_key", key),
                    ("row_index", index_ty),
                    ("col_index", index_ty),
                    ("region", region),
                    ("value", value),
                ]
                .into_iter()
                .map(|(name, ty)| (name.into(), ty, true))
                .collect(),
            ),
        ));
        let cell = self.intern(Type::Nominal(index));
        self.graph.nominal_arguments.insert(index, vec![value]);
        self.cells.insert(value, cell);
        cell
    }

    fn intern(&mut self, ty: Type) -> TypeId {
        *self.interned.entry(ty).or_insert_with_key(|ty| {
            let id = TypeId(self.graph.types.len());
            self.graph.types.push(ty.clone());
            id
        })
    }

    fn nullable(&mut self, id: TypeId) -> TypeId {
        if self.graph.nonnull(id) != id
            || matches!(&self.graph.types[id.0], Type::Scalar(name, ValueKind::Null) if name == "Null")
        {
            id
        } else {
            self.intern(Type::Nullable(id))
        }
    }

    fn scalar_type(&mut self, name: &str) -> Option<TypeId> {
        let kind = scalar(name)?;
        let name = match name {
            "UInt" | "U64" | "Float" | "F64" | "I64" => crate::schema::author_type_name(kind),
            _ => name,
        };
        Some(self.intern(Type::Scalar(name.into(), kind)))
    }

    fn reserve(&mut self, span: SourceSpan, name: &str, exported: bool) -> Parsed<usize> {
        let file = span.file_id;
        let index = self.graph.nominal.len();
        let id = self.intern(Type::Nominal(index));
        span.ensure(
            self.names
                .insert((file, name.into()), (id, exported))
                .is_none(),
            "duplicate nominal type",
        )?;
        self.graph
            .nominal
            .push((name.into(), Members::Struct(Vec::new())));
        let qualified = if name.contains("::") {
            name.into()
        } else {
            self.qualified_type(file, name)
        };
        self.graph.nominal_qualified.insert(index, qualified);
        Ok(index)
    }

    fn nominal(&self, file: u32, name: &str) -> Option<TypeId> {
        visible_symbol(
            &self.names,
            &self.module_scopes,
            file,
            name,
            crate::asset::SymbolKind::Type,
        )
        .map(|(id, _)| *id)
    }

    fn qualify_descriptor_type(&mut self, index: usize, package: &str, name: &str) {
        let qualified: SmolStr = format!("{}::{name}", canonical_module_name(package)).into();
        let id = self.intern(Type::Nominal(index));
        self.names.insert((u32::MAX, qualified.clone()), (id, true));
        self.graph.nominal_qualified.insert(index, qualified);
        self.graph.nominal_modules.insert(index, package.into());
    }

    fn read(&mut self, scope: SourceSpan, source: &str) -> Parsed<TypeId> {
        if let Some(types) = &self.wire_types {
            if let Some(ty) = types.get(&scope).cloned() {
                return self.read_wire(scope, &ty, 0);
            }
            return self.read_metadata(scope, source);
        }
        #[cfg(feature = "source")]
        {
            let (id, arguments) = self.read_type(scope, source)?;
            if !arguments.is_empty() {
                self.type_site_arguments.insert(scope, arguments);
            }
            Ok(id)
        }
        #[cfg(not(feature = "source"))]
        self.read_metadata(scope, source)
    }
}

fn scalar(name: &str) -> Option<ValueKind> {
    Some(match name {
        "I64" | "Material" => ValueKind::I64,
        "U64" | "UInt" => ValueKind::U64,
        "Angle" | "Duration" | "Float" | "F64" => ValueKind::F64,
        "Filter" | "Role" | "PartName" | "RichText" | "Asset" => ValueKind::Str,
        _ => ValueKind::from_author_type_name(name).filter(|kind| *kind != ValueKind::List)?,
    })
}

#[cfg(feature = "source")]
pub(crate) fn is_reserved_type_name(name: &str) -> bool {
    scalar(name).is_some()
        || matches!(
            name,
            "Value"
                | "Any"
                | "NodeRef"
                | "RowKey"
                | "Size"
                | "TrackSize"
                | "List"
                | "Map"
                | "Action"
                | "Consensus"
                | "VirtualCell"
                | "VirtualRegion"
        )
}

impl Linker {
    fn register_adapters(&mut self, descriptor: &crate::schema::TagDescriptor) -> Parsed<()> {
        if !descriptor.adapters.is_empty() {
            let span = SourceSpan::default();
            crate::schema::validate_descriptor(descriptor)
                .map_err(|error| invalid(span, error.to_string()))?;
            for adapter in &descriptor.adapters {
                span.ensure(
                    self.adapters
                        .insert(adapter.id.as_str().into(), adapter.clone())
                        .is_none(),
                    "duplicate virtual adapter descriptor ID",
                )?;
            }
        }
        Ok(())
    }
}

fn link_registered_types(linker: &mut Linker, tags: &[CustomTagSpec]) -> Parsed<()> {
    let (descriptors, fallback) = tags.iter().fold(
        (Vec::new(), Vec::new()),
        |(mut descriptors, mut fallback), tag| {
            if let Some(descriptor) = tag.authoring_descriptor() {
                descriptors.push(descriptor);
            } else {
                fallback.extend(tag.record_types());
            }
            (descriptors, fallback)
        },
    );
    for descriptor in &descriptors {
        linker.register_adapters(descriptor)?;
    }
    link_descriptor_types(
        linker,
        descriptors
            .iter()
            .flat_map(|descriptor| {
                descriptor
                    .types
                    .iter()
                    .map(|record| (Some(descriptor.package.as_str()), record))
            })
            .chain(fallback.iter().map(|record| (None, record))),
        descriptors.iter().flat_map(|descriptor| {
            descriptor
                .variants
                .iter()
                .map(|variant| (descriptor.package.as_str(), variant))
        }),
    )
}

fn member_types(members: &Members) -> Vec<TypeId> {
    match members {
        Members::Enum(cases) => cases.iter().filter_map(|(_, ty)| *ty).collect(),
        Members::Struct(fields) => fields.iter().map(|(_, ty, _)| *ty).collect(),
        Members::Tagged(_, cases) => cases.iter().map(|(_, ty)| *ty).collect(),
    }
}

fn verify_acyclic(graph: &TypeGraph, span: SourceSpan) -> Parsed<()> {
    fn visit(
        graph: &TypeGraph,
        index: usize,
        state: &mut [u8],
        depth: usize,
        span: SourceSpan,
    ) -> Parsed<()> {
        span.ensure(depth < 126, "nominal type depth limit exceeded")?;
        match state[index] {
            1 => {
                return Err(invalid(
                    span,
                    format!("cyclic value type `{}`", graph.nominal[index].0),
                ));
            }
            2 => return Ok(()),
            _ => state[index] = 1,
        }
        let mut pending = member_types(&graph.nominal[index].1);
        while let Some(id) = pending.pop() {
            match &graph.types[id.0] {
                Type::Nominal(next) => visit(graph, *next, state, depth + 1, span)?,
                Type::List(item)
                | Type::Map(item)
                | Type::Nullable(item)
                | Type::Consensus(item)
                | Type::Action(Some(item)) => pending.push(*item),
                Type::PayloadFields(fields) | Type::Record(fields) => {
                    pending.extend(fields.iter().map(|(_, ty)| *ty))
                }
                _ => {}
            }
        }
        state[index] = 2;
        Ok(())
    }
    let mut state = vec![0; graph.nominal.len()];
    for index in 0..state.len() {
        visit(graph, index, &mut state, 0, span)?;
    }
    Ok(())
}

pub(crate) fn validate_descriptor_types(descriptor: &crate::schema::TagDescriptor) -> Parsed<()> {
    let mut linker = Linker::default();
    link_descriptor_types(
        &mut linker,
        descriptor
            .types
            .iter()
            .map(|record| (Some(descriptor.package.as_str()), record)),
        descriptor
            .variants
            .iter()
            .map(|variant| (descriptor.package.as_str(), variant)),
    )?;
    verify_acyclic(&linker.graph, SourceSpan::default())
}

fn link_descriptor_types<'a>(
    linker: &mut Linker,
    records: impl IntoIterator<Item = (Option<&'a str>, &'a crate::schema::TypeDescriptor)>,
    variants: impl IntoIterator<Item = (&'a str, &'a crate::schema::VariantDescriptor)>,
) -> Parsed<()> {
    let span = SourceSpan {
        file_id: u32::MAX,
        ..SourceSpan::default()
    };
    let mut registered_records = Vec::new();
    let mut registered_variants = Vec::new();
    for (package, descriptor) in records {
        if registered_records
            .iter()
            .any(|(existing, _)| *existing == descriptor)
        {
            continue;
        }
        let index = linker.reserve(span, &descriptor.id, true)?;
        if let Some(package) = package {
            linker.qualify_descriptor_type(index, package, &descriptor.id);
        }
        registered_records.push((descriptor, index));
    }
    for (package, descriptor) in variants {
        if registered_variants
            .iter()
            .any(|(existing, _)| *existing == descriptor)
        {
            continue;
        }
        let index = linker.reserve(span, &descriptor.id, true)?;
        linker.qualify_descriptor_type(index, package, &descriptor.id);
        registered_variants.push((descriptor, index));
    }
    for (descriptor, index) in registered_records {
        let mut fields = Vec::new();
        for field in &descriptor.fields {
            let ty = match field.kind.as_str() {
                "List" => {
                    let item = linker.intern(Type::Value);
                    linker.intern(Type::List(item))
                }
                "Scalar" => linker.intern(Type::Scalar("Number".into(), ValueKind::F64)),
                kind => linker.read_metadata(span, kind)?,
            };
            let ty = if field.nullable && linker.graph.nonnull(ty) == ty {
                linker.intern(Type::Nullable(ty))
            } else {
                ty
            };
            fields.push((field.key.as_str().into(), ty, field.required));
        }
        linker.graph.nominal[index].1 = Members::Struct(fields);
    }
    for (descriptor, index) in registered_variants {
        let mut cases = Vec::new();
        for case in &descriptor.cases {
            let ty = if let Some(fields) = &case.fields {
                Some(linker.descriptor_fields(span, fields)?)
            } else {
                case.payload
                    .as_deref()
                    .map(|kind| linker.read_metadata(span, kind))
                    .transpose()?
            };
            cases.push((case.name.as_str().into(), ty));
        }
        linker.graph.nominal[index].1 = match descriptor.kind {
            crate::schema::VariantKind::Enum => Members::Enum(cases),
            crate::schema::VariantKind::Tagged => Members::Tagged(
                need(
                    descriptor.tag_field.as_deref(),
                    span,
                    "missing discriminant field",
                )?
                .into(),
                cases
                    .into_iter()
                    .map(|(name, ty)| Ok((name, need(ty, span, "tagged case requires a record")?)))
                    .collect::<Parsed<_>>()?,
            ),
        };
    }
    Ok(())
}

const TYPE_PARAMETER: &str = "@type-parameter:";

pub(crate) const SPECIALIZED_TEMPLATE: &str = "@instance:";

pub(crate) fn template_origin(name: &str) -> &str {
    if name.starts_with(SPECIALIZED_TEMPLATE) {
        return name.split_once('<').map_or(name, |(base, _)| base);
    }
    name
}

fn canonical_module_name(module: &str) -> String {
    use std::fmt::Write as _;

    module
        .split('/')
        .map(|segment| {
            let mut part = String::new();
            for byte in segment.bytes() {
                if byte.is_ascii_alphanumeric() {
                    part.push(char::from(byte));
                } else {
                    let _ = write!(part, "_{byte:02x}");
                }
            }
            if part.as_bytes().first().is_none_or(u8::is_ascii_digit) {
                part.insert(0, '_');
            }
            part
        })
        .collect::<Vec<_>>()
        .join("::")
}

#[cfg(feature = "source")]
type Locals = FxHashMap<SmolStr, TypeId>;

impl TypeGraph {
    fn portable_spelling(&self, id: TypeId) -> Option<String> {
        match &self.types[id.0] {
            Type::Nullable(inner) => Some(format!("{}?", self.portable_spelling(*inner)?)),
            Type::Scalar(name, _) => Some(name.to_string()),
            Type::Size => Some("Size".into()),
            Type::TrackSize => Some("TrackSize".into()),
            Type::List(inner) => Some(format!("List<{}>", self.portable_spelling(*inner)?)),
            Type::Map(inner) => Some(format!("Map<{}>", self.portable_spelling(*inner)?)),
            Type::Consensus(inner) => {
                Some(format!("Consensus<{}>", self.portable_spelling(*inner)?))
            }
            Type::Action(Some(inner)) => {
                Some(format!("Action<{}>", self.portable_spelling(*inner)?))
            }
            Type::Action(None) => Some("Action".into()),
            Type::Value => Some("Value".into()),
            Type::RowKey => Some("RowKey".into()),
            Type::NodeRef => Some("NodeRef".into()),
            Type::Nominal(index) if self.nominal[*index].0 == "VirtualCell" => {
                let value = *self.nominal_arguments.get(index)?.first()?;
                Some(format!("VirtualCell<{}>", self.portable_spelling(value)?))
            }
            Type::Nominal(index) => Some(self.nominal[*index].0.to_string()),
            Type::Union(values) => Some(
                values
                    .iter()
                    .map(|value| {
                        let mut text = String::from("\"");
                        for ch in value.chars() {
                            match ch {
                                '\'' => text.push(ch),
                                ch if ch.is_ascii_control() => text.extend(ch.escape_unicode()),
                                ch => text.extend(ch.escape_default()),
                            }
                        }
                        text.push('"');
                        text
                    })
                    .collect::<Vec<_>>()
                    .join("|"),
            ),
            _ => None,
        }
    }

    pub(crate) fn expr_type(&self, id: TypeId) -> Option<ExprType> {
        let base = self.nonnull(id);
        let (kind, nullable) = self.storage(id);
        let kind = match self.types[base.0] {
            Type::Auto => return Some(ExprType::auto(nullable)),
            Type::Size => return Some(ExprType::size(nullable)),
            Type::TrackSize => ValueKind::Str,
            _ => ValueKind::named(kind)?,
        };
        Some(ExprType::new(kind, nullable))
    }

    pub(crate) fn portable_builtin(
        self: &Arc<Self>,
        name: &str,
        nullable: bool,
    ) -> Option<LinkedType> {
        let ty = if name == "RowKey" {
            Type::RowKey
        } else {
            Type::Scalar(name.into(), scalar(name)?)
        };
        let mut id = TypeId(self.types.iter().position(|candidate| *candidate == ty)?);
        if nullable {
            id = TypeId(
                self.types
                    .iter()
                    .position(|candidate| *candidate == Type::Nullable(id))?,
            );
        }
        Some(LinkedType {
            graph: Arc::clone(self),
            id,
        })
    }
}

impl Linker {
    fn payload_type(&mut self, node: &Node) -> Parsed<Option<TypeId>> {
        let mut fields = Vec::new();
        for field in node
            .children
            .iter()
            .filter(|node| node.tag == "@payload-field")
        {
            let entry = need(
                field.prop("@type"),
                field.span,
                "missing payload field type",
            )?;
            fields.push((
                field.name()?.into(),
                self.read(entry.span, entry.as_str().unwrap_or_default())?,
            ));
        }
        if !fields.is_empty() {
            node.span.ensure(
                fields.len() <= crate::schema::MAX_NAMED_PAYLOAD_FIELDS,
                "named payload field limit exceeded",
            )?;
            node.span.ensure(
                node.prop("@type").is_none() && node.prop("@codec").is_none(),
                "named payloads have no positional type or codec",
            )?;
            Ok(Some(self.intern(Type::PayloadFields(fields))))
        } else {
            node.prop("@type")
                .map(|entry| self.read(entry.span, entry.as_str().unwrap_or_default()))
                .transpose()
        }
    }

    fn link_nominal_members(&mut self, index: usize, node: &Node) -> Parsed<()> {
        let mut names = FxHashSet::default();
        let mut cases = Vec::new();
        let mut fields = Vec::new();
        for member in &node.children {
            let name: SmolStr = member.name()?.into();
            member
                .span
                .ensure(names.insert(name.clone()), "duplicate type member")?;
            let ty = self.payload_type(member)?;
            if node.tag == "@enum" {
                cases.push((name, ty));
            } else {
                let ty = need(ty, member.span, "missing struct field type")?;
                fields.push((name, ty, member.prop("default").is_none()));
            }
        }
        self.graph.nominal[index].1 = if node.tag == "@enum" {
            Members::Enum(cases)
        } else {
            Members::Struct(fields)
        };
        Ok(())
    }

    fn descriptor_fields(
        &mut self,
        span: SourceSpan,
        fields: &[crate::schema::NamedPayloadField],
    ) -> Parsed<TypeId> {
        let fields = fields
            .iter()
            .map(|field| {
                let ty = self.read_metadata(span, &field.kind)?;
                let ty = if field.nullable {
                    self.nullable(ty)
                } else {
                    ty
                };
                Ok((field.name.as_str().into(), ty))
            })
            .collect::<Parsed<_>>()?;
        Ok(self.intern(Type::PayloadFields(fields)))
    }

    fn check_literal(&self, span: SourceSpan, expected: TypeId, value: &UiValue) -> Parsed<()> {
        if self.graph.opaque(expected) {
            return span.ensure(
                value == &UiValue::Null && self.graph.nonnull(expected) != expected,
                "literal cannot construct an opaque type parameter",
            );
        }
        if let Some(name) = value.as_str() {
            self.check_action_value(span, expected, name)?;
        }
        span.ensure(
            self.graph.accepts(expected, value, 0),
            "value does not match its declared type",
        )
    }

    fn check_action_value(&self, span: SourceSpan, expected: TypeId, name: &str) -> Parsed<()> {
        if let Type::Action(payload) = self.graph.types[self.graph.nonnull(expected).0]
            && let Some(declared) = self.action_signatures.get(name)
        {
            span.ensure(
                declared.is_none_or(|ty| !matches!(self.graph.types[ty.0], Type::PayloadFields(_))),
                "named-field action cannot be used as a first-class Action value",
            )?;
            span.ensure(
                payload.is_none() || *declared == payload,
                "action signature does not match its declared type",
            )?;
        }
        Ok(())
    }
}

impl TypeGraph {
    pub(crate) fn choreography_domain(&self, span: SourceSpan) -> Option<MatchDomain> {
        let id = *self.declarations.get(&span)?;
        let (name, Members::Enum(cases)) = self.nominal_type(self.nonnull(id))? else {
            return None;
        };
        Some(MatchDomain::Enum {
            name: name.into(),
            cases: cases
                .iter()
                .map(|(name, ty)| EnumCase {
                    name: name.clone(),
                    payload: ty.map(|ty| {
                        self.expr_type(ty)
                            .unwrap_or(ExprType::new(ValueKind::Object, false))
                    }),
                })
                .collect(),
            nullable: self.nonnull(id) != id,
        })
    }
}

/// Collects retained handles in a lexical block, including handles under structural branches.
pub(crate) fn block_handles(nodes: &[Node]) -> Vec<(&Node, bool)> {
    let mut pending =
        smallvec::SmallVec::<[_; 8]>::from_iter(nodes.iter().rev().map(|node| (node, false)));
    let mut handles = Vec::new();
    while let Some((node, conditional)) = pending.pop() {
        if node.text("@handle").is_some() {
            handles.push((node, conditional));
        }
        if matches!(
            node.tag.as_str(),
            "if" | "else-if" | "else" | "match" | "match-arm"
        ) {
            pending.extend(node.children.iter().rev().map(|child| (child, true)));
        }
    }
    handles
}
