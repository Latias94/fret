//! Links authored value declarations before the retained compiler consumes their storage kinds.

use std::collections::BTreeMap;

use rustc_hash::{FxHashMap, FxHashSet};

use super::*;
use crate::{
    ValueKind,
    action_wire::MAX_WIRE_DEPTH,
    blueprint::parameter_name,
    expr::{
        CasePayload, CompiledExpr, EnumCase, ExprOptions, ExprType, ExpressionScope, LinkContext,
        MatchDomain, PathAccess, PathAccessError, PatternType, TypedPattern, index_key_error,
        parse_body,
    },
    patch::CustomTagSpec,
};
use fret_core::layout::Length;

const MAX_PURE_EXPRESSION_OPS: usize = 4096;
const MAX_PATTERN_DOMAIN_WORK: usize = 1024 * 1024;
const MAX_CONSTANT_STRING_BYTES: usize = 16 * 1024;
const MAX_MONOMORPHIZED_INSTANCES: usize = 4096;
const MAX_GENERIC_NESTING_DEPTH: usize = 32;
const TYPE_PARAMETER: &str = "@type-parameter:";
const INFER_GENERIC: &str =
    "unconstrained type parameter; use explicit turbofish (`::<...>`) or a type annotation";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ContextId(pub(crate) u32);

pub(crate) fn context_id(node: &Node) -> Option<ContextId> {
    let PropExpr::Literal(UiValue::U64(value)) = node.prop("@context-id")?.value else {
        return None;
    };
    Some(ContextId(u32::try_from(value).ok()?))
}

fn evaluate_constant(span: SourceSpan, expr: &CompiledExpr) -> Parsed<UiValue> {
    let value = expr
        .evaluate_limited(
            crate::value::ValueSlots::dense(&[]),
            None,
            &mut crate::expr::EvalScratch::default(),
            None,
            MAX_CONSTANT_STRING_BYTES,
        )
        .map_err(|error| invalid(span, error.to_string()))?;
    let mut remaining = MAX_CONSTANT_STRING_BYTES;
    let mut pending = vec![&value];
    while let Some(value) = pending.pop() {
        let bytes = match value {
            UiValue::Str(text) => text.len(),
            UiValue::List(values) => {
                pending.extend(values.iter());
                1
            }
            UiValue::Object(values) => {
                pending.extend(values.values());
                values
                    .keys()
                    .fold(1usize, |bytes, name| bytes.saturating_add(name.len()))
            }
            _ => 1,
        };
        remaining = remaining
            .checked_sub(bytes)
            .ok_or_else(|| invalid(span, "constant exceeded the string byte limit"))?;
    }
    Ok(value)
}

pub(super) fn entry_body(entry: &Entry) -> Parsed<(SyntaxNode, u32)> {
    let PropExpr::Expression(text) = &entry.value else {
        return Err(invalid(entry.span, "expected expression"));
    };
    parse_body(text, entry.annotation.as_deref() == Some("@pure-block"))
        .map_err(|error| invalid(expression_span(entry.span, error.offset), error.to_string()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TypeId(usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FactId(usize);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    Scalar(SmolStr, ValueKind),
    Value,
    RowKey,
    NodeRef,
    List(TypeId),
    Map(TypeId),
    Record(Vec<(SmolStr, TypeId)>),
    PayloadFields(Vec<(SmolStr, TypeId)>),
    Auto,
    Size,
    TrackSize,
    Nullable(TypeId),
    Action(Option<TypeId>),
    Union(Vec<SmolStr>),
    Nominal(usize),
    Consensus(TypeId),
}

#[derive(Clone, Debug)]
pub enum Members {
    Enum(Vec<(SmolStr, Option<TypeId>)>),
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
    generic_qualifiers: FxHashMap<(u32, SmolStr), (usize, bool)>,
    generic_origins: FxHashMap<TypeId, usize>,
    declarations: FxHashMap<SourceSpan, TypeId>,
    event_codecs: FxHashMap<SourceSpan, crate::action_wire::WireCodec>,
    facts: FxHashMap<(u32, SmolStr), (FactId, TypeId)>,
    value_patterns: FxHashMap<(SourceSpan, TextRange), TypedPattern>,
    type_names: FxHashMap<(u32, SmolStr), (TypeId, bool)>,
    constructors: FxHashMap<(SourceSpan, TextRange), (SmolStr, bool)>,
    action_values: FxHashMap<(SourceSpan, TextRange), SmolStr>,
    patterns: FxHashMap<SourceSpan, TypedPattern>,
    match_columns: FxHashMap<SourceSpan, Vec<Option<TypeId>>>,
    material_layouts: FxHashMap<SmolStr, crate::asset::material::MaterialLayoutDigest>,
    controller_outputs: FxHashMap<(SourceSpan, SmolStr), TypeId>,
    constants: FxHashMap<(u32, SmolStr), (UiValue, bool)>,
    functions: FxHashMap<(u32, SmolStr), (Arc<ExpressionScope>, bool)>,
    generic_calls: FxHashMap<(SourceSpan, TextRange), Arc<ExpressionScope>>,
    generic_defaults: FxHashMap<(SourceSpan, TextRange), Vec<(SmolStr, UiValue)>>,
    authored_spans: BTreeMap<(u32, usize), SourceSpan>,
    context_defaults: Vec<Option<UiValue>>,
    module_scopes: Arc<[crate::asset::ModuleScope]>,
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

    pub(crate) fn constant(&self, file: u32, name: &str) -> Option<&UiValue> {
        visible_symbol(
            &self.constants,
            &self.module_scopes,
            file,
            name,
            crate::asset::SymbolKind::Value,
        )
        .map(|(value, _)| value)
    }

    pub(crate) fn function(
        &self,
        span: SourceSpan,
        node: &SyntaxNode,
        name: &str,
    ) -> Option<&Arc<ExpressionScope>> {
        self.generic_calls.get(&(span, node.range())).or_else(|| {
            visible_symbol(
                &self.functions,
                &self.module_scopes,
                span.file_id,
                name,
                crate::asset::SymbolKind::Value,
            )
            .map(|(function, _)| function)
        })
    }

    pub(crate) fn record_defaults(
        &self,
        span: SourceSpan,
        expr: &SyntaxNode,
    ) -> &[(SmolStr, UiValue)] {
        self.generic_defaults
            .get(&(span, expr.range()))
            .map_or(&[], Vec::as_slice)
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

    pub(crate) fn expression_type(
        &self,
        span: SourceSpan,
        expression: &SyntaxNode,
    ) -> Option<ExprType> {
        self.expr_type(self.expression_type_id(span, expression)?)
    }

    pub(crate) fn expression_type_id(
        &self,
        span: SourceSpan,
        expression: &SyntaxNode,
    ) -> Option<TypeId> {
        self.expr_types.get(&(span, expression.range())).copied()
    }

    pub(crate) fn localization_record(
        &self,
        span: SourceSpan,
        expression: &SyntaxNode,
    ) -> Option<impl Iterator<Item = (&SmolStr, bool, Option<ExprType>)>> {
        let &ty = self.expr_types.get(&(span, expression.range()))?;
        let Type::Record(fields) = self.get_type(ty)? else {
            return None;
        };
        Some(fields.iter().map(|(name, ty)| {
            let prompt = matches!(&self.types[ty.0], Type::Scalar(kind, _) if kind == "@prompt");
            (name, prompt, self.expr_type(*ty))
        }))
    }

    pub(crate) fn compile_entry(
        &self,
        entry: &Entry,
        resolve: impl FnMut(&str) -> Result<PathAccess<crate::PathId>, PathAccessError>,
        declared: impl FnMut(&str) -> Option<ExprType>,
        options: ExprOptions<'_>,
        locals: &[&str],
    ) -> Parsed<Option<CompiledExpr>> {
        let PropExpr::Expression(text) = &entry.value else {
            return entry.compile_with_options(resolve, declared, options, |_| None);
        };
        let (body, prefix) = parse_body(text, entry.annotation.as_deref() == Some("@pure-block"))
            .map_err(|error| {
            invalid(expression_span(entry.span, error.offset), error.to_string())
        })?;
        CompiledExpr::compile_linked(
            &body,
            prefix,
            LinkContext {
                graph: self,
                span: entry.span,
                pure: false,
                locals,
            },
            resolve,
            declared,
            options,
            Vec::new(),
        )
        .map(Some)
        .map_err(|error| invalid(expression_span(entry.span, error.offset), error.to_string()))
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

    /// Returns the linked type of a sub-expression recorded during lowering.
    pub fn expr_type_at(&self, span: SourceSpan, range: TextRange) -> Option<TypeId> {
        self.expr_types.get(&(span, range)).copied()
    }

    /// Returns whether a sub-expression resolved to a linked enum case constructor.
    pub fn is_enum_constructor(&self, span: SourceSpan, range: TextRange) -> bool {
        self.constructors.contains_key(&(span, range))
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

    pub(crate) fn check_fact_selector(&self, ty: TypeId, value: &UiValue, label: bool) -> bool {
        if label {
            return value
                .as_str()
                .is_some_and(|case| self.case(ty, case).is_some());
        }
        self.accepts(ty, value, 0)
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

    pub(crate) fn value_pattern(
        &self,
        span: SourceSpan,
        arm: &SyntaxNode,
    ) -> Option<&TypedPattern> {
        self.value_patterns.get(&(span, arm.range()))
    }

    pub(crate) fn pattern_qualifier(&self, file: u32, id: TypeId, qualifier: &str) -> bool {
        let id = self.nonnull(id);
        matches!(self.types[id.0], Type::Consensus(_)) && qualifier == "Consensus"
            || self
                .nominal_type(id)
                .is_some_and(|(name, _)| name == qualifier)
            || self.generic_origins.get(&id).is_some_and(|symbol| {
                visible_symbol(
                    &self.generic_qualifiers,
                    &self.module_scopes,
                    file,
                    qualifier,
                    crate::asset::SymbolKind::Type,
                )
                .is_some_and(|(other, _)| symbol == other)
            })
            || visible_symbol(
                &self.type_names,
                &self.module_scopes,
                file,
                qualifier,
                crate::asset::SymbolKind::Type,
            )
            .is_some_and(|(qualified, _)| *qualified == id)
    }

    pub(crate) fn pattern_literal(&self, id: TypeId, node: &SyntaxNode, value: &UiValue) -> bool {
        if self.opaque(id) {
            return value == &UiValue::Null && self.nonnull(id) != id;
        }
        if let Some(unit @ ("Duration" | "Angle")) = literal_unit(node)
            && !matches!(&self.types[self.nonnull(id).0], Type::Scalar(name, _) if name == unit)
        {
            return false;
        }
        (value == &UiValue::Null || !self.has_cases(id)) && self.accepts(id, value, 0)
    }

    pub(super) fn visit_references(
        &self,
        span: SourceSpan,
        node: &SyntaxNode,
        locals: &mut Vec<SmolStr>,
        visit: &mut impl FnMut(&SyntaxNode, &str),
    ) {
        match node.kind() {
            K::PureBlock => {
                let outer = locals.len();
                for item in node.children() {
                    if item.kind() == K::Let {
                        for initializer in expressions(&item) {
                            self.visit_references(span, &initializer, locals, visit);
                        }
                        if let Some(name) = tokens(&item)
                            .filter(|token| token.kind() == K::Ident)
                            .nth(1)
                            && name.text() != "_"
                        {
                            locals.push(name.text().into());
                        }
                    } else {
                        self.visit_references(span, &item, locals, visit);
                    }
                }
                locals.truncate(outer);
                return;
            }
            K::MatchExpr => {
                let inputs: Vec<_> = expressions(node).collect();
                for input in &inputs {
                    self.visit_references(span, input, locals, visit);
                }
                let outer = locals.len();
                for arm in children(node, K::ValueArm) {
                    if let Some(pattern) = self.value_pattern(span, &arm) {
                        locals.extend(
                            pattern
                                .bindings()
                                .iter()
                                .map(|binding| binding.name.clone()),
                        );
                    } else {
                        locals.extend(super::aliases::arm_bindings(&arm));
                    }
                    for value in expressions(&arm) {
                        self.visit_references(span, &value, locals, visit);
                    }
                    locals.truncate(outer);
                }
                return;
            }
            _ => {}
        }
        let name = match node.kind() {
            K::NameExpr | K::CallExpr => child(node, K::Name).map(|name| compact(&name)),
            K::RecordField if !has_token(node, K::Colon) && !has_token(node, K::Ellipsis) => {
                Some(compact(node))
            }
            K::PostfixField => {
                let path = compact(node);
                path.starts_with('&').then_some(path)
            }
            _ => None,
        };
        if let Some(name) = name
            && (node.kind() == K::CallExpr || !locals.iter().any(|local| local == &name))
        {
            visit(node, &name);
        }
        for child in node.children() {
            self.visit_references(span, &child, locals, visit);
        }
    }

    pub(crate) fn constructor(
        &self,
        span: SourceSpan,
        expr: &SyntaxNode,
    ) -> Option<&(SmolStr, bool)> {
        self.constructors.get(&(span, expr.range()))
    }

    pub(crate) fn action_value(&self, span: SourceSpan, expr: &SyntaxNode) -> Option<&str> {
        self.action_values
            .get(&(span, expr.range()))
            .map(SmolStr::as_str)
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
            Type::Scalar(_, kind) => match kind {
                ValueKind::Null => "null",
                ValueKind::Bool => "bool",
                ValueKind::I64 => "int",
                ValueKind::U64 => "u64",
                ValueKind::F64 => "float",
                ValueKind::Str => "string",
                ValueKind::Length => "length",
                ValueKind::Color => "color",
                ValueKind::Vec2 => "vec2",
                ValueKind::Vec3 => "vec3",
                ValueKind::Vec4 => "vec4",
                ValueKind::Texture => "texture",
                ValueKind::List => "list",
                ValueKind::Object => "object",
            },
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
        if depth >= MAX_WIRE_DEPTH || !self.accepts_kind(id, value.into()) {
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
    aliases: FxHashMap<(u32, SmolStr), (Node, bool)>,
    active_aliases: FxHashSet<SourceSpan>,
    pure_names: FxHashMap<(u32, SmolStr), (PureSignature, bool)>,
    pure_nodes: Vec<Node>,
    active_pure: FxHashSet<SourceSpan>,
    pure_depths: FxHashMap<usize, usize>,
    style_alias_sites: FxHashSet<SourceSpan>,
    constant_sites: FxHashMap<SourceSpan, Entry>,
    pattern_references: FxHashMap<SourceSpan, Vec<PatternReference>>,
    module_scopes: Arc<[crate::asset::ModuleScope]>,
    module_names: Vec<SmolStr>,
    module_uris: Vec<SmolStr>,
    generic_symbols: FxHashMap<(u32, SmolStr), (usize, bool)>,
    physical_generics: FxHashMap<(SmolStr, SmolStr, SmolStr), usize>,
    generics: Vec<GenericDecl>,
    type_arguments: Locals,
    active_instances: Vec<InstanceKey>,
    instances: FxHashSet<InstanceKey>,
    type_instances: FxHashMap<InstanceKey, TypeId>,
    instance_types: FxHashMap<TypeId, InstanceKey>,
    instance_spellings: FxHashMap<SmolStr, TypeId>,
    alias_arguments: FxHashMap<InstanceKey, FxHashSet<TypeId>>,
    type_site_arguments: FxHashMap<SourceSpan, FxHashSet<TypeId>>,
    applied_alias_arguments: FxHashSet<TypeId>,
    nominal_defaults: FxHashMap<TypeId, Vec<FieldDefault>>,
    default_types: Vec<TypeId>,
    active_field_defaults: FxHashSet<(TypeId, SmolStr)>,
    checked_field_defaults: FxHashMap<(TypeId, SmolStr), Option<UiValue>>,
    template_instances: FxHashMap<InstanceKey, usize>,
    specialized_templates: Vec<(Node, bool)>,
    specialized_types: Vec<Node>,
    specialized_functions: FxHashMap<InstanceKey, Arc<ExpressionScope>>,
    next_instance_span: usize,
    source_template_count: usize,
    templates: TemplateNames,
    signatures: FxHashMap<usize, Locals>,
    globals: FxHashMap<u32, Locals>,
    contexts: FxHashMap<(u32, SmolStr), (ContextId, bool)>,
    context_decls: Vec<ContextDecl>,
    output_signatures: FxHashMap<usize, Locals>,
    slot_signatures: FxHashMap<usize, FxHashMap<SmolStr, Locals>>,
    slot_exports: FxHashMap<SourceSpan, Locals>,
    grid_receivers: FxHashSet<usize>,
    event_signatures: FxHashMap<usize, FxHashMap<SmolStr, Option<TypeId>>>,
    action_aliases: FxHashMap<(u32, SmolStr), SmolStr>,
    action_signatures: FxHashMap<SmolStr, Option<TypeId>>,
    tag_events: FxHashMap<SmolStr, Vec<crate::schema::EventDescriptor>>,
    tag_parts: FxHashMap<SmolStr, Vec<String>>,
    tag_uniforms: FxHashMap<SmolStr, Vec<crate::schema::UniformDescriptor>>,
    tag_arguments: FxHashMap<SmolStr, TagArguments>,
    adapters: FxHashMap<SmolStr, crate::schema::AdapterDescriptor>,
    cells: FxHashMap<TypeId, TypeId>,
    cell_region: Option<TypeId>,
    tag_outputs: FxHashMap<SmolStr, Vec<crate::schema::OutputDescriptor>>,
    exported_tokens: FxHashMap<SourceSpan, TypeId>,
    pattern_domains: FxHashMap<TypeId, Arc<MatchDomain>>,
    pattern_domain_work: usize,
}

type TemplateNames = FxHashMap<(u32, SmolStr), usize>;

struct GenericDecl {
    node: Arc<Node>,
    parameters: Vec<(SmolStr, TypeId)>,
    spelling: SmolStr,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct InstanceKey {
    symbol: usize,
    arguments: Vec<TypeId>,
}

struct ContextDecl {
    ty: TypeId,
    default: Option<Entry>,
}

#[derive(Clone)]
struct FieldDefault {
    name: SmolStr,
    ty: TypeId,
    entry: Entry,
}

fn formal_instance_variables(decl: &GenericDecl) -> Vec<TypeId> {
    decl.parameters.iter().map(|&(_, id)| id).collect()
}

struct PatternReference {
    offset: u32,
    ty: TypeId,
    case: SmolStr,
}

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

fn expression_span(mut span: SourceSpan, offset: usize) -> SourceSpan {
    let offset = offset.min(span.len);
    span.start += offset;
    span.len -= offset;
    span
}

impl Linker {
    fn register_contexts(&mut self, nodes: &[Node]) -> Parsed<()> {
        let mut declarations: Vec<_> = nodes.iter().filter(|node| node.tag == "@context").collect();
        declarations.sort_by_key(|node| {
            (
                self.module_uris.get(node.span.file_id as usize),
                node.span.start,
            )
        });
        let mut identities = FxHashMap::default();
        for node in declarations {
            let name = node.name()?;
            let ty = need(
                self.graph.declaration_type(node.span),
                node.span,
                "missing context type",
            )?;
            node.span.ensure(
                !self.graph.has_capability(ty),
                "context requires a wire value type",
            )?;
            let file = node.span.file_id;
            let identity = (
                self.module_uris.get(file as usize).cloned(),
                node.span.start,
            );
            let id = *identities.entry(identity).or_insert_with(|| {
                let id = ContextId(self.context_decls.len() as u32);
                self.context_decls.push(ContextDecl {
                    ty,
                    default: node.prop("default").cloned(),
                });
                id
            });
            node.span.ensure(
                self.contexts
                    .insert((file, name.into()), (id, node.exported))
                    .is_none(),
                "duplicate context declaration",
            )?;
        }
        Ok(())
    }

    fn context_symbol(&self, file: u32, name: &str) -> Option<ContextId> {
        visible_symbol(
            &self.contexts,
            &self.module_scopes,
            file,
            name,
            crate::asset::SymbolKind::Context,
        )
        .map(|(id, _)| *id)
    }

    fn check_context_reference(&self, span: SourceSpan, name: &str) -> Parsed<()> {
        span.ensure(
            self.context_symbol(span.file_id, name).is_none(),
            "context names can only be used in provide and consume",
        )
    }

    fn fold_context_defaults(&mut self, nodes: &mut [Node]) -> Parsed<()> {
        for index in 0..self.context_decls.len() {
            let decl = &self.context_decls[index];
            if let Some(mut entry) = decl.default.clone() {
                let ty = decl.ty;
                self.check_entry(&entry, ty, &Locals::default())?;
                let value = match &entry.value {
                    PropExpr::Expression(_) => self.static_value(&entry)?,
                    PropExpr::Literal(value) => value.clone(),
                    _ => {
                        return Err(invalid(
                            entry.span,
                            "context default must be compile-time pure",
                        ));
                    }
                };
                self.check_literal(entry.span, ty, &value)?;
                entry.value = PropExpr::Literal(value);
                self.context_decls[index].default = Some(entry);
            }
        }
        self.graph.context_defaults = self
            .context_decls
            .iter()
            .map(|decl| decl.default.as_ref().and_then(Entry::literal))
            .collect();
        for node in nodes.iter_mut().filter(|node| node.tag == "@context") {
            let id = self.contexts[&(node.span.file_id, node.name()?.into())].0;
            let decl = &self.context_decls[id.0 as usize];
            let mut entries: Vec<_> = node
                .entries
                .iter()
                .filter(|entry| entry.field() != "default")
                .cloned()
                .collect();
            entries.extend(decl.default.clone());
            entries.push(literal(
                node.span,
                Some("@context-id"),
                UiValue::U64(u64::from(id.0)),
            ));
            node.entries = entries.into();
        }
        Ok(())
    }

    fn link_context_use(&mut self, node: &mut Node, scope: &Locals) -> Parsed<()> {
        if !matches!(node.tag.as_str(), "provide" | "consume") {
            return Ok(());
        }
        let name = node.name()?;
        let id = self
            .context_symbol(node.span.file_id, name)
            .ok_or_else(|| {
                invalid(
                    node.span,
                    format!("unknown, private or ambiguous context `{name}`"),
                )
            })?;
        let decl = &self.context_decls[id.0 as usize];
        let ty = decl.ty;
        let mut entries = node.entries.to_vec();
        if node.tag == "consume" {
            if let Some(annotated) = self.graph.declaration_type(node.span) {
                node.span.ensure(
                    annotated == ty,
                    "consume annotation must equal the context type",
                )?;
            }
            let fallback = node.prop("default");
            if node.flag("inout-required") {
                node.span.ensure(
                    fallback.is_none(),
                    "required context route cannot have a fallback",
                )?;
            } else {
                node.span.ensure(
                    fallback.is_some() || decl.default.is_some(),
                    "context consume requires a local fallback or declaration default",
                )?;
            }
            let (kind, nullable) = self.graph.storage(ty);
            let kind = if nullable {
                format!("{kind}?")
            } else {
                kind.to_owned()
            };
            entries.push(literal(node.span, Some("type"), kind));
        } else if node.flag("writable") {
            let entry = node.require_arg(1)?;
            let actual = self.writable_type(entry, scope);
            entry.span.ensure(
                actual == Some(ty),
                "writable provider must match the declared context type",
            )?;
        }
        let value = if node.tag == "consume" {
            node.prop("default")
        } else if !node.flag("writable") {
            node.arg(1)
        } else {
            None
        };
        if let Some(entry) = value
            && let PropExpr::Token(path) = &entry.value
            && let Some(actual) = self.token_type(entry.span.file_id, path, scope)
        {
            entry.span.ensure(
                self.graph.assignable(actual, ty),
                "context token type does not match its declaration",
            )?;
        }
        self.graph.declarations.insert(node.span, ty);
        entries.push(literal(
            node.span,
            Some("@context-id"),
            UiValue::U64(u64::from(id.0)),
        ));
        node.entries = entries.into();
        Ok(())
    }

    fn token_type(&mut self, file: u32, path: &str, scope: &Locals) -> Option<TypeId> {
        if let Some(ty) = crate::environment::system_type(path) {
            let name = match ty.kind {
                ValueKind::Bool => "Bool",
                ValueKind::Str => "String",
                ValueKind::I64 => "Int",
                ValueKind::F64 => "Number",
                ValueKind::Vec4 => "Vec4",
                _ => return None,
            };
            let id = self.scalar_type(name)?;
            return Some(if ty.nullable { self.nullable(id) } else { id });
        }
        let _ = path.strip_prefix('$')?;
        scope.get(path).copied().or_else(|| {
            self.module_scopes
                .get(file as usize)
                .and_then(|scope| scope.resolve(crate::asset::SymbolKind::Token, path))
                .and_then(|symbol| self.exported_tokens.get(&symbol.span).copied())
        })
    }

    fn check_host_type(&self, node: &Node, ty: TypeId) -> Parsed<()> {
        // Direct host resource declarations have their existing typed capability contracts.
        // Instantiations and context values travel through the value representation.
        let monomorphized = self.graph.type_contains(ty, |ty| match ty {
            Type::Nominal(index) => self.graph.nominal_arguments.contains_key(index),
            Type::List(_) | Type::Map(_) | Type::Consensus(_) => true,
            _ => false,
        });
        let alias_capability = std::iter::once(node)
            .chain(&node.children)
            .filter_map(|node| node.prop("@type"))
            .filter_map(|entry| self.type_site_arguments.get(&entry.span))
            .flatten()
            .any(|&argument| self.graph.has_capability(argument));
        node.span.ensure(
            !(monomorphized && self.graph.has_capability(ty) || alias_capability),
            "non-wire capability at a monomorphized host boundary",
        )
    }

    fn formal_instance(&self, symbol: usize) -> InstanceKey {
        InstanceKey {
            symbol,
            arguments: formal_instance_variables(&self.generics[symbol]),
        }
    }

    fn explicit_instance(
        &mut self,
        span: SourceSpan,
        symbol: usize,
        syntax: &SyntaxNode,
    ) -> Parsed<InstanceKey> {
        let arguments = children(syntax, K::TypeExpr)
            .map(|ty| self.read_syntax(span, &ty))
            .collect::<Parsed<Vec<_>>>()?;
        span.ensure(
            arguments.len() == self.generics[symbol].parameters.len(),
            "wrong number of type arguments",
        )?;
        Ok(InstanceKey { symbol, arguments })
    }

    fn inferred_instance(
        &self,
        span: SourceSpan,
        symbol: usize,
        bindings: &FxHashMap<TypeId, TypeId>,
    ) -> Parsed<InstanceKey> {
        let arguments = self.generics[symbol]
            .parameters
            .iter()
            .map(|(_, param)| bindings.get(param).copied())
            .collect::<Option<_>>();
        Ok(InstanceKey {
            symbol,
            arguments: need(arguments, span, INFER_GENERIC)?,
        })
    }

    fn unify(
        &self,
        span: SourceSpan,
        variables: &[TypeId],
        formal: TypeId,
        actual: TypeId,
        bindings: &mut FxHashMap<TypeId, TypeId>,
    ) -> Parsed<()> {
        let actual_type = &self.graph.types[actual.0];
        if matches!(actual_type, Type::Scalar(_, ValueKind::Null)) && !self.graph.opaque(actual) {
            return Ok(());
        }
        if variables.contains(&formal) {
            if let Some(&previous) = bindings.get(&formal) {
                // A record literal takes its nominal type from the bound parameter.
                // The contextual check of the argument validates its fields.
                if matches!(actual_type, Type::Record(_))
                    && matches!(
                        self.graph.nominal_type(self.graph.nonnull(previous)),
                        Some((_, Members::Struct(_)))
                    )
                {
                    return Ok(());
                }
                if !self.graph.assignable(actual, previous) {
                    span.ensure(
                        self.graph.assignable(previous, actual),
                        "conflicting inferred type arguments",
                    )?;
                    bindings.insert(formal, actual);
                }
            } else {
                bindings.insert(formal, actual);
            }
            return Ok(());
        }
        match (&self.graph.types[formal.0], actual_type) {
            (Type::Nullable(inner), _) => self.unify(
                span,
                variables,
                *inner,
                self.graph.nonnull(actual),
                bindings,
            )?,
            (_, Type::Nullable(inner)) => self.unify(span, variables, formal, *inner, bindings)?,
            (Type::List(formal), Type::List(actual))
            | (Type::Map(formal), Type::Map(actual))
            | (Type::Consensus(formal), Type::Consensus(actual))
            | (Type::Action(Some(formal)), Type::Action(Some(actual))) => {
                self.unify(span, variables, *formal, *actual, bindings)?;
            }
            (Type::Map(item), Type::Record(fields)) => {
                for (_, actual) in fields {
                    self.unify(span, variables, *item, *actual, bindings)?;
                }
            }
            (Type::Nominal(index), Type::Record(fields)) => {
                if let Members::Struct(members) = &self.graph.nominal[*index].1 {
                    for (name, actual) in fields {
                        if let Some((_, formal, _)) =
                            members.iter().find(|(field, ..)| field == name)
                        {
                            self.unify(span, variables, *formal, *actual, bindings)?;
                        }
                    }
                }
            }
            (Type::Nominal(_), Type::Nominal(_)) => {
                if let Some((formal, actual)) = self
                    .instance_types
                    .get(&formal)
                    .zip(self.instance_types.get(&actual))
                    && formal.symbol == actual.symbol
                {
                    for (&formal, &actual) in formal.arguments.iter().zip(&actual.arguments) {
                        self.unify(span, variables, formal, actual, bindings)?;
                    }
                } else if let (Type::Nominal(a), Type::Nominal(b)) =
                    (&self.graph.types[formal.0], actual_type)
                    && self.graph.nominal[*a].0 == "VirtualCell"
                    && self.graph.nominal[*b].0 == "VirtualCell"
                {
                    self.unify(
                        span,
                        variables,
                        self.graph.nominal_arguments[a][0],
                        self.graph.nominal_arguments[b][0],
                        bindings,
                    )?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn infer_argument(&mut self, entry: &Entry, scope: &Locals) -> Option<TypeId> {
        match &entry.value {
            PropExpr::Expression(_) => {
                self.inference_type(entry.span, &entry_body(entry).ok()?.0, scope)
            }
            PropExpr::WriteTarget(_) => self.writable_type(entry, scope),
            _ => self.infer_entry(entry, scope),
        }
    }

    fn writable_type(&mut self, entry: &Entry, scope: &Locals) -> Option<TypeId> {
        let PropExpr::WriteTarget(path) = &entry.value else {
            return None;
        };
        let path_type = |name: &str| {
            if let Some(&id) = scope.get(name) {
                return Some(id);
            }
            let mut fields = name.split('.');
            let head = *scope.get(fields.next()?)?;
            fields.try_fold(head, |id, field| self.graph.member_type(id, field))
        };
        let access = crate::expr::resolve_path_access(path, |name| {
            self.graph.expr_type(path_type(name)?).map(|ty| ty.kind)
        })
        .ok()?;
        let ty = path_type(access.base)?;
        if access.channel.is_some() {
            let number = self.scalar_type("Float")?;
            return Some(if ty == self.graph.nonnull(ty) {
                number
            } else {
                self.nullable(number)
            });
        }
        Some(ty)
    }

    fn inference_type(
        &mut self,
        span: SourceSpan,
        expr: &SyntaxNode,
        scope: &Locals,
    ) -> Option<TypeId> {
        match expr.kind() {
            K::ParenExpr => self.inference_type(span, &expressions(expr).next()?, scope),
            K::RecordExpr => {
                let mut fields = Vec::new();
                for field in children(expr, K::RecordField) {
                    if has_token(&field, K::Ellipsis) {
                        let value = expressions(&field).next()?;
                        if let Some(ty) = self.inference_type(span, &value, scope)
                            && matches!(self.graph.nominal_type(ty), Some((_, Members::Struct(_))))
                        {
                            return Some(ty);
                        }
                        continue;
                    }
                    let name = tokens(&field).next()?.text().into();
                    let ty = if let Some(value) = expressions(&field).next() {
                        self.inference_type(span, &value, scope)
                    } else {
                        scope.get(&name).copied()
                    };
                    if let Some(ty) = ty {
                        fields.push((name, ty));
                    }
                }
                fields
                    .sort_unstable_by(|(left, _), (right, _): &(SmolStr, TypeId)| left.cmp(right));
                Some(self.intern(Type::Record(fields)))
            }
            K::ListExpr => {
                let mut item = None;
                for value in expr.children() {
                    let next = if value.kind() == K::ListSpread {
                        let next =
                            self.inference_type(span, &expressions(&value).next()?, scope)?;
                        match self.graph.types[next.0] {
                            Type::List(item) => Some(item),
                            _ => None,
                        }
                    } else {
                        self.inference_type(span, &value, scope)
                    };
                    item = self.join_branch(span, item, next).ok()?;
                }
                Some(self.intern(Type::List(item?)))
            }
            K::CallExpr | K::NameExpr => self
                .infer_expr(span, expr, scope)
                .or_else(|| self.check_name(span, expr, None, scope).ok().flatten()),
            _ => self.infer_expr(span, expr, scope),
        }
    }

    fn function_argument_types(&mut self, key: &InstanceKey) -> Parsed<(Vec<TypeId>, TypeId)> {
        let definition = Arc::clone(&self.generics[key.symbol].node);
        self.with_arguments(key, |linker| {
            let mut read = |node: &Node| {
                let entry = need(
                    node.prop("@type"),
                    node.span,
                    "missing function declaration type",
                )?;
                linker.read(entry.span, entry.require_text("invalid function type")?)
            };
            let params = definition
                .children
                .iter()
                .map(&mut read)
                .collect::<Parsed<_>>()?;
            Ok((params, read(&definition)?))
        })
    }

    fn check_generic_function(
        &mut self,
        span: SourceSpan,
        expr: &SyntaxNode,
        symbol: usize,
        explicit: Option<&SyntaxNode>,
        expected: Option<TypeId>,
        scope: &Locals,
    ) -> Parsed<TypeId> {
        let args: Vec<_> = expressions(expr).collect();
        span.ensure(
            child(expr, K::RecordField).is_none()
                && args.len() == self.generics[symbol].node.children.len(),
            "pure function expects its declared positional arguments",
        )?;
        let key = if let Some(explicit) = explicit {
            self.explicit_instance(span, symbol, explicit)?
        } else {
            let formal = self.formal_instance(symbol);
            let (params, result) = self.function_argument_types(&formal)?;
            let mut bindings = FxHashMap::default();
            if let Some(expected) = expected {
                self.unify(span, &formal.arguments, result, expected, &mut bindings)?;
            }
            for (arg, formal_ty) in args.iter().zip(params) {
                if let Some(actual) = self.inference_type(span, arg, scope) {
                    self.unify(span, &formal.arguments, formal_ty, actual, &mut bindings)?;
                }
            }
            self.inferred_instance(span, symbol, &bindings)?
        };
        let (params, result) = self.function_argument_types(&key)?;
        for (arg, ty) in args.iter().zip(params) {
            let found = self.check_expr(span, arg, Some(ty), scope)?;
            span.ensure(
                found.is_some(),
                "cannot determine pure function argument type",
            )?;
        }
        let function = self.instance_function(span, key)?;
        self.graph
            .generic_calls
            .insert((span, expr.range()), function);
        Ok(result)
    }

    fn infer_enum_instance(
        &mut self,
        span: SourceSpan,
        expr: &SyntaxNode,
        symbol: usize,
        case: &str,
        expected: Option<TypeId>,
        scope: &Locals,
    ) -> Parsed<InstanceKey> {
        let formal = self.formal_instance(symbol);
        let mut bindings = FxHashMap::default();
        let ty = self.instance_type(span, formal.clone())?;
        if let Some(expected) = expected {
            self.unify(span, &formal.arguments, ty, expected, &mut bindings)?;
        }
        let payload = self
            .graph
            .case(ty, case)
            .ok_or_else(|| invalid(span, format!("unknown enum case `{case}`")))?;
        if let Some(payload) = payload {
            if let Type::PayloadFields(fields) = self.graph.types[payload.0].clone() {
                for arg in children(expr, K::RecordField) {
                    let name = tokens(&arg).next();
                    if let Some(formal_ty) = name.and_then(|name| {
                        fields
                            .iter()
                            .find_map(|(field, ty)| (field == name.text()).then_some(*ty))
                    }) && let Some(actual) = expressions(&arg)
                        .next()
                        .and_then(|arg| self.inference_type(span, &arg, scope))
                    {
                        self.unify(span, &formal.arguments, formal_ty, actual, &mut bindings)?;
                    }
                }
            } else if let Some(actual) = expressions(expr)
                .next()
                .and_then(|arg| self.inference_type(span, &arg, scope))
            {
                self.unify(span, &formal.arguments, payload, actual, &mut bindings)?;
            }
        }
        self.inferred_instance(span, symbol, &bindings)
    }

    fn register_generic(&mut self, node: &Node) -> Parsed<()> {
        let name = node.name()?;
        let file = node.span.file_id;
        let identity = self
            .module_uris
            .get(file as usize)
            .map(|uri| (uri.clone(), node.tag.clone(), SmolStr::new(name)));
        let symbol = identity
            .as_ref()
            .and_then(|key| self.physical_generics.get(key))
            .copied();
        let index = symbol.unwrap_or(self.generics.len());
        node.span.ensure(
            self.generic_symbols
                .insert((file, name.into()), (index, node.exported))
                .is_none(),
            "duplicate generic declaration",
        )?;
        if symbol.is_some() {
            return Ok(());
        }
        let mut parameters = Vec::new();
        let mut seen = FxHashSet::default();
        let params = node.text("@type-params").unwrap_or_default();
        for parameter in params
            .trim_matches(['<', '>'])
            .split(',')
            .filter(|p| !p.is_empty())
        {
            node.span.ensure(
                parameter
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_uppercase)
                    && parameter.bytes().all(|byte| byte.is_ascii_alphanumeric())
                    && seen.insert(parameter),
                "generic parameters must be unique uppercase type identifiers",
            )?;
            let placeholder = self.intern(Type::Scalar(
                format!("{TYPE_PARAMETER}{index}:{parameter}").into(),
                ValueKind::Null,
            ));
            parameters.push((parameter.into(), placeholder));
        }
        node.span
            .ensure(!parameters.is_empty(), "empty type parameter list")?;
        if let Some(identity) = identity {
            self.physical_generics.insert(identity, index);
        }
        let spelling = self.qualified_type(file, name);
        self.generics.push(GenericDecl {
            node: Arc::new(node.clone()),
            parameters,
            spelling,
        });
        Ok(())
    }

    fn qualified_type(&self, file: u32, name: &str) -> SmolStr {
        let module = self
            .module_names
            .get(file as usize)
            .map_or("main", SmolStr::as_str);
        format!("{module}::{name}").into()
    }

    fn generic(&self, file: u32, name: &str, kind: crate::asset::SymbolKind) -> Option<usize> {
        visible_symbol(&self.generic_symbols, &self.module_scopes, file, name, kind)
            .map(|(index, _)| *index)
    }

    fn generic_type(&self, file: u32, name: &str) -> Option<usize> {
        self.generic(file, name, crate::asset::SymbolKind::Type)
            .filter(|&i| {
                matches!(
                    self.generics[i].node.tag.as_str(),
                    "@struct" | "@enum" | "@alias"
                )
            })
    }

    fn generic_template(&self, file: u32, name: &str) -> Option<usize> {
        self.generic(file, name, crate::asset::SymbolKind::Template)
            .filter(|&i| self.generics[i].node.tag == "template")
    }

    fn with_arguments<T>(
        &mut self,
        key: &InstanceKey,
        run: impl FnOnce(&mut Self) -> Parsed<T>,
    ) -> Parsed<T> {
        let arguments = self.generics[key.symbol]
            .parameters
            .iter()
            .zip(&key.arguments)
            .map(|((name, _), ty)| (name.clone(), *ty))
            .collect();
        let previous = std::mem::replace(&mut self.type_arguments, arguments);
        let result = run(self);
        self.type_arguments = previous;
        result
    }

    fn enter_instance(&mut self, span: SourceSpan, key: &InstanceKey) -> Parsed<()> {
        if let Some(previous) = self
            .active_instances
            .iter()
            .find(|active| active.symbol == key.symbol)
        {
            let name = &self.generics[key.symbol].spelling;
            return Err(invalid(
                span,
                if previous.arguments == key.arguments {
                    format!("recursive specialization of `{name}`")
                } else {
                    format!("polymorphic recursion through `{name}`")
                },
            ));
        }
        span.ensure(
            self.active_instances.len() < MAX_GENERIC_NESTING_DEPTH
                && key
                    .arguments
                    .iter()
                    .all(|&ty| self.generic_depth(ty) < MAX_GENERIC_NESTING_DEPTH),
            "max_generic_nesting_depth exceeded",
        )?;
        span.ensure(
            self.instances.contains(key) || self.instances.len() < MAX_MONOMORPHIZED_INSTANCES,
            "max_monomorphized_instances exceeded",
        )?;
        self.instances.insert(key.clone());
        self.active_instances.push(key.clone());
        Ok(())
    }

    fn generic_depth(&self, id: TypeId) -> usize {
        match self.graph.types[id.0] {
            Type::Nominal(index) => self.graph.nominal_arguments.get(&index).map_or(0, |args| {
                1 + args
                    .iter()
                    .map(|&ty| self.generic_depth(ty))
                    .max()
                    .unwrap_or(0)
            }),
            Type::List(inner)
            | Type::Map(inner)
            | Type::Nullable(inner)
            | Type::Consensus(inner)
            | Type::Action(Some(inner)) => 1 + self.generic_depth(inner),
            _ => 0,
        }
    }

    fn is_concrete(&self, key: &InstanceKey) -> bool {
        key.arguments.iter().all(|&id| self.is_ground(id))
    }

    fn is_ground(&self, id: TypeId) -> bool {
        let base = self.graph.nonnull(id);
        match self.graph.types[base.0] {
            Type::Nominal(index) => self
                .graph
                .nominal_arguments
                .get(&index)
                .is_none_or(|args| args.iter().all(|&ty| self.is_ground(ty))),
            Type::List(inner)
            | Type::Map(inner)
            | Type::Consensus(inner)
            | Type::Action(Some(inner)) => self.is_ground(inner),
            _ => !self.graph.opaque(id),
        }
    }

    fn instance_spelling(&self, span: SourceSpan, key: &InstanceKey) -> Parsed<SmolStr> {
        let generic = &self.generics[key.symbol];
        let args = key
            .arguments
            .iter()
            .map(|&ty| self.canonical_argument(ty))
            .collect::<Option<Vec<_>>>();
        let args = need(
            args,
            span,
            "generic argument requires a named value type or type annotation",
        )?;
        let name = format!("{}<{}>", generic.spelling, args.join(","));
        span.ensure(
            name.len() <= MAX_CONSTANT_STRING_BYTES,
            "monomorphized type name limit exceeded",
        )?;
        Ok(name.into())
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

    fn instance_type(&mut self, span: SourceSpan, key: InstanceKey) -> Parsed<TypeId> {
        if let Some(&id) = self.type_instances.get(&key) {
            return Ok(id);
        }
        self.enter_instance(span, &key)?;
        let result = self.with_arguments(&key, |linker| linker.link_instance_type(span, &key));
        self.active_instances.pop();
        let ty = result?;
        self.type_instances.insert(key, ty);
        Ok(ty)
    }

    fn link_instance_type(&mut self, span: SourceSpan, key: &InstanceKey) -> Parsed<TypeId> {
        let definition = Arc::clone(&self.generics[key.symbol].node);
        if definition.tag == "@alias" {
            let ty = need(
                definition.prop("@type"),
                definition.span,
                "missing alias type",
            )?;
            let (id, mut arguments) =
                self.read_type(ty.span, ty.require_text("invalid alias type")?)?;
            arguments.extend(key.arguments.iter().copied());
            arguments.insert(id);
            self.alias_arguments.insert(key.clone(), arguments);
            return Ok(id);
        }
        let concrete = self.is_concrete(key);
        let name = self.instance_spelling(span, key)?;
        let index = self.graph.nominal.len();
        self.graph
            .nominal
            .push((name.clone(), Members::Struct(Vec::new())));
        let id = self.intern(Type::Nominal(index));
        self.link_nominal_members(index, &definition)?;
        self.graph
            .nominal_arguments
            .insert(index, key.arguments.clone());
        self.instance_types.insert(id, key.clone());
        self.graph.generic_origins.insert(id, key.symbol);
        if let Some(uri) = self.module_uris.get(definition.span.file_id as usize) {
            self.graph.nominal_modules.insert(index, uri.clone());
        }
        if concrete
            || definition
                .children
                .iter()
                .any(|member| member.prop("default").is_some())
        {
            let mut instance = self.instance_node(&definition, &name);
            self.link_declarations(&mut instance)?;
            self.graph.declarations.insert(instance.span, id);
            let defaults: Vec<_> = instance
                .children
                .iter()
                .filter_map(|member| {
                    Some(FieldDefault {
                        name: member.name().ok()?.into(),
                        ty: self.graph.declaration_type(member.span)?,
                        entry: member.prop("default")?.clone(),
                    })
                })
                .collect();
            if !defaults.is_empty() {
                self.nominal_defaults.insert(id, defaults);
                self.default_types.push(id);
            }
            if concrete {
                self.specialized_types.push(instance);
            }
        }
        Ok(id)
    }

    fn instance_node(&mut self, definition: &Node, name: &str) -> Node {
        fn rebase(linker: &mut Linker, span: SourceSpan) -> SourceSpan {
            let next = SourceSpan {
                start: linker.next_instance_span,
                ..span
            };
            linker.next_instance_span += span.len + 1;
            linker
                .graph
                .authored_spans
                .insert((next.file_id, next.start), span);
            next
        }
        fn clone_node(linker: &mut Linker, node: &Node) -> Node {
            Node {
                span: rebase(linker, node.span),
                entries: node
                    .entries
                    .iter()
                    .filter(|entry| entry.field() != "@type-params")
                    .cloned()
                    .map(|mut entry| {
                        entry.span = rebase(linker, entry.span);
                        entry
                    })
                    .collect(),
                children: node
                    .children
                    .iter()
                    .map(|child| clone_node(linker, child))
                    .collect(),
                tag: node.tag.clone(),
                exported: node.exported,
                has_block: node.has_block,
            }
        }
        let mut instance = clone_node(self, definition);
        let name_entry = Arc::make_mut(&mut instance.entries)
            .iter_mut()
            .find(|entry| entry.name.is_none())
            .expect("generic declaration name");
        name_entry.value = PropExpr::Literal(UiValue::from(name));
        instance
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
        let name = match name {
            "UInt" | "U64" => "u64",
            "Float" | "F64" => "Number",
            "I64" => "Int",
            _ => name,
        };
        Some(self.intern(Type::Scalar(name.into(), scalar(name)?)))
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

    fn resolve_alias(&mut self, node: &Node) -> Parsed<TypeId> {
        if let Some(id) = self.graph.declaration_type(node.span) {
            return Ok(id);
        }
        node.span.ensure(
            self.active_aliases.len() < MAX_WIRE_DEPTH,
            "type alias depth exceeded",
        )?;
        if !self.active_aliases.insert(node.span) {
            return Err(invalid(
                node.span,
                format!("cyclic type alias `{}`", node.name()?),
            ));
        }
        let entry = need(node.prop("@type"), node.span, "missing alias type")?;
        let arguments = std::mem::take(&mut self.type_arguments);
        let resolved = self.read(entry.span, entry.as_str().unwrap_or_default());
        self.type_arguments = arguments;
        self.active_aliases.remove(&node.span);
        let id = resolved?;
        self.graph.declarations.insert(node.span, id);
        Ok(id)
    }

    fn read(&mut self, scope: SourceSpan, source: &str) -> Parsed<TypeId> {
        let (id, arguments) = self.read_type(scope, source)?;
        if !arguments.is_empty() {
            self.type_site_arguments.insert(scope, arguments);
        }
        Ok(id)
    }

    fn read_type(
        &mut self,
        scope: SourceSpan,
        source: &str,
    ) -> Parsed<(TypeId, FxHashSet<TypeId>)> {
        let parse = fret_syntax::parse_type(source);
        if let Some(diagnostic) = parse.diagnostics().first() {
            return Err(invalid(scope, diagnostic.message.clone()));
        }
        let syntax = need(
            child(&parse.root(), K::TypeExpr),
            scope,
            "missing declared type",
        )?;
        let outer = std::mem::take(&mut self.applied_alias_arguments);
        let result = self.read_syntax(scope, &syntax);
        let arguments = std::mem::replace(&mut self.applied_alias_arguments, outer);
        Ok((result?, arguments))
    }

    fn read_syntax(&mut self, scope: SourceSpan, syntax: &SyntaxNode) -> Parsed<TypeId> {
        let ty = if let Some(name) = child(syntax, K::Name) {
            let name = compact(&name);
            let args = children(syntax, K::TypeExpr).collect::<Vec<_>>();
            let mut spelling = compact(syntax);
            let nullable = has_token(syntax, K::Question);
            if nullable {
                spelling.pop();
            }
            let instance = if let Some(&id) = self.instance_spellings.get(spelling.as_str()) {
                Some(id)
            } else if let Some(&ty) = self.type_arguments.get(name.as_str()) {
                scope.ensure(args.is_empty(), "type parameter takes no type arguments")?;
                Some(ty)
            } else if let Some(symbol) = self.generic_type(scope.file_id, &name) {
                scope.ensure(
                    args.len() == self.generics[symbol].parameters.len(),
                    "generic type requires all type arguments",
                )?;
                let arguments = args
                    .iter()
                    .map(|arg| self.read_syntax(scope, arg))
                    .collect::<Parsed<_>>()?;
                let key = InstanceKey { symbol, arguments };
                let id = self.instance_type(scope, key.clone())?;
                if let Some(arguments) = self.alias_arguments.get(&key) {
                    self.applied_alias_arguments
                        .extend(arguments.iter().copied());
                }
                Some(id)
            } else {
                None
            };
            if let Some(id) = instance {
                return Ok(if nullable { self.nullable(id) } else { id });
            }
            match (name.as_str(), args.as_slice()) {
                ("List" | "Map" | "Consensus" | "Action", [arg]) => {
                    let arg = self.read_syntax(scope, arg)?;
                    match name.as_str() {
                        "List" => Type::List(arg),
                        "Map" => Type::Map(arg),
                        "Consensus" => {
                            scope.ensure(
                                self.graph.nonnull(arg) == arg,
                                "Consensus does not accept a nullable argument",
                            )?;
                            self.intern(Type::Scalar("String".into(), ValueKind::Str));
                            Type::Consensus(arg)
                        }
                        _ => Type::Action(Some(arg)),
                    }
                }
                ("VirtualCell", [arg]) => {
                    let value = self.read_syntax(scope, arg)?;
                    let cell = self.virtual_cell(value);
                    self.graph.types[cell.0].clone()
                }
                ("VirtualRegion", []) => {
                    let region = self.virtual_region();
                    self.graph.types[region.0].clone()
                }
                ("Value" | "Any", []) => Type::Value,
                ("RowKey", []) => Type::RowKey,
                ("Size", []) => Type::Size,
                ("TrackSize", []) => Type::TrackSize,
                ("NodeRef", []) => Type::NodeRef,
                ("Action", []) => Type::Action(None),
                ("List" | "Map" | "Consensus" | "Action" | "VirtualCell", _) => {
                    return Err(invalid(
                        scope,
                        format!("invalid type arguments for `{name}`"),
                    ));
                }
                (_, []) => {
                    if let Some(id) = self.scalar_type(&name) {
                        self.graph.types[id.0].clone()
                    } else if let Some(id) = self.nominal(scope.file_id, &name) {
                        self.graph.types[id.0].clone()
                    } else if let Some((alias, _)) = visible_symbol(
                        &self.aliases,
                        &self.module_scopes,
                        scope.file_id,
                        &name,
                        crate::asset::SymbolKind::Type,
                    )
                    .cloned()
                    {
                        let id = self.resolve_alias(&alias)?;
                        if let Some(arguments) = alias
                            .prop("@type")
                            .and_then(|entry| self.type_site_arguments.get(&entry.span))
                        {
                            self.applied_alias_arguments
                                .extend(arguments.iter().copied());
                        }
                        self.graph.types[id.0].clone()
                    } else {
                        return Err(invalid(scope, format!("unknown type `{name}`")));
                    }
                }
                _ => {
                    return Err(invalid(
                        scope,
                        format!("invalid type arguments for `{name}`"),
                    ));
                }
            }
        } else {
            let mut values = Vec::new();
            for token in strings(syntax) {
                let value = crate::expr::decode_string(&token)
                    .map_err(|error| invalid(scope, error.to_string()))?
                    .into();
                scope.ensure(!values.contains(&value), "duplicate literal union member")?;
                values.push(value);
            }
            values.sort_unstable();
            Type::Union(values)
        };
        let id = self.intern(ty);
        Ok(if has_token(syntax, K::Question) {
            self.nullable(id)
        } else {
            id
        })
    }
}

fn scalar(name: &str) -> Option<ValueKind> {
    Some(match name {
        "Bool" => ValueKind::Bool,
        "Int" | "I64" | "Material" => ValueKind::I64,
        "u64" | "U64" | "UInt" => ValueKind::U64,
        "Number" | "Angle" | "Duration" | "Float" | "F64" => ValueKind::F64,
        "String" | "Filter" | "Role" | "PartName" | "RichText" | "Asset" => ValueKind::Str,
        "Length" => ValueKind::Length,
        "Color" => ValueKind::Color,
        "Vec2" => ValueKind::Vec2,
        "Vec3" => ValueKind::Vec3,
        "Vec4" => ValueKind::Vec4,
        "Texture" => ValueKind::Texture,
        "Null" => ValueKind::Null,
        "Object" => ValueKind::Object,
        _ => return None,
    })
}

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

pub(crate) fn portable_link(
    source: &UiBlueprint,
    tags: &[CustomTagSpec],
) -> Parsed<Arc<TypeGraph>> {
    let mut linker = Linker::default();
    for name in [
        "Null", "Bool", "Int", "u64", "Number", "String", "Length", "Color", "Vec2", "Vec3",
        "Vec4", "Texture", "RowKey",
    ] {
        let ty = linker.read(SourceSpan::default(), name)?;
        linker.nullable(ty);
    }
    let nominals = source
        .declarations
        .iter()
        .filter(|node| matches!(node.tag.as_str(), "@enum" | "@struct"))
        .map(|node| {
            let index = linker.reserve(node.span, node.name()?, node.exported)?;
            let ty = linker.intern(Type::Nominal(index));
            if node.name()?.contains('<') {
                linker.instance_spellings.insert(node.name()?.into(), ty);
            } else {
                linker.names.insert(
                    (
                        node.span.file_id,
                        linker.graph.nominal_qualified[&index].clone(),
                    ),
                    (ty, node.exported),
                );
            }
            linker.graph.declarations.insert(node.span, ty);
            Ok((index, node))
        })
        .collect::<Parsed<Vec<_>>>()?;
    link_registered_types(&mut linker, tags)?;
    for (index, node) in nominals {
        let name = node.name()?;
        if name.contains('<') {
            let parse = fret_syntax::parse_type(name);
            let syntax = need(
                child(&parse.root(), K::TypeExpr),
                node.span,
                "invalid IR instantiated type",
            )?;
            let base = need(
                child(&syntax, K::Name),
                node.span,
                "invalid IR instantiated type name",
            )?;
            let base = compact(&base);
            let args = children(&syntax, K::TypeExpr)
                .map(|arg| linker.read_syntax(node.span, &arg))
                .collect::<Parsed<Vec<_>>>()?;
            let spelling = args
                .iter()
                .map(|&ty| linker.canonical_argument(ty))
                .collect::<Option<Vec<_>>>();
            node.span.ensure(
                parse.diagnostics().is_empty()
                    && base.contains("::")
                    && !args.is_empty()
                    && spelling.is_some_and(|args| name == format!("{base}<{}>", args.join(","))),
                "IR instantiated type name must use canonical ground arguments",
            )?;
            linker.graph.nominal_arguments.insert(index, args);
        }
        linker.link_nominal_members(index, node)?;
    }
    linker.graph.type_names.extend(linker.names.clone());
    verify_acyclic(&linker.graph, SourceSpan::default())?;
    let mut context_types = FxHashMap::default();
    linker
        .graph
        .context_defaults
        .resize(source.declarations("@context").count(), None);
    for node in source.declarations("@context") {
        let id = need(context_id(node), node.span, "invalid IR context id")?;
        let ty = need(node.text("@type"), node.span, "missing IR context type")?;
        let ty = linker.read(node.span, ty)?;
        node.span.ensure(
            !linker.graph.has_capability(ty),
            "IR context requires a wire value type",
        )?;
        node.span.ensure(
            context_types.insert(id, ty).is_none(),
            "duplicate IR context id",
        )?;
        let slot = need(
            linker.graph.context_defaults.get_mut(id.0 as usize),
            node.span,
            "IR context ids must be dense",
        )?;
        if let Some(default) = node.prop("default") {
            let value = need(
                default.literal(),
                default.span,
                "IR context default requires a folded value",
            )?;
            *slot = Some(value.clone());
            linker.check_literal(default.span, ty, &value)?;
        }
        linker.graph.declarations.insert(node.span, ty);
    }
    SourceSpan::default().ensure(
        context_types
            .keys()
            .all(|id| (id.0 as usize) < context_types.len()),
        "IR context ids must be dense",
    )?;
    let mut nodes: Vec<_> = source
        .declarations
        .iter()
        .map(|node| (node, true))
        .collect();
    while let Some((node, top)) = nodes.pop() {
        nodes.extend(node.children.iter().map(|child| (child, false)));
        if let Some(entry) = node.prop("@virtual-adapter") {
            let adapter = need(
                entry.as_str().and_then(|id| linker.adapters.get(id)),
                entry.span,
                "unknown virtual adapter descriptor",
            )?;
            let payload = need(
                adapter.row_type.as_ref().or(adapter.cell_type.as_ref()),
                entry.span,
                "virtual adapter requires a payload type",
            )?
            .clone();
            let ty = linker.read(node.span, &payload)?;
            linker.graph.declarations.insert(node.span, ty);
        }
        if matches!(node.tag.as_str(), "provide" | "consume") {
            let id = need(
                context_id(node),
                node.span,
                "IR context use requires a nominal id",
            )?;
            let ty = *need(context_types.get(&id), node.span, "unknown IR context id")?;
            if let Some(spelling) = node.text("@type") {
                node.span.ensure(
                    linker.read(node.span, spelling)? == ty,
                    "invalid IR context type annotation",
                )?;
            }
            if node.tag == "consume" {
                let total = if node.flag("inout-required") {
                    node.prop("default").is_none()
                } else {
                    node.prop("default").is_some() || linker.graph.context_default(id).is_some()
                };
                node.span
                    .ensure(total, "IR context consume has no total value or route")?;
                node.span.ensure(
                    !node.flag("inout-required") || node.flag("inout"),
                    "IR required consumer must be writable",
                )?;
                let (kind, nullable) = linker.graph.storage(ty);
                let expected = if nullable {
                    format!("{kind}?")
                } else {
                    kind.into()
                };
                node.span.ensure(
                    node.text("type") == Some(expected.as_str()),
                    "IR consume storage does not match context type",
                )?;
            }
            linker.graph.declarations.insert(node.span, ty);
            continue;
        }
        if !matches!(
            node.tag.as_str(),
            "extern" | "state" | "computed" | "action" | "param" | "out" | "let" | "event"
        ) {
            continue;
        }
        if matches!(node.tag.as_str(), "action" | "event") && !node.children.is_empty() {
            let id = need(
                linker.payload_type(node)?,
                node.span,
                "missing IR action payload",
            )?;
            linker.graph.declarations.insert(node.span, id);
            if node.tag == "action" {
                linker.check_host_type(node, id)?;
            }
            continue;
        }
        let Some(entry) = node.prop("@type") else {
            node.span.ensure(
                matches!(node.tag.as_str(), "action" | "event" | "let"),
                "IR declaration is missing its type",
            )?;
            continue;
        };
        let id = linker.read(entry.span, entry.require_text("invalid IR type")?)?;
        if top && matches!(node.tag.as_str(), "state" | "extern" | "action") {
            linker.check_host_type(node, id)?;
        }
        let (storage, nullable) = linker.graph.storage(id);
        if node.tag == "extern" {
            node.span.ensure(
                node.arg(1).and_then(Entry::as_str) == Some(storage)
                    && node.prop("@nullable").is_some() == nullable,
                "IR extern metadata does not match its type",
            )?;
        } else if matches!(
            node.tag.as_str(),
            "state" | "computed" | "param" | "out" | "let"
        ) {
            let expected = if nullable {
                format!("{storage}?")
            } else {
                storage.to_owned()
            };
            node.span.ensure(
                node.text("type") == Some(&expected),
                "IR state metadata does not match its type",
            )?;
        }
        if let Some(codec) = node.text("@codec") {
            node.span.ensure(
                crate::action_wire::WireCodec::named(codec).is_some(),
                "unknown IR declaration codec",
            )?;
        }
        linker.graph.declarations.insert(node.span, id);
    }
    Ok(Arc::new(linker.graph))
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
                kind => linker.read(span, kind)?,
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
                    .map(|kind| linker.read(span, kind))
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

fn resolve_nodes(
    nodes: &mut [Node],
    file: u32,
    templates: &FxHashMap<(u32, SmolStr), usize>,
    tags: &[CustomTagSpec],
) -> Parsed<()> {
    for node in nodes {
        let base = node
            .tag
            .split_once("::<")
            .map_or(node.tag.as_str(), |(name, _)| name);
        if node.tag != "use" && templates.contains_key(&(file, base.into())) {
            node.span.ensure(
                crate::schema::registered_tag(tags, &node.tag).is_none(),
                "template conflicts with a registered tag",
            )?;
            let mut entries = node.entries.to_vec();
            entries.insert(0, literal(node.span, None, node.tag.clone()));
            node.entries = entries.into();
            node.tag = "use".into();
        }
        if let Some(marker) = node.prop("@empty-body") {
            let span = marker.span;
            node.entries = node
                .entries
                .iter()
                .filter(|entry| entry.field() != "@empty-body")
                .cloned()
                .collect();
            if node.tag == "use" {
                let mut name = literal(span, None, "default");
                name.annotation = Some("@empty-call-body".into());
                node.children.push(Node {
                    tag: "slot".into(),
                    entries: Arc::from([name]),
                    children: Vec::new(),
                    span,
                    exported: false,
                    has_block: true,
                });
            }
        }
        let roots = node
            .children
            .iter()
            .filter(|child| child.tag == "@root")
            .count();
        node.span.ensure(
            roots == 0 || (roots == 1 && node.tag == "use"),
            "root block requires a template call and may only appear once",
        )?;
        if roots != 0 {
            let mut entries = node.entries.to_vec();
            let index = node
                .children
                .iter()
                .position(|child| child.tag == "@root")
                .expect("one root override");
            entries.extend(node.children.remove(index).entries.iter().cloned());
            node.entries = entries.into();
        }
        if node.tag == "use" {
            for slot in node.children.iter_mut().filter(|child| child.tag == "slot") {
                let mut entries = slot.entries.to_vec();
                for entry in &mut entries {
                    let Some(name) = &entry.name else { continue };
                    if name.starts_with('@') {
                        continue;
                    }
                    let PropExpr::Expression(text) = &entry.value else {
                        return Err(invalid(entry.span, "slot alias must be a lexical name"));
                    };
                    entry
                        .span
                        .ensure(super::bindable(text), "slot alias must be a bindable name")?;
                    entry.name = Some(format!("@slot-import:{name}").into());
                    entry.value = PropExpr::Literal(UiValue::from(text.as_str()));
                }
                slot.entries = entries.into();
            }
        }
        resolve_nodes(&mut node.children, file, templates, tags)?;
    }
    Ok(())
}

pub(crate) const SPECIALIZED_TEMPLATE: &str = "@instance:";

pub(crate) fn template_origin(name: &str) -> &str {
    if name.starts_with(SPECIALIZED_TEMPLATE) {
        return name.split_once('<').map_or(name, |(base, _)| base);
    }
    name
}

impl Linker {
    fn register_template_signature(&mut self, index: usize, declaration: &Node) -> Parsed<()> {
        let mut events = FxHashMap::default();
        let mut params = Locals::default();
        let mut outputs = Locals::default();
        for child in &declaration.children {
            let ty = self.graph.declaration_type(child.span);
            match child.tag.as_str() {
                "event" => child.span.ensure(
                    events.insert(child.name()?.into(), ty).is_none(),
                    "duplicate template event",
                )?,
                "param" => {
                    if let Some(ty) = ty {
                        params.insert(child.name()?.into(), ty);
                    }
                }
                "out" => {
                    if let Some(ty) = ty {
                        child.span.ensure(
                            outputs.insert(child.name()?.into(), ty).is_none(),
                            "duplicate template output",
                        )?;
                    }
                }
                _ => {}
            }
        }
        self.event_signatures.insert(index, events);
        self.signatures.insert(index, params);
        self.output_signatures.insert(index, outputs);
        Ok(())
    }

    fn check_declaration(&mut self, index: usize, node: &mut Node) -> Parsed<()> {
        let mut locals = self
            .globals
            .get(&node.span.file_id)
            .cloned()
            .unwrap_or_default();
        if let Some(events) = self.event_signatures.get(&index) {
            for (name, payload) in events {
                let prefix = if payload.is_some() {
                    "self::"
                } else {
                    "@event-none:"
                };
                locals.insert(
                    format!("{prefix}{name}").into(),
                    payload.unwrap_or(TypeId(usize::MAX)),
                );
            }
        }
        self.check_node(node, &mut locals, None)?;
        if node.tag == "template" {
            self.finish_slot_signature(index, &node.children);
            if grid_receiver(&node.children, &self.templates, &self.grid_receivers) {
                self.grid_receivers.insert(index);
            }
        }
        Ok(())
    }

    fn check_document(&mut self, source: &mut UiBlueprint, tags: &[CustomTagSpec]) -> Parsed<()> {
        for generic in &mut self.generics {
            if generic.node.tag == "template" {
                let node = Arc::make_mut(&mut generic.node);
                resolve_nodes(&mut node.children, node.span.file_id, &self.templates, tags)?;
            }
        }
        let order = declaration_order(&source.declarations, &self.templates)?;
        for index in order {
            let declaration = &mut source.declarations[index];
            if declaration.prop("@type-params").is_none()
                && !matches!(
                    declaration.tag.as_str(),
                    "@alias" | "@const" | "@fn" | "@context"
                )
            {
                self.check_declaration(index, declaration)?;
            }
        }
        // Check each definition with opaque arguments, independently of the concrete calls.
        // This also diagnoses errors in exported definitions with no call in the entry module.
        for symbol in 0..self.generics.len() {
            let generic = &self.generics[symbol];
            let span = generic.node.span;
            let key = InstanceKey {
                symbol,
                arguments: generic.parameters.iter().map(|&(_, ty)| ty).collect(),
            };
            match generic.node.tag.as_str() {
                "template" => {
                    self.instance_template(span, key)?;
                }
                "@fn" => {
                    self.instance_function(span, key)?;
                }
                "@struct" => {
                    let ty = self.instance_type(span, key)?;
                    self.check_field_defaults(ty)?;
                }
                _ => {
                    self.instance_type(span, key)?;
                }
            }
        }
        self.finish_field_defaults()?;
        let mut indexes = FxHashMap::default();
        let original = std::mem::take(&mut source.declarations);
        for (index, node) in original.into_iter().enumerate() {
            if node.tag != super::aliases::STYLE_LET && node.prop("@type-params").is_none() {
                indexes.insert(index, source.declarations.len());
                source.declarations.push(node);
            }
        }
        for (offset, (node, concrete)) in std::mem::take(&mut self.specialized_templates)
            .into_iter()
            .enumerate()
        {
            if concrete {
                indexes.insert(
                    self.source_template_count + offset,
                    source.declarations.len(),
                );
                source.declarations.push(node);
            }
        }
        source.declarations.append(&mut self.specialized_types);
        if !self.style_alias_sites.is_empty() {
            fn erase(nodes: &mut Vec<Node>) {
                nodes.retain(|node| node.tag != super::aliases::STYLE_LET);
                for node in nodes {
                    erase(&mut node.children);
                }
            }
            erase(&mut source.declarations);
            let sites = &self.style_alias_sites;
            let keep = |span: &SourceSpan| !sites.contains(span);
            self.graph.expr_types.retain(|(span, _), _| keep(span));
            self.graph.value_patterns.retain(|(span, _), _| keep(span));
            self.graph.constructors.retain(|(span, _), _| keep(span));
            self.graph.action_values.retain(|(span, _), _| keep(span));
            self.graph.generic_calls.retain(|(span, _), _| keep(span));
            self.graph
                .generic_defaults
                .retain(|(span, _), _| keep(span));
        }
        self.templates.retain(|_, index| {
            if let Some(&mapped) = indexes.get(index) {
                *index = mapped;
                true
            } else {
                false
            }
        });
        super::output_cycles::check(
            &source.declarations,
            &self.templates,
            &self.tag_outputs,
            &self.graph,
        )?;
        self.graph.warnings = deprecation_warnings(source, self, &self.templates)?;
        source
            .declarations
            .retain(|node| !matches!(node.tag.as_str(), "@alias" | "@const" | "@fn"));
        Ok(())
    }

    fn specialize_template_call(&mut self, node: &mut Node, scope: &Locals) -> Parsed<()> {
        let file = node.span.file_id;
        let name = node.name()?;
        let (base, explicit) = name
            .split_once("::<")
            .map_or((name, None), |(base, args)| (base, Some(args)));
        let Some(symbol) = self.generic_template(file, base) else {
            return node.span.ensure(
                explicit.is_none(),
                "unknown generic template in turbofish call",
            );
        };
        let key = if let Some(explicit) = explicit {
            let args = fret_syntax::parse_type(&format!("Arguments<{explicit}"));
            node.span.ensure(
                args.diagnostics().is_empty(),
                "invalid template type arguments",
            )?;
            let syntax = need(
                child(&args.root(), K::TypeExpr),
                node.span,
                "missing template type arguments",
            )?;
            self.explicit_instance(node.span, symbol, &syntax)?
        } else {
            let formal = self.formal_instance(symbol);
            let definition = Arc::clone(&self.generics[symbol].node);
            let types = self.with_arguments(&formal, |linker| {
                definition
                    .children
                    .iter()
                    .filter(|child| child.tag == "param")
                    .map(|param| {
                        let ty = need(param.prop("@type"), param.span, "missing parameter type")?;
                        Ok((
                            SmolStr::new(param.name()?),
                            linker.read(ty.span, ty.require_text("invalid parameter type")?)?,
                        ))
                    })
                    .collect::<Parsed<Locals>>()
            })?;
            let mut bindings = FxHashMap::default();
            for entry in &*node.entries {
                if crate::blueprint::call_root_property(entry) {
                    continue;
                }
                if let Some(formal) = entry
                    .name
                    .as_ref()
                    .and_then(|name| types.get(parameter_name(name)))
                    && let Some(actual) = self.infer_argument(entry, scope)
                {
                    self.unify(
                        node.span,
                        &formal_instance_variables(&self.generics[symbol]),
                        *formal,
                        actual,
                        &mut bindings,
                    )?;
                }
            }
            self.inferred_instance(node.span, symbol, &bindings)?
        };
        let index = self.instance_template(node.span, key)?;
        let (instance, _) = &self.specialized_templates[index - self.source_template_count];
        let name: SmolStr = instance.name()?.into();
        self.templates.insert((file, name.clone()), index);
        let entry = Arc::make_mut(&mut node.entries)
            .iter_mut()
            .find(|entry| entry.name.is_none())
            .expect("lowered template name");
        entry.value = PropExpr::Literal(UiValue::from(name));
        Ok(())
    }

    fn instance_template(&mut self, span: SourceSpan, key: InstanceKey) -> Parsed<usize> {
        if let Some(&index) = self.template_instances.get(&key) {
            return Ok(index);
        }
        self.enter_instance(span, &key)?;
        let result = self.with_arguments(&key, |linker| {
            let definition = Arc::clone(&linker.generics[key.symbol].node);
            linker.instance_spelling(span, &key)?;
            let arguments = key
                .arguments
                .iter()
                .map(|&ty| linker.graph.stable_type_name(ty))
                .collect::<Vec<_>>()
                .join(",");
            let module = linker
                .module_uris
                .get(definition.span.file_id as usize)
                .map_or_else(
                    || {
                        linker
                            .qualified_type(definition.span.file_id, "")
                            .trim_end_matches("::")
                            .to_owned()
                    },
                    |uri| canonical_module_name(uri),
                );
            let name = format!(
                "{SPECIALIZED_TEMPLATE}{module}::{}<{arguments}>",
                definition.name()?,
            );
            let mut node = linker.instance_node(&definition, &name);
            linker.link_declarations(&mut node)?;
            let index = linker.source_template_count + linker.specialized_templates.len();
            let concrete = linker.is_concrete(&key);
            // Reserve the signature before checking the body. Nested specializations get their own index.
            linker.specialized_templates.push((node.clone(), concrete));
            linker.register_template_signature(index, &node)?;
            linker.check_declaration(index, &mut node)?;
            linker.specialized_templates[index - linker.source_template_count] = (node, concrete);
            Ok(index)
        });
        self.active_instances.pop();
        let index = result?;
        self.template_instances.insert(key, index);
        Ok(index)
    }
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

fn reserved_type(name: &str) -> bool {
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

pub(crate) fn link(source: &mut UiBlueprint, tags: &[CustomTagSpec]) -> Parsed<Arc<TypeGraph>> {
    let mut linker = Linker {
        module_scopes: Arc::clone(&source.module_scopes),
        ..Linker::default()
    };
    linker.graph.module_scopes = Arc::clone(&linker.module_scopes);
    linker.module_uris = source
        .dependencies
        .iter()
        .map(|dep| dep.uri.as_str().into())
        .collect();
    linker.module_names = source
        .dependencies
        .iter()
        .map(|dep| {
            let module = dep
                .uri
                .package_id()
                .map(|name| name.trim_start_matches('@'))
                .unwrap_or_else(|| {
                    dep.uri
                        .rel_path()
                        .strip_suffix(".fret")
                        .unwrap_or(dep.uri.rel_path())
                });
            canonical_module_name(module).into()
        })
        .collect();
    linker.source_template_count = source.declarations.len();
    linker.next_instance_span = source
        .declarations
        .iter()
        .map(|node| node.span.start + node.span.len)
        .max()
        .unwrap_or(0)
        + 1;
    let mut templates = TemplateNames::default();
    let mut nominals = Vec::new();
    let mut physical_nominals = FxHashMap::default();
    let mut declarations = FxHashSet::default();
    for (index, node) in source.declarations.iter().enumerate() {
        let namespace = match node.tag.as_str() {
            "@alias" | "@enum" | "@struct" => Some("type"),
            "@fn" | "@const" => Some("pure value"),
            "template" => Some("template"),
            _ => None,
        };
        if let Some(namespace) = namespace {
            let name = node.name()?;
            node.span.ensure(
                namespace != "type" || !reserved_type(name),
                "type declaration conflicts with an existing type",
            )?;
            if !declarations.insert((node.span.file_id, namespace, name)) {
                return Err(invalid(
                    node.span,
                    format!("duplicate {namespace} declaration `{name}`"),
                ));
            }
        }
        if node.prop("@type-params").is_some() {
            linker.register_generic(node)?;
            if node.tag != "template" {
                continue;
            }
        }
        match node.tag.as_str() {
            "@alias" => {
                node.span.ensure(
                    linker
                        .aliases
                        .insert(
                            (node.span.file_id, node.name()?.into()),
                            (node.clone(), node.exported),
                        )
                        .is_none(),
                    "duplicate type alias",
                )?;
            }
            "@enum" | "@struct" => {
                let file = node.span.file_id;
                let name = node.name()?;
                let identity = linker
                    .module_uris
                    .get(file as usize)
                    .cloned()
                    .map(|uri| (uri, SmolStr::new(name)));
                let id = if let Some(id) = identity
                    .as_ref()
                    .and_then(|key| physical_nominals.get(key))
                    .copied()
                {
                    linker
                        .names
                        .insert((file, name.into()), (id, node.exported));
                    id
                } else {
                    let index = linker.reserve(node.span, name, node.exported)?;
                    let id = linker.intern(Type::Nominal(index));
                    if let Some(identity) = identity {
                        linker
                            .graph
                            .nominal_modules
                            .insert(index, identity.0.clone());
                        physical_nominals.insert(identity, id);
                    }
                    nominals.push((index, node));
                    id
                };
                linker.graph.declarations.insert(node.span, id);
            }
            "template" => {
                let name = node.name()?;
                let file = node.span.file_id;
                templates.insert((file, SmolStr::new(name)), index);
            }
            _ => {}
        }
    }
    let template_ids: FxHashMap<_, _> = source
        .declarations
        .iter()
        .enumerate()
        .filter(|(_, node)| node.tag == "template")
        .map(|(index, node)| (node.span, index))
        .collect();
    for (owner, scope) in linker.module_scopes.iter().enumerate() {
        for (name, symbol) in scope.bindings(crate::asset::SymbolKind::Template) {
            if let Some(&index) = template_ids.get(&symbol.span) {
                templates.insert((owner as u32, name.clone()), index);
            }
        }
    }
    linker.graph.generic_qualifiers = linker.generic_symbols.clone();
    linker.templates = templates;
    link_registered_types(&mut linker, tags)?;
    for alias in source
        .declarations("@alias")
        .filter(|node| node.prop("@type-params").is_none())
    {
        let name = alias.name()?;
        alias.span.ensure(
            !is_reserved_type_name(name) && linker.nominal(alias.span.file_id, name).is_none(),
            "type alias conflicts with an existing type",
        )?;
        let id = linker.resolve_alias(alias)?;
        linker
            .graph
            .type_names
            .insert((alias.span.file_id, name.into()), (id, alias.exported));
    }
    linker.graph.type_names.extend(linker.names.clone());
    for &(index, node) in &nominals {
        linker.link_nominal_members(index, node)?;
    }
    verify_acyclic(
        &linker.graph,
        nominals
            .first()
            .map_or(SourceSpan::default(), |(_, node)| node.span),
    )?;
    for declaration in &mut source.declarations {
        if declaration.tag == "template" {
            resolve_nodes(
                &mut declaration.children,
                declaration.span.file_id,
                &linker.templates,
                tags,
            )?;
        }
        if declaration.prop("@type-params").is_some() {
            continue;
        }
        linker.link_declarations(declaration)?;
        if matches!(declaration.tag.as_str(), "extern" | "state" | "action")
            && let Some(ty) = linker.graph.declaration_type(declaration.span)
        {
            linker.check_host_type(declaration, ty)?;
        }
        if declaration.tag == "action" {
            let file = declaration.span.file_id;
            let name = declaration.name()?;
            let alias = declaration
                .require_arg(0)?
                .annotation
                .as_deref()
                .unwrap_or(name);
            linker
                .action_aliases
                .insert((file, alias.into()), name.into());
            let payload = linker.graph.declarations.get(&declaration.span).copied();
            declaration.span.ensure(
                linker
                    .action_signatures
                    .insert(name.into(), payload)
                    .is_none_or(|previous| previous == payload),
                "incompatible signatures for the same host action",
            )?;
        }
    }
    linker.register_pure_declarations(&source.declarations)?;
    linker.register_contexts(&source.declarations)?;
    (0..linker.pure_nodes.len())
        .try_for_each(|index| linker.compile_pure_declaration(index))
        .and_then(|()| linker.fold_context_defaults(&mut source.declarations))
        .map_err(|mut error| {
            error.span = linker.graph.authored_span(error.span);
            error
        })?;
    for declaration in &source.declarations {
        let tokens = match declaration.tag.as_str() {
            "tokens" => std::slice::from_ref(declaration),
            "theme" => &declaration.children,
            _ => continue,
        };
        for token in tokens
            .iter()
            .filter(|block| block.tag == "tokens")
            .flat_map(|block| &block.children)
            .filter(|token| token.exported)
        {
            if let Some(&ty) = linker.graph.declarations.get(&token.span) {
                linker.exported_tokens.insert(token.span, ty);
            }
        }
    }
    for tag in crate::schema::BUILTIN_TAGS
        .iter()
        .filter(|tag| !tag.value_events().is_empty())
        .chain(tags)
    {
        let authored = tag.authoring_descriptor();
        let explicit = authored.is_some();
        let descriptor = authored.unwrap_or_else(|| tag.descriptor("fret", 1, tag.tag));
        let layout = explicit
            .then(|| {
                crate::asset::material::MaterialLayoutDigest::from_uniforms(
                    &descriptor.material_uniforms,
                )
                .map_err(|error| invalid(SourceSpan::default(), error.to_string()))
            })
            .transpose()?;
        if !descriptor.material_uniforms.is_empty() {
            crate::schema::validate_descriptor(&descriptor)
                .map_err(|error| invalid(SourceSpan::default(), error.to_string()))?;
        }
        let outputs: Vec<_> = descriptor
            .outputs
            .iter()
            .filter(|output| {
                output.usage == crate::schema::OutputUse::Value
                    && output.visibility == crate::schema::OutputVisibility::Public
            })
            .cloned()
            .collect();
        let qualified = format!("{}::{}", descriptor.package, descriptor.key);
        let spellings = [tag.tag, qualified.as_str()];
        for spelling in spellings
            .into_iter()
            .filter(|spelling| tag.matches_name(spelling))
        {
            if let Some(layout) = &layout {
                linker
                    .graph
                    .material_layouts
                    .insert(spelling.into(), layout.clone());
            }
            if explicit {
                linker
                    .tag_arguments
                    .insert(spelling.into(), TagArguments::from(&descriptor));
            }
            linker
                .tag_events
                .insert(spelling.into(), descriptor.events.clone());
            linker.tag_outputs.insert(spelling.into(), outputs.clone());
            if !descriptor.parts.is_empty() {
                linker.tag_parts.insert(
                    spelling.into(),
                    descriptor
                        .parts
                        .iter()
                        .map(|part| part.id.clone())
                        .collect(),
                );
            }
            if !descriptor.material_uniforms.is_empty() {
                linker
                    .tag_uniforms
                    .insert(spelling.into(), descriptor.material_uniforms.clone());
            }
        }
    }
    for (index, declaration) in source.declarations.iter().enumerate() {
        let file = declaration.span.file_id;
        if let Some(&id) = linker.graph.declarations.get(&declaration.span)
            && matches!(declaration.tag.as_str(), "extern" | "state" | "computed")
        {
            let name = declaration
                .require_arg(0)?
                .annotation
                .as_deref()
                .unwrap_or(declaration.name()?);
            linker
                .globals
                .entry(file)
                .or_default()
                .insert(name.into(), id);
        }
        if declaration.tag == "template" && declaration.prop("@type-params").is_none() {
            linker.register_template_signature(index, declaration)?;
        }
    }
    let result = linker.check_document(source, tags);
    result.map_err(|mut error| {
        error.span = linker.graph.authored_span(error.span);
        error
    })?;
    verify_acyclic(&linker.graph, SourceSpan::default())?;
    normalize_match_axes(
        &mut source.declarations,
        &linker.graph,
        &FxHashMap::default(),
        0,
    );
    normalize_executable_metadata(&mut source.declarations, &linker.graph);
    Ok(Arc::new(linker.graph))
}

fn declaration_order(
    declarations: &[Node],
    templates: &FxHashMap<(u32, SmolStr), usize>,
) -> Parsed<Vec<usize>> {
    let mut order = Vec::with_capacity(declarations.len());
    let mut active = FxHashSet::default();
    let mut done = FxHashSet::default();
    for index in 0..declarations.len() {
        let mut pending = vec![(index, false)];
        while let Some((index, visited)) = pending.pop() {
            let declaration = &declarations[index];
            if visited {
                active.remove(&index);
                done.insert(index);
                order.push(index);
            } else if !done.contains(&index) {
                declaration
                    .span
                    .ensure(active.insert(index), "template call cycle")?;
                pending.push((index, true));
                let mut nodes = vec![declaration];
                let mut generics = FxHashSet::default();
                while let Some(node) = nodes.pop() {
                    if node.tag == "use"
                        && let Some(&index) = templates.get(&(
                            node.span.file_id,
                            node.name()?.split("::<").next().unwrap_or_default().into(),
                        ))
                    {
                        if declarations[index].prop("@type-params").is_none() {
                            pending.push((index, false));
                        } else if generics.insert(index) {
                            nodes.push(&declarations[index]);
                        }
                    }
                    nodes.extend(&node.children);
                }
            }
        }
    }
    Ok(order)
}

fn grid_receiver(
    nodes: &[Node],
    templates: &FxHashMap<(u32, SmolStr), usize>,
    grid_receivers: &FxHashSet<usize>,
) -> bool {
    nodes.iter().any(|node| {
        node.args().any(|entry| entry.as_str() == Some("...rest"))
            && (node.text("display") == Some("grid")
                || node.tag == "grid"
                || node.tag == "use"
                    && node
                        .name()
                        .ok()
                        .and_then(|name| templates.get(&(node.span.file_id, name.into())))
                        .is_some_and(|index| grid_receivers.contains(index)))
            || grid_receiver(&node.children, templates, grid_receivers)
    })
}

fn deprecation_warnings(
    source: &UiBlueprint,
    linker: &Linker,
    templates: &FxHashMap<(u32, SmolStr), usize>,
) -> Parsed<Vec<Diagnostic>> {
    if !source.declarations.iter().any(has_deprecation) {
        return Ok(Vec::new());
    }
    let mut scan = DeprecationScan {
        source,
        linker,
        templates,
        symbols: FxHashMap::default(),
        nominals: FxHashMap::default(),
        actions: FxHashMap::default(),
        contexts: FxHashMap::default(),
        warnings: Vec::new(),
        seen: FxHashSet::default(),
        anonymous: Arc::new(SourceSnapshot::anonymous("")),
    };
    for node in &source.declarations {
        if matches!(
            node.tag.as_str(),
            "template"
                | "@alias"
                | "@const"
                | "@fn"
                | "@enum"
                | "@struct"
                | "action"
                | "theme"
                | "keyframes"
        ) {
            let name = node
                .require_arg(0)?
                .annotation
                .as_deref()
                .unwrap_or(node.name()?);
            scan.symbols
                .insert((node.span.file_id, name.into()), (node, node.exported));
        }
        if matches!(node.tag.as_str(), "@enum" | "@struct")
            && let Some(ty) = linker.graph.declaration_type(node.span)
        {
            scan.nominals.insert(ty, node);
        }
        if node.tag == "action" {
            scan.actions.insert(node.name()?, node);
        }
        if node.tag == "@context"
            && let Some(id) = context_id(node)
        {
            scan.contexts.insert(id, node);
        }
    }
    scan.visit(&source.declarations, None, None, &mut Vec::new())?;
    Ok(scan.warnings)
}

struct DeprecationScan<'a> {
    source: &'a UiBlueprint,
    linker: &'a Linker,
    templates: &'a FxHashMap<(u32, SmolStr), usize>,
    symbols: FxHashMap<(u32, SmolStr), (&'a Node, bool)>,
    nominals: FxHashMap<TypeId, &'a Node>,
    actions: FxHashMap<&'a str, &'a Node>,
    contexts: FxHashMap<ContextId, &'a Node>,
    warnings: Vec<Diagnostic>,
    seen: FxHashSet<(SourceSpan, SourceSpan)>,
    anonymous: Arc<SourceSnapshot>,
}

impl<'a> DeprecationScan<'a> {
    fn resolve(&self, span: SourceSpan, name: &str) -> Option<&'a Node> {
        use crate::asset::SymbolKind;
        [
            SymbolKind::Template,
            SymbolKind::Type,
            SymbolKind::Value,
            SymbolKind::Theme,
            SymbolKind::Keyframes,
        ]
        .into_iter()
        .find_map(|kind| {
            visible_symbol(
                &self.symbols,
                &self.linker.module_scopes,
                span.file_id,
                name,
                kind,
            )
        })
        .map(|(node, _)| *node)
    }

    fn report(&mut self, target: &Node, span: SourceSpan, name: &str) {
        if let Some(note) = target.prop("@deprecated:note") {
            self.warn(note, target.text("@deprecated:since"), span, name);
        }
    }

    fn warn(&mut self, note: &Entry, since: Option<&str>, span: SourceSpan, name: &str) {
        let span = self.linker.graph.authored_span(span);
        let origin = self.linker.graph.authored_span(note.span);
        if let Some(text) = note.as_str()
            && self.seen.insert((origin, span))
        {
            let since = since
                .map(|since| format!(" since {since}"))
                .unwrap_or_default();
            let snapshot = self
                .source
                .source_snapshots
                .get(span.file_id as usize)
                .unwrap_or(&self.anonymous);
            self.warnings.push(Diagnostic::new(
                Arc::clone(snapshot),
                span,
                format!("`{name}` is deprecated{since}: {text}"),
                None,
            ));
        }
    }

    fn nominal(&self, span: SourceSpan, expr: &SyntaxNode) -> Option<&'a Node> {
        let graph = &self.linker.graph;
        self.nominals
            .get(&graph.nonnull(*graph.expr_types.get(&(span, expr.range()))?))
            .copied()
    }

    fn member(&mut self, owner: Option<&Node>, tag: &str, span: SourceSpan, name: &str) {
        if let Some(member) = owner.and_then(|owner| {
            owner
                .children
                .iter()
                .find(|member| member.tag == tag && member.name().ok() == Some(name))
        }) {
            self.report(member, span, name);
        }
    }

    fn visit(
        &mut self,
        nodes: &'a [Node],
        template: Option<&'a Node>,
        caller: Option<&'a Node>,
        locals: &mut Vec<SmolStr>,
    ) -> Parsed<()> {
        let block = locals.len();
        for node in nodes {
            let template = if node.tag == "template" {
                Some(node)
            } else {
                template
            };
            let callee = if node.tag == "use" {
                self.templates
                    .get(&(node.span.file_id, node.name()?.into()))
                    .map(|&index| &self.source.declarations[index])
            } else {
                None
            };
            if let Some(callee) = callee {
                self.report(callee, node.span, callee.name()?);
                for entry in node.entries.iter().filter(|entry| entry.name.is_some()) {
                    self.member(
                        Some(callee),
                        "param",
                        entry.span,
                        parameter_name(entry.field()),
                    );
                }
            }
            if matches!(node.tag.as_str(), "provide" | "consume")
                && let Some(id) = context_id(node)
                && let Some(target) = self.contexts.get(&id).copied()
            {
                let span = node.arg(0).map_or(node.span, |entry| entry.span);
                self.report(target, span, target.name()?);
            }
            let outer = locals.len();
            if node.tag == "@fn" {
                locals.extend(
                    node.children
                        .iter()
                        .filter_map(|param| param.name().ok().map(Into::into)),
                );
            }
            locals.extend(node.entries.iter().filter_map(|entry| {
                (entry.field() == "@pattern-binder")
                    .then_some(entry.as_str()?)
                    .map(Into::into)
            }));
            if let Some(caller) = caller {
                let member_tag = match node.tag.as_str() {
                    "on" => Some("event"),
                    "slot" => Some("slot"),
                    _ => None,
                };
                if let Some(tag) = member_tag {
                    self.member(Some(caller), tag, node.span, node.name()?);
                }
            }
            for entry in node.entries.iter() {
                let entry = self.linker.constant_sites.get(&entry.span).unwrap_or(entry);
                self.entry(node, entry, template, caller, locals)?;
            }
            for entry in node.entries.iter().filter(|entry| {
                matches!(entry.field(), "item" | "@index" | "@event-binder")
                    || entry.field().starts_with("@bind:")
            }) {
                if let Some(name) = entry.as_str() {
                    locals.push(name.into());
                }
            }
            self.visit(&node.children, template, callee, locals)?;
            locals.truncate(outer);
            if node.tag == "let" {
                locals.push(node.name()?.into());
            }
        }
        locals.truncate(block);
        Ok(())
    }

    fn entry(
        &mut self,
        node: &Node,
        entry: &Entry,
        template: Option<&Node>,
        caller: Option<&Node>,
        locals: &mut Vec<SmolStr>,
    ) -> Parsed<()> {
        if entry.field() == "@type" {
            if let Some(text) = entry.as_str() {
                self.types(&fret_syntax::parse_type(text).root(), entry.span, 0);
            }
        } else if entry.field() == "@pattern" {
            self.pattern_references(entry.span, 0);
        } else if entry.name.is_none()
            && let Some(name) = entry.as_str()
        {
            match node.tag.as_str() {
                "emit" | "bind" => {
                    if let Some(target) = self.actions.get(name).copied() {
                        self.report(target, entry.span, name);
                    }
                }
                "play" | "animation" | "exit" => {
                    if let Some(target) = self.resolve(entry.span, name) {
                        self.report(target, entry.span, name);
                    }
                }
                "style" => self.selector(entry.span, name, caller),
                _ => {}
            }
        } else if entry.field() == "theme"
            && let Some(value) = entry.literal()
        {
            if let Some(name) = value.as_str() {
                if let Some(target) = self.resolve(entry.span, name) {
                    self.report(target, entry.span, name);
                }
            } else if let Some(values) = value.as_list() {
                for name in values.iter().filter_map(UiValue::as_str) {
                    if let Some(target) = self.resolve(entry.span, name) {
                        self.report(target, entry.span, name);
                    }
                }
            }
        }
        if !matches!(entry.value, PropExpr::Expression(_)) {
            return Ok(());
        }
        let (expr, prefix) = entry_body(entry)?;
        self.pattern_references(entry.span, prefix);
        self.linker
            .graph
            .visit_references(entry.span, &expr, locals, &mut |reference, name| {
                let location = expression_span(entry.span, name_offset(reference, prefix));
                if let Some(event) = name.strip_prefix("self::")
                    && node.tag == "emit"
                {
                    self.member(template, "event", location, event);
                } else if let Some((case, _)) = self.linker.graph.constructor(entry.span, reference)
                {
                    if let Some((ty, _)) = name.rsplit_once("::")
                        && let Some(alias) = self.resolve(location, ty)
                    {
                        self.report(alias, location, ty);
                    }
                    if let Some(enum_node) = self.nominal(entry.span, reference) {
                        self.report(enum_node, location, enum_node.name().unwrap_or(name));
                        self.member(Some(enum_node), "@member", location, case);
                    }
                } else if reference.kind() != K::CallExpr
                    && let Some(member) = template.and_then(|template| {
                        template.children.iter().find(|member| {
                            matches!(member.tag.as_str(), "param" | "state" | "computed" | "out")
                                && member.name().ok() == Some(name)
                        })
                    })
                {
                    self.report(member, location, name);
                } else if let Some(target) = self.resolve(location, name) {
                    self.report(target, location, name);
                }
            });
        for reference in std::iter::once(expr.clone()).chain(expr.descendants()) {
            let location = expression_span(entry.span, name_offset(&reference, prefix));
            match reference.kind() {
                K::PostfixField => {
                    if let Some(base) = expressions(&reference).next()
                        && let Some(field) =
                            tokens(&reference).find(|token| token.kind() == K::Ident)
                    {
                        let field_location = expression_span(
                            entry.span,
                            field.range().start.saturating_sub(prefix) as usize,
                        );
                        self.member(
                            self.nominal(entry.span, &base),
                            "@member",
                            field_location,
                            field.text(),
                        );
                    }
                }
                K::RecordExpr => {
                    if let Some(owner) = self.nominal(entry.span, &reference) {
                        for field in children(&reference, K::RecordField)
                            .filter(|field| !has_token(field, K::Ellipsis))
                        {
                            if let Some(name) = tokens(&field).next() {
                                let field_location = expression_span(
                                    entry.span,
                                    name.range().start.saturating_sub(prefix) as usize,
                                );
                                self.member(Some(owner), "@member", field_location, name.text());
                            }
                        }
                    }
                }
                K::TypeExpr => self.types(&reference, entry.span, prefix),
                K::Case => {
                    if let Some(name) = child(&reference, K::Name)
                        && let Some((ty, case)) = compact(&name).rsplit_once("::")
                        && let Some(target) = self.resolve(location, ty)
                    {
                        self.report(target, location, ty);
                        self.member(Some(target), "@member", location, case);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn pattern_references(&mut self, span: SourceSpan, prefix: u32) {
        for reference in self
            .linker
            .pattern_references
            .get(&span)
            .into_iter()
            .flatten()
        {
            let ty = self.linker.graph.nonnull(reference.ty);
            if let Some(owner) = self.nominals.get(&ty).copied() {
                let location =
                    expression_span(span, reference.offset.saturating_sub(prefix) as usize);
                if let Ok(name) = owner.name() {
                    self.report(owner, location, name);
                }
                self.member(Some(owner), "@member", location, &reference.case);
            }
        }
    }

    fn types(&mut self, root: &SyntaxNode, span: SourceSpan, prefix: u32) {
        for ty in root.descendants().filter(|part| part.kind() == K::Name) {
            let name = compact(&ty);
            let location = expression_span(span, name_offset(&ty, prefix));
            if let Some(target) = self.resolve(location, &name) {
                self.report(target, location, &name);
            }
        }
    }

    fn selector(&mut self, span: SourceSpan, text: &str, caller: Option<&Node>) {
        let Ok(selector) = crate::patch::Selector::from_text(text) else {
            return;
        };
        let Some((component, part)) = selector.endpoint() else {
            return;
        };
        let owner = if component.is_empty() {
            caller
        } else {
            self.resolve(span, component)
        };
        let Some(owner) = owner else { return };
        self.report(owner, span, owner.name().unwrap_or(component));
        let note = format!("@deprecated:note:part:{part}");
        let since = format!("@deprecated:since:part:{part}");
        let mut pending: Vec<_> = owner.children.iter().collect();
        while let Some(node) = pending.pop() {
            if let Some(note) = node.prop(&note) {
                self.warn(note, node.text(&since), span, part);
            }
            pending.extend(&node.children);
        }
    }
}

fn name_offset(node: &SyntaxNode, prefix: u32) -> usize {
    node.range().start.saturating_sub(prefix) as usize
}

fn has_deprecation(node: &Node) -> bool {
    has_own_deprecation(node) || node.children.iter().any(has_deprecation)
}

fn normalize_match_axes(
    nodes: &mut [Node],
    graph: &TypeGraph,
    outer: &FxHashMap<SmolStr, SmolStr>,
    depth: usize,
) {
    let mut bindings = outer.clone();
    for node in nodes.iter().filter(|node| node.tag == "consume") {
        if let Some(name) = node.text("as") {
            bindings.remove(name);
        }
    }
    for node in nodes {
        if node.tag == "match" && !bindings.is_empty() && node.prop("@derived-key").is_some() {
            let mut changed = false;
            let axes = node
                .entries
                .iter()
                .filter(|entry| entry.name.is_none() || entry.field() == "test")
                .map(|entry| {
                    let Ok((expr, _)) = entry_body(entry) else {
                        return match &entry.value {
                            PropExpr::Token(path) => format!("$({path})"),
                            value => format!("{value:?}"),
                        };
                    };
                    let mut projections = Vec::new();
                    graph.visit_references(
                        entry.span,
                        &expr,
                        &mut Vec::new(),
                        &mut |reference, name| {
                            if matches!(reference.kind(), K::NameExpr | K::RecordField)
                                && let Some(path) = bindings.get(name)
                            {
                                projections.push((reference.range(), path.as_str()));
                            }
                        },
                    );
                    changed |= !projections.is_empty();
                    compact_match_axis(&expr, &projections)
                })
                .collect::<Vec<_>>();
            if changed
                && let Some(key) = Arc::make_mut(&mut node.entries)
                    .iter_mut()
                    .find(|entry| entry.field() == "@derived-key")
            {
                key.value = PropExpr::Literal(format!("match:{}", axes.join(",")).into());
            }
        }
        let mut child = std::borrow::Cow::Borrowed(&bindings);
        let mut child_depth = depth;
        if let Some(pattern) = graph.pattern(node.span) {
            child_depth += 1;
            for (name, path) in pattern.binding_projections() {
                child
                    .to_mut()
                    .insert(name.into(), format!("@capture({depth},{path})").into());
            }
        }
        if matches!(node.tag.as_str(), "for" | "virtual-for") {
            for name in [node.text("item"), node.text("@index")]
                .into_iter()
                .flatten()
            {
                if child.contains_key(name) {
                    child.to_mut().remove(name);
                }
            }
        }
        for name in node
            .entries
            .iter()
            .filter(|entry| entry.field().starts_with("@slot-import:"))
            .filter_map(Entry::as_str)
        {
            if child.contains_key(name) {
                child.to_mut().remove(name);
            }
        }
        if !node.children.is_empty() {
            normalize_match_axes(&mut node.children, graph, &child, child_depth);
        }
        if node.tag == "let"
            && let Ok(name) = node.name()
        {
            bindings.remove(name);
        }
    }
}

fn compact_match_axis(expr: &SyntaxNode, projections: &[(TextRange, &str)]) -> String {
    if let Some((_, projection)) = projections.iter().find(|(range, _)| *range == expr.range())
        && matches!(expr.kind(), K::NameExpr | K::RecordField)
    {
        return (*projection).to_owned();
    }
    if projections.is_empty() {
        return compact(expr);
    }
    let mut axis = String::new();
    for element in expr.children_with_tokens() {
        match element {
            SyntaxElement::Node(child) => axis.push_str(&compact_match_axis(&child, projections)),
            SyntaxElement::Token(token) if !token.kind().is_trivia() => axis.push_str(token.text()),
            _ => {}
        }
    }
    axis
}

fn normalize_executable_metadata(nodes: &mut [Node], graph: &TypeGraph) {
    for node in nodes {
        let spelling = graph
            .declaration_type(node.span)
            .and_then(|ty| graph.portable_spelling(ty));
        if has_own_deprecation(node)
            || spelling.is_some() && (node.prop("@type").is_some() || node.tag == "let")
            || node.entries.iter().any(|entry| entry_unit(entry).is_some())
        {
            let mut entries: Vec<_> = node
                .entries
                .iter()
                .filter(|entry| !entry.field().starts_with("@deprecated:"))
                .cloned()
                .collect();
            for entry in &mut entries {
                if entry_unit(entry).is_some() {
                    entry.annotation = None;
                }
            }
            if let Some(spelling) = spelling {
                if let Some(entry) = entries.iter_mut().find(|entry| entry.field() == "@type") {
                    entry.value = PropExpr::Literal(UiValue::from(spelling));
                } else if node.tag == "let" {
                    let (kind, nullable) = graph.storage(graph.declarations[&node.span]);
                    entries.push(literal(node.span, Some("@type"), spelling));
                    let storage = if nullable {
                        format!("{kind}?")
                    } else {
                        kind.to_owned()
                    };
                    entries.push(literal(node.span, Some("type"), storage));
                }
            }
            node.entries = entries.into();
        }
        normalize_executable_metadata(&mut node.children, graph);
    }
}

fn has_own_deprecation(node: &Node) -> bool {
    node.entries
        .iter()
        .any(|entry| entry.field().starts_with("@deprecated:"))
}

fn literal(span: SourceSpan, name: Option<&str>, value: impl Into<UiValue>) -> Entry {
    Entry {
        name: name.map(Into::into),
        value: PropExpr::Literal(value.into()),
        annotation: None,
        span,
    }
}

fn value_branches(node: &SyntaxNode) -> impl Iterator<Item = SyntaxNode> + '_ {
    let conditional = node.kind() == K::TernaryExpr;
    expressions(node)
        .skip(1)
        .filter(move |_| conditional)
        .chain(children(node, K::ValueArm).filter_map(|arm| expressions(&arm).next()))
}

pub(super) fn literal_unit(node: &SyntaxNode) -> Option<&'static str> {
    let number = tokens(node)
        .chain(
            expressions(node)
                .take(1)
                .flat_map(|operand| tokens(&operand).collect::<Vec<_>>()),
        )
        .find(|token| token.kind() == K::NumCandidate)?;
    let text = number.text();
    if text.ends_with("fr") {
        Some("TrackSize")
    } else if text.ends_with('s') {
        Some("Duration")
    } else if ["deg", "rad", "turn"]
        .iter()
        .any(|suffix| text.ends_with(suffix))
    {
        Some("Angle")
    } else {
        None
    }
}

fn entry_unit(entry: &Entry) -> Option<&str> {
    entry.annotation.as_deref()?.strip_prefix("@unit:")
}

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

struct TagArguments {
    positional: Option<SmolStr>,
    aliases: FxHashMap<SmolStr, SmolStr>,
    readonly_ports: FxHashMap<SmolStr, String>,
}

impl From<&crate::schema::TagDescriptor> for TagArguments {
    fn from(descriptor: &crate::schema::TagDescriptor) -> Self {
        Self {
            positional: descriptor.positional.as_deref().map(SmolStr::new),
            aliases: descriptor
                .properties
                .iter()
                .flat_map(|property| {
                    property
                        .aliases
                        .iter()
                        .map(|alias| (alias.as_str().into(), property.key.as_str().into()))
                })
                .collect(),
            readonly_ports: descriptor
                .ports
                .iter()
                .filter(|port| {
                    port.phase == crate::schema::PortPhase::Value && port.request.is_none()
                })
                .filter_map(|port| {
                    let property = descriptor.effective_property(&port.property)?;
                    let kind = if property.nullable {
                        format!("{}?", property.kind)
                    } else {
                        property.kind.clone()
                    };
                    Some((port.property.as_str().into(), kind))
                })
                .collect(),
        }
    }
}

impl TagArguments {
    fn resolve(&self, tag: &str, entries: &mut [Entry]) -> Parsed<()> {
        let mut positional = false;
        for entry in entries.iter_mut() {
            if let Some(name) = &entry.name {
                let field = parameter_name(name);
                if let Some(canonical) = self.aliases.get(field) {
                    entry.name = Some(if name.starts_with("bind:") {
                        format!("bind:{canonical}").into()
                    } else {
                        canonical.clone()
                    });
                }
            } else if entry.as_str() != Some("...rest") {
                entry
                    .span
                    .ensure(!positional, "a tag takes at most one positional argument")?;
                entry.name = Some(need(
                    self.positional.clone(),
                    entry.span,
                    "tag has no positional property",
                )?);
                positional = true;
            }
        }
        if let Some(property) = &self.positional {
            check_positional(tag, property, entries)?;
        }
        Ok(())
    }
}

fn check_positional(tag: &str, property: &str, entries: &[Entry]) -> Parsed<()> {
    if let Some(duplicate) = entries
        .iter()
        .filter(|entry| {
            entry
                .name
                .as_deref()
                .is_some_and(|name| crate::schema::canonical_property(tag, name) == property)
        })
        .nth(1)
    {
        return Err(invalid(
            duplicate.span,
            format!("duplicate property `{property}`"),
        ));
    }
    Ok(())
}

impl Linker {
    fn charge_pattern_domain(&mut self, span: SourceSpan, count: usize) -> Parsed<()> {
        self.pattern_domain_work = self.pattern_domain_work.saturating_add(count);
        span.ensure(
            self.pattern_domain_work <= MAX_PATTERN_DOMAIN_WORK,
            "match domain size limit exceeded",
        )
    }

    fn pattern_domain(&mut self, span: SourceSpan, id: Option<TypeId>) -> Parsed<MatchDomain> {
        let Some(id) = id else {
            return Ok(MatchDomain::Open {
                kind: None,
                nullable: true,
            });
        };
        Ok(MatchDomain::Shared(self.pattern_domain_for(span, id, 0)?))
    }

    fn pattern_domain_for(
        &mut self,
        span: SourceSpan,
        id: TypeId,
        depth: usize,
    ) -> Parsed<Arc<MatchDomain>> {
        if let Some(domain) = self.pattern_domains.get(&id) {
            return Ok(Arc::clone(domain));
        }
        span.ensure(depth < MAX_WIRE_DEPTH, "match domain depth limit exceeded")?;
        self.charge_pattern_domain(span, 1)?;
        let base = self.graph.nonnull(id);
        let nullable = base != id || self.graph.types[base.0] == Type::Value;
        let ty = self.graph.expr_type(id);
        let variants = match &self.graph.types[base.0] {
            Type::Nominal(index)
                if let (name, Members::Enum(variants)) = &self.graph.nominal[*index] =>
            {
                Some((name.clone(), variants.clone()))
            }
            Type::Consensus(item) => Some((
                "Consensus".into(),
                vec![
                    ("Same".into(), Some(*item)),
                    ("SameNull".into(), None),
                    ("Mixed".into(), None),
                    (
                        "Unavailable".into(),
                        self.graph.case(id, "Unavailable").flatten(),
                    ),
                ],
            )),
            _ => None,
        };
        let domain = if let Some((name, variants)) = variants {
            self.charge_pattern_domain(span, variants.len())?;
            let cases = variants
                .into_iter()
                .map(|(name, payload)| {
                    let payload = match payload {
                        None => CasePayload::None,
                        Some(ty) => match self.graph.types[ty.0].clone() {
                            Type::PayloadFields(fields) => {
                                self.charge_pattern_domain(span, fields.len())?;
                                CasePayload::Fields(
                                    fields
                                        .into_iter()
                                        .map(|(name, ty)| {
                                            Ok((name, self.pattern_type(span, ty, depth + 1)?))
                                        })
                                        .collect::<Parsed<_>>()?,
                                )
                            }
                            _ => CasePayload::Value(Box::new(self.pattern_type(
                                span,
                                ty,
                                depth + 1,
                            )?)),
                        },
                    };
                    Ok((name, payload))
                })
                .collect::<Parsed<_>>()?;
            MatchDomain::TypedEnum {
                name,
                cases,
                nullable,
            }
        } else if let Type::Union(values) = &self.graph.types[base.0] {
            let values = values
                .iter()
                .cloned()
                .map(UiValue::from)
                .collect::<Vec<_>>();
            self.charge_pattern_domain(span, values.len())?;
            MatchDomain::Literals { values, nullable }
        } else {
            MatchDomain::Open {
                kind: ty.filter(|_| self.graph.types[base.0] != Type::TrackSize),
                nullable,
            }
        };
        let domain = Arc::new(MatchDomain::Linked(Box::new(PatternType {
            id: Some(id),
            ty: ty.unwrap_or(ExprType::new(ValueKind::Object, nullable)),
            domain: Some(domain),
        })));
        self.pattern_domains.insert(id, Arc::clone(&domain));
        Ok(domain)
    }

    fn pattern_type(&mut self, span: SourceSpan, id: TypeId, depth: usize) -> Parsed<PatternType> {
        Ok(PatternType {
            id: Some(id),
            ty: self.graph.expr_type(id).unwrap_or(ExprType::new(
                ValueKind::Object,
                self.graph.nonnull(id) != id,
            )),
            domain: Some(MatchDomain::Shared(
                self.pattern_domain_for(span, id, depth)?,
            )),
        })
    }

    fn fold_constant_site(&mut self, node_tag: &str, entry: &mut Entry) -> Parsed<()> {
        let field = entry.field();
        let count = matches!(
            field,
            "@bounded-max" | "@virtual-frozen-rows" | "@virtual-frozen-cols"
        ) || node_tag == "virtual-for"
            && matches!(field, "capacity" | "rows" | "cols" | "overscan");
        let duration = matches!(
            (node_tag, field),
            ("play" | "transition", "duration" | "at") | ("cue", "at") | ("@edge", "overlap")
        );
        if !(count || duration) || !matches!(entry.value, PropExpr::Expression(_)) {
            return Ok(());
        }
        let (body, _) = entry_body(entry)?;
        let expected = duration.then(|| self.scalar_type("Duration").expect("builtin type"));
        let actual = self.check_expr(entry.span, &body, expected, &Locals::default())?;
        entry.span.ensure(
            !duration || actual.is_some(),
            "constant site expects a duration",
        )?;
        let value = self.static_value(entry)?;
        let folded = if count {
            let value = value
                .as_u64()
                .or_else(|| u64::try_from(value.as_i64()?).ok());
            let value = need(
                value.filter(|value| *value <= u64::from(u32::MAX)),
                entry.span,
                "invalid compile-time collection bound",
            )?;
            PropExpr::Literal(UiValue::U64(value))
        } else {
            entry
                .span
                .ensure(value.as_f64().is_some(), "constant site expects a duration")?;
            PropExpr::Literal(value)
        };
        self.constant_sites.insert(entry.span, entry.clone());
        entry.value = folded;
        Ok(())
    }

    fn static_value(&self, entry: &Entry) -> Parsed<UiValue> {
        evaluate_constant(entry.span, &self.compile_static(entry)?)
    }

    fn compile_static(&self, entry: &Entry) -> Parsed<CompiledExpr> {
        let (body, prefix) = entry_body(entry)?;
        let compiled = CompiledExpr::compile_linked(
            &body,
            prefix,
            LinkContext {
                graph: &self.graph,
                span: entry.span,
                pure: true,
                locals: &[],
            },
            |_| Err(PathAccessError::InvalidPath),
            |_| None,
            ExprOptions {
                max_filter_bytes: MAX_CONSTANT_STRING_BYTES,
                ..ExprOptions::default()
            },
            Vec::new(),
        )
        .map_err(|error| {
            invalid(
                expression_span(entry.span, error.offset),
                format!("expected compile-time constant: {error}"),
            )
        })?;
        entry.span.ensure(
            compiled.check_expanded_budget(MAX_PURE_EXPRESSION_OPS),
            "constant site exceeds the expression-step limit",
        )?;
        Ok(compiled)
    }

    fn check_style_alias(&mut self, entry: &Entry) -> Parsed<()> {
        let (body, prefix) = entry_body(entry)?;
        let expected = entry
            .annotation
            .as_deref()
            .map(|ty| self.read(entry.span, ty))
            .transpose()?;
        let span = entry.span;
        let forbidden = body.descendants().any(|node| {
            node.kind() == K::Ref
                || node.kind() == K::CallExpr
                    && child(&node, K::Name).is_some_and(|name| {
                        matches!(
                            compact(&name).as_str(),
                            "t" | "input_prompt"
                                | "provided"
                                | "connected"
                                | "local_route"
                                | "has_slot"
                                | "slot_has_output"
                        )
                    })
        });
        span.ensure(
            !forbidden,
            "style let cannot read node references or ambient capabilities",
        )?;
        self.check_expr(span, &body, expected, &Locals::default())?;
        let mut paths = crate::value::PathInterner::default();
        let expression = CompiledExpr::compile_linked(
            &body,
            prefix,
            LinkContext {
                graph: &self.graph,
                span,
                pure: false,
                locals: &[],
            },
            |name| {
                if name.starts_with('$') {
                    Ok(PathAccess::whole(paths.intern(name)))
                } else {
                    Err(PathAccessError::InvalidPath)
                }
            },
            |_| None,
            ExprOptions::default(),
            Vec::new(),
        )
        .map_err(|error| invalid(span, format!("invalid pure style let: {error}")))?;
        span.ensure(
            expression.check_expanded_budget(MAX_PURE_EXPRESSION_OPS),
            "style let exceeds the expression-step limit",
        )?;
        self.style_alias_sites.insert(span);
        Ok(())
    }

    fn field_default(&mut self, owner: TypeId, field: &FieldDefault) -> Parsed<Option<UiValue>> {
        let key = (owner, field.name.clone());
        if let Some(value) = self.checked_field_defaults.get(&key) {
            return Ok(value.clone());
        }
        if !self.active_field_defaults.insert(key.clone()) {
            return Err(invalid(
                field.entry.span,
                format!("cyclic field default `{}`", field.name),
            ));
        }
        let instance = self.instance_types[&owner].clone();
        let concrete = self.is_concrete(&instance);
        let result = self.with_arguments(&instance, |linker| {
            let entry = &field.entry;
            linker.check_entry(entry, field.ty, &Locals::default())?;
            let value = if let Some(value) = entry.literal() {
                Some(value)
            } else {
                let (body, _) = entry_body(entry)?;
                linker.compile_pure_dependencies(entry.span, &body, &mut Vec::new())?;
                let compiled = linker.compile_static(entry)?;
                if concrete {
                    Some(evaluate_constant(entry.span, &compiled)?)
                } else {
                    None
                }
            };
            if let Some(value) = &value {
                linker.check_literal(entry.span, field.ty, value)?;
            }
            Ok(if concrete { value } else { None })
        });
        self.active_field_defaults.remove(&key);
        let value = result?;
        self.checked_field_defaults.insert(key, value.clone());
        Ok(value)
    }

    fn check_field_defaults(&mut self, ty: TypeId) -> Parsed<()> {
        if let Some(fields) = self.nominal_defaults.get(&ty).cloned() {
            for field in fields {
                self.field_default(ty, &field)?;
            }
        }
        Ok(())
    }

    fn finish_field_defaults(&mut self) -> Parsed<()> {
        let mut index = 0;
        while let Some(&ty) = self.default_types.get(index) {
            index += 1;
            self.check_field_defaults(ty)?;
        }
        for instance in &mut self.specialized_types {
            let Some(ty) = self.graph.declaration_type(instance.span) else {
                continue;
            };
            for member in &mut instance.children {
                let key = (ty, SmolStr::new(member.name()?));
                if let Some(Some(value)) = self.checked_field_defaults.get(&key)
                    && let Some(default) = Arc::make_mut(&mut member.entries)
                        .iter_mut()
                        .find(|entry| entry.field() == "default")
                {
                    default.value = PropExpr::Literal(value.clone());
                    default.annotation = None;
                }
            }
        }
        Ok(())
    }
    fn pure(&self, file: u32, name: &str) -> Option<&PureSignature> {
        visible_symbol(
            &self.pure_names,
            &self.module_scopes,
            file,
            name,
            crate::asset::SymbolKind::Value,
        )
        .map(|(signature, _)| signature)
    }

    fn pure_signature(&self, node: &Node, index: usize) -> Parsed<PureSignature> {
        let mut seen = FxHashSet::default();
        let params = node
            .children
            .iter()
            .map(|param| {
                let name = SmolStr::new(param.name()?);
                param.span.ensure(
                    name == "_" || seen.insert(name.clone()),
                    "duplicate function parameter",
                )?;
                Ok((
                    name,
                    need(
                        self.graph.declaration_type(param.span),
                        param.span,
                        "missing parameter type",
                    )?,
                ))
            })
            .collect::<Parsed<_>>()?;
        let result = self.graph.declaration_type(node.span);
        node.span.ensure(
            node.tag == "@const" || result.is_some(),
            "missing pure declaration type",
        )?;
        Ok(PureSignature {
            index,
            params,
            result,
            function: node.tag == "@fn",
        })
    }

    fn register_pure_declarations(&mut self, nodes: &[Node]) -> Parsed<()> {
        for node in nodes.iter().filter(|node| {
            matches!(node.tag.as_str(), "@fn" | "@const") && node.prop("@type-params").is_none()
        }) {
            let signature = self.pure_signature(node, self.pure_nodes.len())?;
            node.span.ensure(
                self.pure_names
                    .insert(
                        (node.span.file_id, node.name()?.into()),
                        (signature, node.exported),
                    )
                    .is_none(),
                "duplicate pure declaration",
            )?;
            self.pure_nodes.push(node.clone());
        }
        Ok(())
    }

    fn compile_pure_declaration(&mut self, index: usize) -> Parsed<()> {
        if self.pure_depths.contains_key(&index) {
            return Ok(());
        }
        let node = self.pure_nodes[index].clone();
        node.span.ensure(
            self.active_pure.len() < MAX_WIRE_DEPTH,
            "pure call depth exceeded",
        )?;
        node.span.ensure(
            self.active_pure.insert(node.span),
            "cyclic pure declaration",
        )?;
        let key = (node.span.file_id, SmolStr::new(node.name()?));
        let signature = self.pure_names[&key].0.clone();
        let outer = std::mem::take(&mut self.type_arguments);
        let result = self.compile_pure_body(&node, &signature);
        self.type_arguments = outer;
        self.active_pure.remove(&node.span);
        let (expr, depth, ty) = result?;
        if signature.function {
            let function = self.function_scope(expr, &signature);
            self.graph.functions.insert(key, (function, node.exported));
        } else {
            let value = evaluate_constant(node.require_arg(1)?.span, &expr)?;
            node.span.ensure(
                self.graph.accepts(ty, &value, 0),
                "constant does not match its declared type",
            )?;
            if signature.result.is_none() {
                self.graph.declarations.insert(node.span, ty);
                self.pure_names
                    .get_mut(&key)
                    .expect("registered pure value")
                    .0
                    .result = Some(ty);
            }
            self.graph.constants.insert(key, (value, node.exported));
        }
        self.pure_depths.insert(index, depth);
        Ok(())
    }

    fn function_scope(
        &self,
        expr: CompiledExpr,
        signature: &PureSignature,
    ) -> Arc<ExpressionScope> {
        CompiledExpr::pure_function(
            expr,
            signature
                .params
                .iter()
                .map(|(name, _)| name != "_")
                .collect(),
            signature.result.and_then(|ty| self.graph.expr_type(ty)),
        )
    }

    fn compile_pure_dependencies(
        &mut self,
        span: SourceSpan,
        body: &SyntaxNode,
        locals: &mut Vec<SmolStr>,
    ) -> Parsed<usize> {
        let mut dependencies = Vec::new();
        self.graph
            .visit_references(span, body, locals, &mut |reference, name| {
                if let Some(signature) = self.pure(span.file_id, name)
                    && signature.function == (reference.kind() == K::CallExpr)
                {
                    dependencies.push(signature.index);
                }
            });
        let mut depth = 1;
        for dependency in dependencies {
            self.compile_pure_declaration(dependency)?;
            depth = depth.max(1 + self.pure_depths[&dependency]);
        }
        Ok(depth)
    }

    fn compile_pure_body(
        &mut self,
        node: &Node,
        signature: &PureSignature,
    ) -> Parsed<(CompiledExpr, usize, TypeId)> {
        let entry = node.require_arg(1)?;
        let (body, prefix) = entry_body(entry)?;
        let mut locals = signature
            .params
            .iter()
            .filter_map(|(name, _)| (name != "_").then_some(name.clone()))
            .collect();
        let depth = self.compile_pure_dependencies(entry.span, &body, &mut locals)?;
        let locals = signature
            .params
            .iter()
            .filter(|(name, _)| name != "_")
            .cloned()
            .collect();
        let inferred = self.check_expr(entry.span, &body, signature.result, &locals)?;
        node.span
            .ensure(depth <= MAX_WIRE_DEPTH, "pure call depth exceeded")?;
        let expr = CompiledExpr::compile_linked(
            &body,
            prefix,
            LinkContext {
                graph: &self.graph,
                span: entry.span,
                pure: true,
                locals: &[],
            },
            |_| Err(PathAccessError::InvalidPath),
            |_| None,
            if signature.function {
                ExprOptions::default()
            } else {
                ExprOptions {
                    max_filter_bytes: MAX_CONSTANT_STRING_BYTES,
                    ..ExprOptions::default()
                }
            },
            signature
                .params
                .iter()
                .filter(|(name, _)| name != "_")
                .map(|(name, ty)| (name.clone(), self.graph.expr_type(*ty)))
                .collect(),
        )
        .map_err(|error| invalid(expression_span(entry.span, error.offset), error.to_string()))?;
        let ty = need(
            inferred,
            entry.span,
            if signature.result.is_some() {
                "expression type does not match its declaration"
            } else {
                "cannot infer pure declaration type; add a type annotation"
            },
        )?;
        entry.span.ensure(
            expr.check_expanded_budget(MAX_PURE_EXPRESSION_OPS),
            "pure expression exceeds the expression-step limit",
        )?;
        Ok((expr, depth, signature.result.unwrap_or(ty)))
    }

    fn instance_function(
        &mut self,
        span: SourceSpan,
        key: InstanceKey,
    ) -> Parsed<Arc<ExpressionScope>> {
        if let Some(instance) = self.specialized_functions.get(&key) {
            return Ok(instance.clone());
        }
        self.enter_instance(span, &key)?;
        let result = self.with_arguments(&key, |linker| {
            let definition = Arc::clone(&linker.generics[key.symbol].node);
            let mut node = linker.instance_node(&definition, definition.name()?);
            linker.link_declarations(&mut node)?;
            let signature = linker.pure_signature(&node, usize::MAX)?;
            let (expr, _, _) = linker.compile_pure_body(&node, &signature)?;
            Ok(linker.function_scope(expr, &signature))
        });
        self.active_instances.pop();
        let instance = result?;
        self.specialized_functions.insert(key, instance.clone());
        Ok(instance)
    }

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
                let ty = self.read(span, &field.kind)?;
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

    fn link_declarations(&mut self, node: &mut Node) -> Parsed<()> {
        if matches!(node.tag.as_str(), "action" | "event" | "@member")
            && !node.children.is_empty()
            && let Some(id) = self.payload_type(node)?
        {
            self.graph.declarations.insert(node.span, id);
        }
        if node.tag == "@alias" {
            return Ok(());
        }
        if let Some(entry) = node.prop("@type") {
            let id = self.read(entry.span, entry.as_str().unwrap_or_default())?;
            self.graph.declarations.insert(node.span, id);
            let (kind, nullable) = self.graph.storage(id);
            let mut entries = node.entries.to_vec();
            if node.tag == "extern" {
                entries.push(literal(entry.span, None, kind));
                if nullable {
                    entries.push(literal(entry.span, Some("@nullable"), true));
                }
            } else if matches!(
                node.tag.as_str(),
                "param" | "state" | "computed" | "out" | "let"
            ) {
                entries.push(literal(
                    entry.span,
                    Some("type"),
                    if nullable {
                        format!("{kind}?")
                    } else {
                        kind.into()
                    },
                ));
            }
            node.entries = entries.into();
            if node.tag == "@fact-declaration" {
                let fact = FactId(self.graph.facts.len());
                node.span.ensure(
                    self.graph
                        .facts
                        .insert((node.span.file_id, node.name()?.into()), (fact, id))
                        .is_none(),
                    "duplicate style fact declaration",
                )?;
            }
        }
        for child in &mut node.children {
            self.link_declarations(child)?;
        }
        Ok(())
    }

    fn override_type(&self, node: &Node) -> Parsed<TypeId> {
        let file = node.span.file_id;
        let name = node.tag.as_str();
        let target = self
            .module_scopes
            .get(file as usize)
            .and_then(|scope| scope.resolve_at(node.span, crate::asset::SymbolKind::Token, name));
        need(
            target.and_then(|symbol| self.exported_tokens.get(&symbol.span).copied()),
            node.span,
            "unknown or private token override",
        )
    }

    fn output_locals(&mut self, nodes: &[Node], locals: &mut Locals) -> Parsed<()> {
        for (node, conditional) in block_handles(nodes) {
            let handle = node.text("@handle").expect("handle was collected");
            let mut outputs = if node.tag == "use" {
                self.templates
                    .get(&(node.span.file_id, node.name()?.into()))
                    .and_then(|index| self.output_signatures.get(index))
                    .cloned()
                    .unwrap_or_default()
            } else {
                let mut outputs = Locals::default();
                for output in self.tag_outputs.get(&node.tag).cloned().unwrap_or_default() {
                    let ty = self.read(node.span, &output.kind)?;
                    let key = SmolStr::from(output.key);
                    if output.owner == crate::schema::OutputOwner::Controller {
                        self.graph
                            .controller_outputs
                            .insert((node.span, key.clone()), ty);
                    }
                    outputs.insert(key, ty);
                }
                outputs
            };
            for (name, ty) in outputs.drain() {
                let reference: SmolStr = format!("&{handle}.{name}").into();
                if conditional && self.graph.nonnull(ty) == ty {
                    locals.insert(format!("@conditional:{reference}").into(), ty);
                } else {
                    locals.insert(reference, ty);
                }
            }
            let reference = format!("&{handle}");
            let ty = self.intern(Type::NodeRef);
            locals.insert(reference.into(), ty);
        }
        Ok(())
    }

    fn event_type(
        &mut self,
        owner: &Node,
        event: &Node,
        control: Option<&str>,
    ) -> Parsed<Option<TypeId>> {
        let name = event.name()?;
        if owner.tag == "use" {
            let index = self
                .templates
                .get(&(owner.span.file_id, owner.name()?.into()));
            return Ok(index
                .and_then(|index| self.event_signatures.get(index))
                .and_then(|events| events.get(name))
                .copied()
                .flatten());
        }
        let payload = self
            .descriptor_event(owner, control, name)
            .map(|event| event.payload.clone());
        if let Some(crate::schema::PayloadDescriptor::Fields { fields }) = payload {
            return Ok(Some(self.descriptor_fields(event.span, &fields)?));
        }
        if let Some(crate::schema::PayloadDescriptor::Value {
            kind,
            nullable,
            codec,
        }) = payload
        {
            if let Some(codec) = codec
                .as_deref()
                .and_then(crate::action_wire::WireCodec::named)
            {
                self.graph.event_codecs.insert(event.span, codec);
            }
            let ty = self.read(event.span, &kind)?;
            return Ok(Some(if nullable && self.graph.nonnull(ty) == ty {
                self.intern(Type::Nullable(ty))
            } else {
                ty
            }));
        }
        Ok(None)
    }

    fn descriptor_event(
        &self,
        node: &Node,
        control: Option<&str>,
        name: &str,
    ) -> Option<&crate::schema::EventDescriptor> {
        let event = |tag: &str| {
            self.tag_events
                .get(tag)?
                .iter()
                .find(|event| event.key == name)
        };
        event(&node.tag).or_else(|| {
            let (control, part) = (control?, node.text("part")?);
            self.tag_parts
                .get(control)?
                .iter()
                .any(|id| id == part)
                .then_some(())?;
            event(control).filter(|event| event.owner == "root" || event.owner == part)
        })
    }

    #[inline(never)]
    fn check_node(
        &mut self,
        node: &mut Node,
        scope: &mut Locals,
        control: Option<&str>,
    ) -> Parsed<()> {
        if node.tag == super::aliases::STYLE_LET {
            return self.check_style_alias(node.require_arg(0)?);
        }
        self.link_context_use(node, scope)?;
        if matches!(node.tag.as_str(), "set" | "write-intent")
            && let Some(target) = node.name().ok().map(crate::blueprint::path_head)
            && !scope.contains_key(target)
        {
            node.require_arg(0)?.span.ensure(
                self.pure(node.span.file_id, target)
                    .is_none_or(|value| value.function),
                "compile-time value is read-only",
            )?;
            self.check_context_reference(node.span, target)?;
        }
        if node.tag == "use" {
            self.specialize_template_call(node, scope)?;
        }
        let node_tag = node.tag.clone();
        if node_tag == "@choreography" {
            let entry = need(
                node.prop("observe"),
                node.span,
                "missing choreography observation",
            )?;
            let ty = need(
                self.infer_entry(entry, scope),
                entry.span,
                "expected a finite enum observation",
            )?;
            self.graph.declarations.insert(node.span, ty);
        }
        let child_control = if self.tag_parts.contains_key(&node_tag) {
            Some(node_tag.as_str())
        } else {
            control
        };
        let file = node.span.file_id;
        let callee_index = if node.tag == "use" {
            self.templates.get(&(file, node.name()?.into())).copied()
        } else {
            None
        };
        let declared = if node.flag("@token-override") {
            let ty = self.override_type(node)?;
            self.graph.declarations.insert(node.span, ty);
            Some(ty)
        } else {
            self.graph.declarations.get(&node.span).copied()
        };
        self.check_node_entries(node, scope, callee_index, declared)?;
        self.check_node_children(node, scope, control, child_control, callee_index)
    }

    #[inline(never)]
    fn check_node_entries(
        &mut self,
        node: &mut Node,
        scope: &Locals,
        callee_index: Option<usize>,
        declared: Option<TypeId>,
    ) -> Parsed<()> {
        let file = node.span.file_id;
        let node_tag = node.tag.clone();
        let shortcut_payload = self.shortcut_payload(node)?;
        let forwards_event = node.tag == "emit" && node.arg(0).is_some_and(|entry| {
            entry.annotation.as_deref() != Some("@emit-dynamic")
                && matches!(&entry.value, PropExpr::Expression(path) if path.starts_with("self::"))
        });
        let emit_payload = if node.tag == "emit" {
            let target = node.require_arg(0)?;
            if target.annotation.as_deref() == Some("@emit-bare")
                && let PropExpr::Expression(name) = &target.value
                && !scope.contains_key(name)
                && self
                    .pure(file, name)
                    .is_none_or(|signature| signature.function)
                && let Some(action) = self.action_aliases.get(&(file, name.clone()))
            {
                let target = Arc::make_mut(&mut node.entries)
                    .iter_mut()
                    .find(|entry| entry.name.is_none())
                    .expect("emit target");
                target.value = PropExpr::Literal(UiValue::from(action.as_str()));
            }
            let action = node.require_arg(0)?;
            let dynamic = action.annotation.as_deref() == Some("@emit-dynamic");
            let signature = match &action.value {
                PropExpr::Expression(path) if forwards_event => {
                    let name = &path[6..];
                    let signature = scope.get(path).copied().map(Some).or_else(|| {
                        scope
                            .contains_key(format!("@event-none:{name}").as_str())
                            .then_some(None)
                    });
                    Some(need(signature, action.span, "unknown template event")?)
                }
                _ => action
                    .as_str()
                    .filter(|_| !dynamic)
                    .and_then(|name| self.action_signatures.get(name).copied())
                    .or_else(|| {
                        let ty = self.infer_entry(action, scope)?;
                        match self.graph.types[self.graph.nonnull(ty).0] {
                            Type::Action(Some(payload))
                                if self.graph.types[payload.0] != Type::Value =>
                            {
                                Some(Some(payload))
                            }
                            _ => None,
                        }
                    }),
            };
            if let Some(payload) = signature {
                let supplied = node
                    .entries
                    .iter()
                    .filter_map(|arg| arg.field().strip_prefix("@arg:"));
                if let Some(ty) = payload
                    && let Type::PayloadFields(fields) = &self.graph.types[ty.0]
                {
                    let mut seen = FxHashSet::default();
                    node.span.ensure(
                        node.prop("arg").is_none(),
                        "named payload requires named arguments",
                    )?;
                    for field in supplied {
                        node.span.ensure(
                            seen.insert(field) && fields.iter().any(|(name, _)| name == field),
                            "duplicate or unknown payload argument",
                        )?;
                    }
                    node.span
                        .ensure(seen.len() == fields.len(), "missing named payload argument")?;
                } else {
                    node.span.ensure(
                        supplied.count() == 0 && payload.is_some() == node.prop("arg").is_some(),
                        "event or action payload does not match its signature",
                    )?;
                }
            } else {
                node.span.ensure(
                    !node
                        .entries
                        .iter()
                        .any(|entry| entry.field().starts_with("@arg:")),
                    "named payload requires a declared action or event",
                )?;
            }
            signature.flatten()
        } else {
            None
        };
        if let Some(payload) = emit_payload {
            self.graph.declarations.insert(node.span, payload);
        }
        let mut entries = node.entries.to_vec();
        if node.tag != "use"
            && (self.tag_events.contains_key(&node.tag)
                || crate::schema::builtin_tag(&node.tag).is_some())
        {
            for entry in entries.iter().filter(|entry| entry.name.is_some()) {
                let name = parameter_name(entry.field());
                entry.span.ensure(
                    name != "arg" && !name.starts_with("on-"),
                    "event properties are unavailable in source; use an on handler",
                )?;
            }
        }
        if let Some(arguments) = self.tag_arguments.get(&node.tag) {
            arguments.resolve(&node.tag, &mut entries)?;
        } else if let Some(property) = crate::schema::positional_property(&node.tag, &[]) {
            check_positional(&node.tag, &property, &entries)?;
        }
        if node.flag("@material-directive") {
            super::material::link(
                node.span,
                self.tag_uniforms.get(&node.tag).map_or(&[], Vec::as_slice),
                &mut entries,
            )?;
        }
        let mut position = 0;
        let mut contributed = FxHashSet::default();
        for entry in &mut entries {
            self.fold_constant_site(&node_tag, entry)?;
            match (node_tag.as_str(), entry.field()) {
                (_, crate::motion::FOCUS_REQUEST) | ("animation", "restart") => {
                    self.check_motion_input(entry, scope, false)?;
                    continue;
                }
                ("animation" | "exit", "delay") => {
                    self.check_motion_input(entry, scope, true)?;
                    continue;
                }
                _ => {}
            }
            let packed = entry
                .annotation
                .as_deref()
                .is_some_and(|mode| mode.starts_with("@args-pack:"));
            let grid_track = if node.tag == "use" && !packed || entry.field().starts_with("bind:") {
                None
            } else {
                let grid = node.text("display") == Some("grid")
                    || packed
                        && callee_index.is_some_and(|index| self.grid_receivers.contains(&index));
                crate::schema::grid_track_property(
                    if grid { "grid" } else { &node.tag },
                    entry.name.as_deref().unwrap_or(&node.tag),
                )
            };
            if let Some(property) = grid_track {
                self.check_grid_entry(entry, scope)?;
                if let PropExpr::Token(path) = &entry.value
                    && let Some(token) = node
                        .children
                        .iter()
                        .rev()
                        .filter(|child| child.tag == "tokens")
                        .flat_map(|block| &block.children)
                        .find(|child| child.tag == *path)
                {
                    self.check_grid_entry(token.require_arg(0)?, scope)?;
                }
                if entry.name.is_some() {
                    entry.name = Some(property.into());
                } else {
                    position += 1;
                }
                continue;
            }
            let field = entry.field();
            let expected = if let Some(uniform) =
                crate::schema::material::UniformField::from_key(field)
            {
                let kind = match uniform.type_name() {
                    "u32" if matches!(entry.value, PropExpr::Literal(UiValue::I64(_)))
                        || self.infer_entry(entry, scope).is_some_and(|ty| {
                            matches!(&self.graph.types[ty.0], Type::Scalar(name, ValueKind::I64) if name == "Int")
                        }) => "Int",
                    "u32" => "u64",
                    kind => kind,
                };
                Some(self.read(entry.span, kind)?)
            } else if node.tag == "@choreography" && field == "observe" {
                declared
            } else if node.tag == "emit" && field == "arg" {
                emit_payload
            } else if node.tag == "emit"
                && let Some(field) = field.strip_prefix("@arg:")
            {
                emit_payload.and_then(|ty| match &self.graph.types[ty.0] {
                    Type::PayloadFields(fields) => fields
                        .iter()
                        .find_map(|(name, ty)| (name == field).then_some(*ty)),
                    _ => None,
                })
            } else if node.tag == "bind" && field == "args" {
                shortcut_payload
            } else if let Some(fact) = field.strip_prefix("@fact:") {
                entry.span.ensure(
                    contributed.insert(SmolStr::new(fact)),
                    "duplicate style fact contribution",
                )?;
                entry
                    .span
                    .ensure(node.tag != "use", "style fact requires a retained node")?;
                Some(
                    self.graph
                        .fact(file, fact)
                        .ok_or_else(|| invalid(entry.span, format!("unknown style fact `{fact}`")))?
                        .1,
                )
            } else if node.tag.starts_with('$') && entry.name.is_none() && position == 0 {
                declared
            } else if let Some(kind) = self
                .tag_arguments
                .get(&node.tag)
                .and_then(|arguments| arguments.readonly_ports.get(parameter_name(field)))
                .cloned()
            {
                entry.span.ensure(
                    !field.starts_with("bind:"),
                    "descriptor input port is read-only",
                )?;
                Some(self.read(entry.span, &kind)?)
            } else if let Some(callee) = callee_index.and_then(|index| self.signatures.get(&index))
            {
                if entry.name.is_some()
                    && !crate::blueprint::call_root_property(entry)
                    && entry.annotation.as_deref() != Some("@args-pack:")
                {
                    callee.get(parameter_name(field)).copied()
                } else {
                    None
                }
            } else if (entry.name.is_none()
                && position == 1
                && matches!(
                    node.tag.as_str(),
                    "param" | "state" | "computed" | "out" | "let" | "provide"
                ))
                || (field == "default" && matches!(node.tag.as_str(), "@member" | "consume"))
            {
                declared
            } else if entry.name.is_none()
                && position == 1
                && matches!(node.tag.as_str(), "set" | "write-intent")
            {
                self.set_contextual_expected(node, entry, scope)
            } else {
                None
            };
            if entry.name.is_none() {
                position += 1;
            }
            let emit_arg = node.tag == "emit" && (field == "arg" || field.starts_with("@arg:"));
            // Legacy selection ports expose Value. The forwarding operation checks the
            // selected row keys against the event signature before invoking its handler.
            let expected = expected.filter(|&ty| {
                !(forwards_event
                    && field == "arg"
                    && matches!(
                        self.graph.types[self.graph.nonnull(ty).0],
                        Type::List(item) if self.graph.types[item.0] == Type::RowKey
                    )
                    && self
                        .infer_entry(entry, scope)
                        .is_some_and(|actual| self.graph.types[actual.0] == Type::Value))
            });
            let is_pattern = field == "@pattern";
            if let Some(expected) = expected
                && let Err(mut error) = self.check_entry(entry, expected, scope)
            {
                if emit_arg {
                    error.message = format!(
                        "action payload does not match its signature: {}",
                        error.message
                    );
                } else if callee_index.is_some()
                    && error.message == "expression type does not match its declaration"
                    && let Some(actual) = self.infer_entry(entry, scope)
                    && self.graph.storage(actual).0 != self.graph.storage(expected).0
                {
                    error.message = format!(
                        "argument `{}` requires `{}`, got `{}`",
                        parameter_name(field),
                        self.graph.storage(expected).0,
                        self.graph.storage(actual).0,
                    );
                }
                return Err(error);
            }
            if let Some(payload) = shortcut_payload.filter(|_| field == "args")
                && matches!(entry.value, PropExpr::Expression(_))
            {
                let value = self.static_value(entry)?;
                entry.span.ensure(
                    self.graph.accepts(payload, &value, 0),
                    "shortcut payload does not match its signature",
                )?;
                self.constant_sites.insert(entry.span, entry.clone());
                entry.value = PropExpr::Literal(value);
            }
            if let PropExpr::Literal(UiValue::Object(reference)) = &entry.value
                && let Some(name) = reference.get("@node-ref").and_then(UiValue::as_str)
            {
                entry.span.ensure(
                    scope.contains_key(format!("&{name}").as_str()),
                    "unknown lexical NodeRef in focus topology",
                )?;
            }
            if expected.is_none() && matches!(entry.value, PropExpr::Expression(_)) && !is_pattern {
                let (body, _) = entry_body(entry)?;
                self.check_expr(entry.span, &body, None, scope)?;
            }
            if let PropExpr::WriteTarget(target) = &entry.value {
                let head = crate::blueprint::path_head(target);
                if !scope.contains_key(head) {
                    entry.span.ensure(
                        self.pure(file, head).is_none_or(|value| value.function),
                        "compile-time value is read-only",
                    )?;
                    self.check_context_reference(entry.span, head)?;
                }
                if let Some(expected) = expected
                    && node.tag == "use"
                    && node.name()?.starts_with(SPECIALIZED_TEMPLATE)
                {
                    let actual = self.writable_type(entry, scope);
                    entry.span.ensure(
                        actual == Some(expected),
                        "generic binding must match the parameter type",
                    )?;
                }
            }
        }
        node.entries = entries.into();
        Ok(())
    }

    #[inline(never)]
    fn check_node_children(
        &mut self,
        node: &mut Node,
        scope: &Locals,
        control: Option<&str>,
        child_control: Option<&str>,
        callee_index: Option<usize>,
    ) -> Parsed<()> {
        let mut locals = scope.clone();
        for token in node
            .children
            .iter()
            .filter(|node| node.tag == "tokens")
            .flat_map(|block| &block.children)
        {
            if let Some(ty) = self.graph.declaration_type(token.span) {
                locals.insert(token.tag.clone(), ty);
            }
        }
        if node.tag == "template" {
            for child in node
                .children
                .iter()
                .filter(|node| matches!(node.tag.as_str(), "param" | "state" | "computed" | "out"))
            {
                if let Some(&id) = self.graph.declarations.get(&child.span) {
                    locals.insert(child.name()?.into(), id);
                }
            }
        }
        if node.tag == "for" {
            if let Some(id) = node
                .prop("in")
                .and_then(|entry| self.infer_entry(entry, scope))
                && let Type::List(item) = self.graph.types[self.graph.nonnull(id).0]
                && let Some(name) = node.text("item").filter(|name| *name != "_")
            {
                locals.insert(name.into(), item);
            }
            if let Some(name) = node.text("@index").filter(|name| *name != "_") {
                let int = self.intern(Type::Scalar("Int".into(), ValueKind::I64));
                locals.insert(name.into(), int);
            }
        }
        if let Some(id) = node.text("@virtual-adapter")
            && let Some(adapter) = self.adapters.get(id).cloned()
            && let Some(payload) = adapter.row_type.as_deref().or(adapter.cell_type.as_deref())
        {
            let ty = self.read(node.span, payload)?;
            self.graph.declarations.insert(node.span, ty);
            if node.tag == "virtual-for" {
                let item = need(node.text("item"), node.span, "missing virtual item binding")?;
                let ty = if adapter.dimensions == 2 {
                    self.virtual_cell(ty)
                } else {
                    ty
                };
                if item != "_" {
                    locals.insert(item.into(), ty);
                }
                if let Some(index) = node.text("@index").filter(|name| *name != "_") {
                    let int = self.intern(Type::Scalar("Int".into(), ValueKind::I64));
                    locals.insert(index.into(), int);
                }
            }
        }
        if node.tag == "slot" {
            let exports: Locals = node
                .entries
                .iter()
                .filter_map(|entry| {
                    let name = crate::blueprint::use_argument(entry)?;
                    (name != "part").then_some((name.into(), self.infer_entry(entry, scope)?))
                })
                .collect();
            locals.extend(exports.iter().map(|(name, ty)| (name.clone(), *ty)));
            self.slot_exports.insert(node.span, exports);
        }
        for child in node
            .children
            .iter_mut()
            .filter(|node| node.tag == "consume")
        {
            self.check_node(child, &mut locals, child_control)?;
        }
        for child in node.children.iter().filter(|node| node.tag == "consume") {
            if let (Some(name), Some(ty)) =
                (child.text("as"), self.graph.declaration_type(child.span))
            {
                locals.insert(name.into(), ty);
            }
        }
        if matches!(node.tag.as_str(), "match" | "event-match") {
            let columns: Vec<_> = node
                .entries
                .iter()
                .filter(|entry| entry.name.is_none() || entry.field() == "test")
                .map(|entry| self.infer_entry(entry, scope))
                .collect();
            let domains = columns
                .iter()
                .map(|&ty| self.pattern_domain(node.span, ty))
                .collect::<Parsed<Vec<_>>>()?;
            if node.tag == "match" {
                self.graph.match_columns.insert(node.span, columns);
            }
            let mut patterns = Vec::new();
            for arm in &mut node.children {
                if !matches!(arm.tag.as_str(), "match-arm" | "event-arm") {
                    self.check_node(arm, &mut locals.clone(), child_control)?;
                    continue;
                }
                let entry = need(arm.prop("@pattern"), arm.span, "missing match pattern")?;
                let pattern =
                    self.match_patterns(entry.span, entry.as_str().unwrap_or_default(), &domains)?;
                let mut arm_scope = self.pattern_scope(&pattern, &locals);
                let mut entries = arm.entries.to_vec();
                entries.extend(pattern.bindings().iter().map(|binding| {
                    literal(arm.span, Some("@pattern-binder"), binding.name.clone())
                }));
                arm.entries = entries.into();
                self.check_node(arm, &mut arm_scope, child_control)?;
                patterns.push(pattern.clone());
                self.graph.patterns.insert(arm.span, pattern);
            }
            let validated = if node.tag == "event-match" {
                let fallback = node
                    .children
                    .iter()
                    .rfind(|arm| arm.tag == "event-arm")
                    .and_then(|arm| arm.text("@pattern"))
                    == Some("_");
                TypedPattern::validate_handler(&patterns, &domains, fallback)
            } else {
                TypedPattern::validate_product(&patterns, &domains)
            };
            validated.map_err(|error| invalid(node.span, error))?;
            return Ok(());
        }
        for child in &mut node.children {
            if child.tag == "use"
                && child.text("@handle").is_some()
                && let Err(error) = self.specialize_template_call(child, &locals)
                && error.message != INFER_GENERIC
            {
                return Err(error);
            }
        }
        self.output_locals(&node.children, &mut locals)?;
        let projections = callee_index
            .and_then(|index| self.slot_signatures.get(&index))
            .cloned();
        let mut default_locals = projections
            .as_ref()
            .and_then(|slots| slots.get("default"))
            .map(|exports| {
                let mut scope = locals.clone();
                scope.extend(exports.iter().map(|(name, ty)| (name.clone(), *ty)));
                scope
            });
        let mut lets = FxHashSet::default();
        for index in 0..node.children.len() {
            let child = &node.children[index];
            if child.tag == "consume" {
                continue;
            }
            if child.tag == "on" {
                let event = child.name()?;
                if self.tag_events.contains_key(&node.tag)
                    || crate::schema::builtin_tag(&node.tag).is_some()
                {
                    let known = !matches!(
                        fret_core::EventKind::named(event),
                        fret_core::EventKind::Custom(_)
                    ) || self.descriptor_event(node, control, event).is_some();
                    if !known {
                        return Err(invalid(
                            child.span,
                            format!("unknown event `{event}` on `{}`", node.tag),
                        ));
                    }
                }
            }
            if child.tag == "on" {
                let positional = child.text("@event-binder");
                let bindings = child
                    .entries
                    .iter()
                    .filter_map(|entry| {
                        Some((entry.field().strip_prefix("@bind:")?, entry.as_str()?))
                    })
                    .collect::<Vec<_>>();
                if positional.is_some() || !bindings.is_empty() {
                    let ty = need(
                        self.event_type(node, child, control)?,
                        child.span,
                        "event payload binder requires a value-bearing event",
                    )?;
                    self.graph.declarations.insert(child.span, ty);
                    let mut event_locals = locals.clone();
                    event_locals.insert("@event-handler".into(), ty);
                    if let Type::PayloadFields(fields) = &self.graph.types[ty.0] {
                        let mut seen = FxHashSet::default();
                        let mut names = FxHashSet::default();
                        for (field, local) in bindings {
                            child
                                .span
                                .ensure(seen.insert(field), "duplicate event field binding")?;
                            let field_ty = need(
                                fields
                                    .iter()
                                    .find_map(|(name, ty)| (name == field).then_some(*ty)),
                                child.span,
                                "unknown event payload field",
                            )?;
                            if local != "_" {
                                child
                                    .span
                                    .ensure(names.insert(local), "duplicate local event binding")?;
                                event_locals.insert(local.into(), field_ty);
                            }
                        }
                        if let Some(local) = positional.filter(|name| *name != "_") {
                            let field_ty = need(
                                fields
                                    .iter()
                                    .find_map(|(field, ty)| (field == local).then_some(*ty)),
                                child.span,
                                "unknown event payload field",
                            )?;
                            event_locals.insert(local.into(), field_ty);
                            let mut entries = child.entries.to_vec();
                            if let Some(entry) = entries
                                .iter_mut()
                                .find(|entry| entry.field() == "@event-binder")
                            {
                                entry.name = Some(format!("@bind:{local}").into());
                            }
                            node.children[index].entries = entries.into();
                        }
                    } else {
                        child.span.ensure(
                            bindings.is_empty(),
                            "positional event requires a positional binding",
                        )?;
                        if let Some(binder) = positional.filter(|name| *name != "_") {
                            event_locals.insert(binder.into(), ty);
                        }
                    }
                    self.check_node(&mut node.children[index], &mut event_locals, child_control)?;
                    continue;
                }
            }
            let child = &mut node.children[index];
            if let Some(slots) = &projections
                && child.slot_input()
                && let Some(exports) = slots.get(child.name()?)
            {
                let mut projection = locals.clone();
                for (name, ty) in exports {
                    let alias = child.text(&format!("@slot-import:{name}")).unwrap_or(name);
                    projection.insert(alias.into(), *ty);
                }
                self.check_node(child, &mut projection, child_control)?;
                continue;
            }
            let locals = if node.tag == "use"
                && !child.slot_input()
                && !matches!(child.tag.as_str(), "on" | "@root" | "style" | "tokens")
            {
                default_locals.as_mut().unwrap_or(&mut locals)
            } else {
                &mut locals
            };
            self.check_node(child, locals, child_control)?;
            if child.tag == "use" && child.text("@handle").is_some() {
                self.output_locals(std::slice::from_ref(child), locals)?;
            }
            if child.tag == "let" {
                let name = child.name()?;
                if name == "_" {
                    continue;
                }
                child.span.ensure(
                    lets.insert(SmolStr::new(name)),
                    "duplicate lexical let binding",
                )?;
                if let Some(id) = self
                    .graph
                    .declarations
                    .get(&child.span)
                    .copied()
                    .or_else(|| {
                        child
                            .arg(1)
                            .and_then(|entry| self.infer_entry(entry, locals))
                    })
                {
                    locals.insert(name.into(), id);
                    self.graph.declarations.insert(child.span, id);
                }
            }
        }
        Ok(())
    }

    fn finish_slot_signature(&mut self, index: usize, nodes: &[Node]) {
        let mut slots = FxHashMap::<SmolStr, Locals>::default();
        let mut pending: Vec<_> = nodes.iter().map(|node| (node, false)).collect();
        while let Some((node, projection)) = pending.pop() {
            if let Some(exports) = self.slot_exports.remove(&node.span)
                && !projection
                && let Ok(name) = node.name()
            {
                use std::collections::hash_map::Entry;
                match slots.entry(name.into()) {
                    Entry::Occupied(mut slot) => {
                        slot.get_mut()
                            .retain(|name, ty| exports.get(name) == Some(ty));
                    }
                    Entry::Vacant(slot) => {
                        slot.insert(exports);
                    }
                }
            }
            pending.extend(
                node.children
                    .iter()
                    .map(|child| (child, node.tag == "use" && child.slot_input())),
            );
        }
        if !slots.is_empty() {
            self.slot_signatures.insert(index, slots);
        }
    }

    fn shortcut_payload(&self, node: &Node) -> Parsed<Option<TypeId>> {
        if node.tag != "bind" {
            return Ok(None);
        }
        let Some(command) = node.arg(1) else {
            return Ok(None);
        };
        let called = command.annotation.as_deref() == Some("@shortcut-call");
        let signature = command
            .as_str()
            .and_then(|name| self.action_signatures.get(name))
            .copied();
        let args = node.prop("args");
        match signature {
            Some(Some(ty)) => {
                let named = matches!(self.graph.types[ty.0], Type::PayloadFields(_));
                if called || named {
                    let args = need(args, command.span, "shortcut requires its declared payload")?;
                    args.span.ensure(
                        (args.annotation.as_deref() == Some("@shortcut-fields")) == named,
                        if named {
                            "named shortcut requires named payload fields"
                        } else {
                            "shortcut requires a single positional payload"
                        },
                    )?;
                    return Ok(Some(ty));
                }
            }
            Some(None) if called => {
                command
                    .span
                    .ensure(args.is_none(), "shortcut action has no payload")?;
            }
            None if called => {
                return Err(invalid(
                    command.span,
                    "shortcut call requires a declared action",
                ));
            }
            _ => {}
        }
        Ok(None)
    }

    fn infer_entry(&mut self, entry: &Entry, scope: &Locals) -> Option<TypeId> {
        if matches!(entry.value, PropExpr::Expression(_)) {
            return self.infer_expr(entry.span, &entry_body(entry).ok()?.0, scope);
        }
        if let Some(unit) = entry_unit(entry) {
            return self.scalar_type(unit);
        }
        if let PropExpr::Token(path) = &entry.value {
            return self.token_type(entry.span.file_id, path, scope);
        }
        let value = entry.literal()?;
        if matches!(value, UiValue::Length(Length::Auto)) {
            return Some(self.intern(Type::Auto));
        }
        let kind = ValueKind::from(&value);
        let name = match kind {
            ValueKind::Bool => "Bool",
            ValueKind::Str => "String",
            ValueKind::I64 => "Int",
            ValueKind::U64 => "u64",
            ValueKind::F64 => "Number",
            ValueKind::Length => "Length",
            ValueKind::Color => "Color",
            ValueKind::Null => "Null",
            _ => return None,
        };
        Some(self.intern(Type::Scalar(name.into(), kind)))
    }

    fn infer_expr(
        &mut self,
        span: SourceSpan,
        expr: &SyntaxNode,
        scope: &Locals,
    ) -> Option<TypeId> {
        if let Some(&ty) = self.graph.expr_types.get(&(span, expr.range())) {
            return Some(ty);
        }
        match expr.kind() {
            K::NameExpr | K::CallExpr => {
                let name = compact(&child(expr, K::Name)?);
                let call = expr.kind() == K::CallExpr;
                if let Some(id) = scope.get(name.as_str()).copied().filter(|_| !call) {
                    return Some(id);
                }
                if let Some(signature) = self
                    .pure(span.file_id, &name)
                    .filter(|sig| sig.function == call)
                {
                    return signature.result;
                }
                if call {
                    return self.infer_intrinsic(span, expr, &name, scope);
                }
                if name == "transparent" {
                    return self.scalar_type("Color");
                }
                let (ty, case) = name.rsplit_once("::")?;
                let id = self.resolve_value_type(span, ty).ok()??;
                self.graph.case(id, case).map(|_| id)
            }
            K::ParenExpr => self.infer_expr(span, &expressions(expr).next()?, scope),
            K::TernaryExpr | K::MatchExpr => self.infer_common(span, value_branches(expr), scope),
            K::BinaryExpr if has_token(expr, K::Coalesce) => {
                let mut operands = expressions(expr);
                let left = self.infer_expr(span, &operands.next()?, scope)?;
                let right = self.infer_expr(span, &operands.next()?, scope);
                self.coalesce_type(left, right)
            }
            K::PrefixExpr if has_token(expr, K::Bang) => self.scalar_type("Bool"),
            K::PrefixExpr if crate::expr::leaf_literal(expr).ok()?.is_none() => {
                self.infer_expr(span, &expressions(expr).next()?, scope)
            }
            K::LiteralExpr | K::PrefixExpr => {
                let value = crate::expr::leaf_literal(expr).ok()??;
                if let Some(unit) = literal_unit(expr) {
                    return if unit == "TrackSize" {
                        Some(self.intern(Type::TrackSize))
                    } else {
                        self.scalar_type(unit)
                    };
                }
                self.infer_entry(&literal(span, None, value), scope)
            }
            K::ListExpr | K::RecordExpr => self.infer_index_base(span, expr, scope),
            K::FmtString => Some(self.intern(Type::Scalar("String".into(), ValueKind::Str))),
            K::PostfixField => {
                if let Some(id) = scope.get(compact(expr).as_str()) {
                    return Some(*id);
                }
                let base = self.infer_expr(span, &expressions(expr).next()?, scope)?;
                let field = tokens(expr).find(|token| token.kind() == K::Ident)?;
                let nonnull = self.graph.nonnull(base);
                if let Type::Map(item) = self.graph.types[nonnull.0] {
                    return Some(self.nullable(item));
                }
                let ty = self.graph.member_type(nonnull, field.text())?;
                Some(if base == nonnull {
                    ty
                } else {
                    self.nullable(ty)
                })
            }
            K::BinaryExpr => {
                let op = tokens(expr).next()?;
                if matches!(
                    op.kind(),
                    K::EqEq | K::NotEq | K::Lt | K::Le | K::Gt | K::Ge | K::And | K::Or
                ) {
                    return Some(self.intern(Type::Scalar("Bool".into(), ValueKind::Bool)));
                }
                let mut args = expressions(expr);
                let left = self.infer_expr(span, &args.next()?, scope)?;
                let right = self.infer_expr(span, &args.next()?, scope)?;
                let duration = self.scalar_type("Duration")?;
                if left == duration || right == duration {
                    let unitless = |ty: TypeId| match &self.graph.types[ty.0] {
                        Type::Scalar(_, ValueKind::I64 | ValueKind::U64) => true,
                        Type::Scalar(name, ValueKind::F64) => {
                            matches!(name.as_str(), "Number" | "F64")
                        }
                        _ => false,
                    };
                    return match op.kind() {
                        K::Plus | K::Minus | K::Percent
                            if left == duration && right == duration =>
                        {
                            Some(duration)
                        }
                        K::Star
                            if (left == duration && unitless(right))
                                || (right == duration && unitless(left)) =>
                        {
                            Some(duration)
                        }
                        K::Slash if left == duration && right == duration => {
                            self.scalar_type("Number")
                        }
                        K::Slash if left == duration && unitless(right) => Some(duration),
                        _ => None,
                    };
                }
                if matches!(op.kind(), K::Star | K::Slash) {
                    let is_length = |ty: TypeId| {
                        matches!(self.graph.types[ty.0], Type::Scalar(_, ValueKind::Length))
                    };
                    if is_length(left) && is_length(right) && op.kind() == K::Slash {
                        return Some(self.intern(Type::Scalar("Number".into(), ValueKind::F64)));
                    }
                    if is_length(left) {
                        return Some(left);
                    }
                    if is_length(right) && op.kind() == K::Star {
                        return Some(right);
                    }
                    if op.kind() == K::Slash
                        && matches!(
                            self.graph.types[left.0],
                            Type::Scalar(_, ValueKind::I64 | ValueKind::F64)
                        )
                    {
                        return Some(self.intern(Type::Scalar("Number".into(), ValueKind::F64)));
                    }
                }
                self.common_type(left, right)
            }
            K::PostfixIndex => {
                let base = self.infer_index_base(span, &expressions(expr).next()?, scope)?;
                let item = match self.graph.types[self.graph.nonnull(base).0] {
                    Type::List(item) | Type::Map(item) => item,
                    Type::Scalar(_, ValueKind::Vec2 | ValueKind::Vec3 | ValueKind::Vec4) => {
                        self.intern(Type::Scalar("Number".into(), ValueKind::F64))
                    }
                    _ => return None,
                };
                Some(self.nullable(item))
            }
            _ => None,
        }
    }

    fn infer_intrinsic(
        &mut self,
        span: SourceSpan,
        expr: &SyntaxNode,
        name: &str,
        scope: &Locals,
    ) -> Option<TypeId> {
        match name {
            "minmax" => return Some(self.intern(Type::TrackSize)),
            "input_prompt" | "span" => {
                let name = if name == "span" { "@span" } else { "@prompt" };
                return Some(self.intern(Type::Scalar(name.into(), ValueKind::Object)));
            }
            "filter_contains" => return self.infer_expr(span, &expressions(expr).next()?, scope),
            "abs" | "round" | "floor" | "ceil" => {
                return self.numeric_operand(span, &expressions(expr).next()?, scope);
            }
            "min" | "max" | "clamp" => {
                let mut args = expressions(expr);
                let first = self.numeric_operand(span, &args.next()?, scope)?;
                return args.try_fold(first, |left, arg| {
                    let right = self.numeric_operand(span, &arg, scope)?;
                    self.common_numeric_type(left, right)
                });
            }
            "lerp" | "safe_div" => {
                let mut args = expressions(expr);
                let left = self.numeric_operand(span, &args.next()?, scope)?;
                let right = self.numeric_operand(span, &args.next()?, scope)?;
                if name == "lerp" {
                    let amount = self.numeric_operand(span, &args.next()?, scope)?;
                    if matches!(
                        self.graph.types[amount.0],
                        Type::Scalar(_, ValueKind::Length)
                    ) {
                        return None;
                    }
                    let combined = self.common_numeric_type(left, right)?;
                    if matches!(
                        self.graph.types[combined.0],
                        Type::Scalar(_, ValueKind::Length | ValueKind::F64)
                    ) {
                        return Some(combined);
                    }
                } else if matches!(self.graph.types[left.0], Type::Scalar(_, ValueKind::Length))
                    && matches!(
                        self.graph.types[right.0],
                        Type::Scalar(_, ValueKind::I64 | ValueKind::F64)
                    )
                {
                    return Some(left);
                }
                return self.scalar_type("Number");
            }
            _ => {}
        }
        let name = match name {
            "len" => "Int",
            "contains" | "provided" | "connected" | "local_route" | "has_slot"
            | "slot_has_output" => "Bool",
            "lower" | "trim" | "t" | "repeat" | "polygon" | "linear_gradient"
            | "radial_gradient" | "wave" | "shake" | "jitter" => "String",
            "linear_rgba" | "display_p3" | "oklab" | "oklch" | "alpha" | "with_alpha" | "mix"
            | "transparent" => "Color",
            _ => return None,
        };
        self.scalar_type(name)
    }

    fn numeric_operand(
        &mut self,
        span: SourceSpan,
        arg: &SyntaxNode,
        scope: &Locals,
    ) -> Option<TypeId> {
        let ty = self.infer_expr(span, arg, scope)?;
        // A missing operand faults, so it does not make a successful result nullable.
        let ty = self.graph.nonnull(ty);
        matches!(
            self.graph.types[ty.0],
            Type::Scalar(
                _,
                ValueKind::I64 | ValueKind::U64 | ValueKind::F64 | ValueKind::Length
            )
        )
        .then_some(ty)
    }

    fn common_numeric_type(&mut self, left: TypeId, right: TypeId) -> Option<TypeId> {
        if let Some(ty) = self.common_type(left, right) {
            return Some(ty);
        }
        let (left, right) = match (&self.graph.types[left.0], &self.graph.types[right.0]) {
            (Type::Scalar(_, ValueKind::U64), Type::Scalar(name, kind))
            | (Type::Scalar(name, kind), Type::Scalar(_, ValueKind::U64)) => (name, kind),
            _ => return None,
        };
        match right {
            ValueKind::I64 => self.scalar_type("u64"),
            ValueKind::F64 if left == "Number" => self.scalar_type("Number"),
            _ => None,
        }
    }

    fn infer_common(
        &mut self,
        span: SourceSpan,
        mut values: impl Iterator<Item = SyntaxNode>,
        scope: &Locals,
    ) -> Option<TypeId> {
        let first = self.infer_expr(span, &values.next()?, scope)?;
        values.try_fold(first, |left, right| {
            let right = self.infer_expr(span, &right, scope)?;
            self.common_type(left, right)
        })
    }

    fn infer_index_base(
        &mut self,
        span: SourceSpan,
        expr: &SyntaxNode,
        scope: &Locals,
    ) -> Option<TypeId> {
        if let Some(&ty) = self.graph.expr_types.get(&(span, expr.range())) {
            return Some(ty);
        }
        let list = match expr.kind() {
            K::ParenExpr => return self.infer_index_base(span, &expressions(expr).next()?, scope),
            K::ListExpr => true,
            K::RecordExpr => false,
            _ => return self.infer_expr(span, expr, scope),
        };
        let mut values = expr
            .children()
            .filter_map(|node| {
                if list {
                    Some(node)
                } else {
                    expressions(&node).next()
                }
            })
            .peekable();
        let item = if values.peek().is_some() {
            self.infer_common(span, values, scope)?
        } else {
            self.intern(Type::Scalar("Null".into(), ValueKind::Null))
        };
        Some(self.intern(if list {
            Type::List(item)
        } else {
            Type::Map(item)
        }))
    }

    fn check_index(&mut self, span: SourceSpan, expr: &SyntaxNode, scope: &Locals) -> Parsed<()> {
        let mut operands = expressions(expr);
        let Some(base) = operands
            .next()
            .and_then(|expr| self.infer_index_base(span, &expr, scope))
        else {
            return Ok(());
        };
        let container = match self.graph.types[self.graph.nonnull(base).0] {
            Type::List(_) => ValueKind::List,
            Type::Map(_) => ValueKind::Object,
            Type::Scalar(_, kind @ (ValueKind::Vec2 | ValueKind::Vec3 | ValueKind::Vec4)) => kind,
            _ => return Ok(()),
        };
        let Some(key) = operands
            .next()
            .and_then(|expr| self.infer_expr(span, &expr, scope))
        else {
            return Ok(());
        };
        let key = match self.graph.types[self.graph.nonnull(key).0] {
            Type::Scalar(_, kind) => kind,
            Type::Union(_) => ValueKind::Str,
            // These types can carry the required key kind, which is checked at lookup.
            Type::Value | Type::RowKey => return Ok(()),
            _ => ValueKind::Object,
        };
        if let Some(message) = index_key_error(container, key) {
            return Err(invalid(span, message));
        }
        Ok(())
    }

    fn check_entry(&mut self, entry: &Entry, expected: TypeId, scope: &Locals) -> Parsed<()> {
        if let Some(value) = entry.literal() {
            if let Some(actual) = entry_unit(entry).and_then(|unit| self.scalar_type(unit)) {
                entry.span.ensure(
                    self.graph.assignable(actual, expected),
                    "literal unit does not match its declared type",
                )?;
            }
            return self.check_literal(entry.span, expected, &value);
        }
        if matches!(entry.value, PropExpr::Expression(_)) {
            let (expr, _) = entry_body(entry)?;
            self.check_expr(entry.span, &expr, Some(expected), scope)?;
        }
        Ok(())
    }

    fn check_motion_input(&mut self, entry: &Entry, scope: &Locals, delay: bool) -> Parsed<()> {
        let span = entry.span;
        let message = if delay {
            "expected an animation delay of type Duration"
        } else {
            "expected a discrete impulse value"
        };
        let ty = if matches!(entry.value, PropExpr::Expression(_)) {
            let (body, _) = entry_body(entry)?;
            let ty = self.check_expr(span, &body, None, scope)?;
            if !delay {
                // The ordinary expression compiler represents action references as strings.
                let mut pending = vec![body];
                while let Some(expr) = pending.pop() {
                    span.ensure(self.graph.action_value(span, &expr).is_none(), message)?;
                    pending.extend(expr.children());
                }
            }
            ty
        } else {
            self.infer_entry(entry, scope)
        };
        let ty = need(ty, span, message)?;
        let allowed = if delay {
            Some(ty) == self.scalar_type("Duration")
        } else {
            let base = self.graph.nonnull(ty);
            match &self.graph.types[base.0] {
                Type::Scalar(name, _) => matches!(
                    name.as_str(),
                    "Int" | "I64" | "u64" | "U64" | "Bool" | "String" | "Null"
                ),
                Type::RowKey | Type::Union(_) => true,
                Type::Nominal(index) => matches!(self.graph.nominal[*index].1, Members::Enum(_)),
                _ => false,
            }
        };
        span.ensure(allowed, message)
    }

    fn check_grid_entry(&mut self, entry: &Entry, scope: &Locals) -> Parsed<()> {
        let track = self.intern(Type::TrackSize);
        let list = self.intern(Type::List(track));
        let expected = self.nullable(list);
        let span = entry.span;
        match &entry.value {
            PropExpr::Expression(_) => {
                let (body, _) = entry_body(entry)?;
                let mut values = vec![body.clone()];
                let mut uses_list = false;
                while let Some(value) = values.pop() {
                    match value.kind() {
                        K::ListExpr => uses_list = true,
                        K::ParenExpr => values.extend(expressions(&value)),
                        K::MatchExpr | K::TernaryExpr => values.extend(value_branches(&value)),
                        _ => {}
                    }
                }
                let ty = self.check_expr(span, &body, uses_list.then_some(expected), scope)?;
                span.ensure(
                    ty.is_none_or(|ty| {
                        self.graph.assignable(ty, expected)
                            || matches!(
                                self.graph.types[self.graph.nonnull(ty).0],
                                Type::Scalar(_, ValueKind::Str) | Type::Value
                            )
                    }),
                    "grid tracks require a List<TrackSize> or grid track text",
                )
            }
            PropExpr::Literal(value) => span.ensure(
                value.as_str().is_some() || self.graph.accepts(expected, value, 0),
                "grid tracks require a List<TrackSize> or grid track text",
            ),
            _ => Ok(()),
        }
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

    fn match_patterns(
        &mut self,
        span: SourceSpan,
        text: &str,
        domains: &[MatchDomain],
    ) -> Parsed<TypedPattern> {
        let checks = vec!["null"; domains.len()].join(", ");
        let prefix = format!("match ({checks}) {{ ");
        let (syntax, wrapper) = parse_body(&format!("{prefix}{text} => null }}"), false)
            .map_err(|error| invalid(span, error.to_string()))?;
        let arm = need(child(&syntax, K::ValueArm), span, "missing match arm")?;
        self.check_pattern(span, &arm, domains, prefix.len() as u32 + wrapper)
    }

    fn check_pattern(
        &mut self,
        span: SourceSpan,
        arm: &SyntaxNode,
        domains: &[MatchDomain],
        prefix: u32,
    ) -> Parsed<TypedPattern> {
        TypedPattern::parse_product_with_references(
            arm,
            domains,
            false,
            Some((&self.graph, span.file_id)),
            &mut |range, ty, case| {
                self.pattern_references
                    .entry(span)
                    .or_default()
                    .push(PatternReference {
                        offset: range.start.saturating_sub(prefix),
                        ty,
                        case: case.into(),
                    });
            },
        )
        .map_err(|error| invalid(span, error.to_string()))
    }

    fn pattern_scope(&self, pattern: &TypedPattern, scope: &Locals) -> Locals {
        let mut scope = scope.clone();
        scope.extend(
            pattern
                .bindings()
                .iter()
                .filter_map(|binding| Some((binding.name.clone(), binding.id?))),
        );
        scope
    }

    fn check_expr(
        &mut self,
        span: SourceSpan,
        expr: &SyntaxNode,
        expected: Option<TypeId>,
        scope: &Locals,
    ) -> Parsed<Option<TypeId>> {
        let base = expected.map(|ty| self.graph.nonnull(ty));
        let actual = match expr.kind() {
            K::PureBlock => {
                let mut scope = scope.clone();
                let mut seen = FxHashSet::default();
                for binding in children(expr, K::Let) {
                    let name = need(
                        tokens(&binding)
                            .filter(|token| token.kind() == K::Ident)
                            .nth(1),
                        span,
                        "missing let binding",
                    )?;
                    let declared = child(&binding, K::TypeExpr)
                        .map(|ty| self.read_syntax(span, &ty))
                        .transpose()?;
                    let init = need(
                        expressions(&binding).next(),
                        span,
                        "missing let initializer",
                    )?;
                    let actual = self.check_expr(span, &init, declared, &scope)?;
                    if name.text() != "_" {
                        span.ensure(
                            seen.insert(SmolStr::new(name.text())),
                            "duplicate lexical let binding",
                        )?;
                        if let Some(ty) = declared.or(actual) {
                            scope.insert(name.text().into(), ty);
                            self.note_expr_type(span, &binding, ty);
                        } else {
                            scope.remove(name.text());
                        }
                    }
                }
                let tail = need(expressions(expr).next(), span, "missing pure block result")?;
                self.check_expr(span, &tail, expected, &scope)?
            }
            K::NameExpr | K::CallExpr => self.check_name(span, expr, expected, scope)?,
            K::ListExpr => self.check_list(span, expr, expected, scope)?,
            K::RecordExpr => self.check_record(span, expr, expected, scope)?,
            K::FmtString => {
                for segment in children(expr, K::Interpolation) {
                    let value = need(
                        expressions(&segment).next(),
                        span,
                        "missing interpolation value",
                    )?;
                    self.check_expr(span, &value, None, scope)?;
                }
                self.scalar_type("String")
            }
            K::MatchExpr => {
                let mut domains = Vec::new();
                for input in expressions(expr) {
                    let ty = self.check_expr(span, &input, None, scope)?;
                    domains.push(self.pattern_domain(span, ty)?);
                }
                let mut patterns = Vec::new();
                let mut result = None;
                for arm in children(expr, K::ValueArm) {
                    let pattern = self.check_pattern(span, &arm, &domains, 0)?;
                    let locals = self.pattern_scope(&pattern, scope);
                    let value = need(expressions(&arm).next(), span, "missing match arm value")?;
                    let ty = self.check_expr(span, &value, expected, &locals)?;
                    if expected.is_none() {
                        result = self
                            .join_branch(span, result, ty)
                            .map_err(|_| invalid(span, "match arm types do not unify"))?;
                    }
                    self.graph
                        .value_patterns
                        .insert((span, arm.range()), pattern.clone());
                    patterns.push(pattern);
                }
                TypedPattern::validate_product(&patterns, &domains)
                    .map_err(|message| invalid(span, message))?;
                expected.or(result)
            }
            K::ParenExpr => {
                let inner = need(expressions(expr).next(), span, "missing grouped expression")?;
                self.check_expr(span, &inner, expected, scope)?
            }
            K::TernaryExpr => {
                let mut children = expressions(expr);
                if let Some(test) = children.next() {
                    let ty = self.check_expr(span, &test, None, scope)?;
                    span.ensure(
                        ty.is_none_or(|ty| !self.graph.opaque(ty)),
                        "opaque type parameter cannot be used as a condition",
                    )?;
                }
                let yes = need(children.next(), span, "missing true branch")?;
                let no = need(children.next(), span, "missing false branch")?;
                let yes = self.check_expr(span, &yes, expected, scope)?;
                let no = self.check_expr(span, &no, expected, scope)?;
                expected.or_else(|| match (yes, no) {
                    (Some(yes), Some(no)) => self.common_type(yes, no),
                    _ => yes.or(no),
                })
            }
            K::BinaryExpr if has_token(expr, K::Coalesce) => {
                let mut operands = expressions(expr);
                let left = need(operands.next(), span, "missing coalesce operand")?;
                let right = need(operands.next(), span, "missing coalesce fallback")?;
                let left_type = self.check_expr(span, &left, None, scope)?;
                let contextual = self.coalesce_context(span, left_type, &right, expected)?;
                let right_type = self.check_expr(span, &right, contextual, scope)?;
                let result = left_type.and_then(|left| self.coalesce_type(left, right_type));
                span.ensure(
                    left_type.is_none() || right_type.is_none() || result.is_some(),
                    "coalesce operand types do not unify",
                )?;
                result
            }
            K::LiteralExpr | K::PrefixExpr
                if let Some(value) = crate::expr::leaf_literal(expr)
                    .map_err(|error| invalid(span, error.to_string()))? =>
            {
                let actual = self.infer_expr(span, expr, scope);
                if let Some(expected) = expected {
                    if let Some(actual) = actual.filter(|_| literal_unit(expr).is_some()) {
                        span.ensure(
                            self.graph.assignable(actual, expected),
                            "literal unit does not match its declared type",
                        )?;
                    }
                    span.ensure(
                        value == UiValue::Null || !self.graph.has_cases(expected),
                        "enum value requires a linked case constructor",
                    )?;
                    self.check_literal(span, expected, &value)?;
                }
                actual
                    .filter(|&actual| expected.is_none_or(|ty| self.graph.assignable(actual, ty)))
                    .or(base)
            }
            _ => {
                let mut children = Vec::new();
                for operand in expressions(expr) {
                    children.push(self.check_expr(span, &operand, None, scope)?);
                }
                let opaque = children.iter().flatten().any(|&ty| self.graph.opaque(ty));
                let equality = expr.kind() == K::BinaryExpr
                    && tokens(expr).any(|token| matches!(token.kind(), K::EqEq | K::NotEq));
                if matches!(
                    expr.kind(),
                    K::PostfixField | K::PostfixIndex | K::PrefixExpr | K::BinaryExpr
                ) {
                    span.ensure(!opaque || equality, "operation on an opaque type parameter")?;
                }
                if equality && !self.active_instances.is_empty() {
                    span.ensure(
                        children
                            .iter()
                            .flatten()
                            .all(|&ty| !self.graph.has_capability(ty)),
                        "generic equality requires value-comparable arguments",
                    )?;
                }
                match expr.kind() {
                    K::BinaryExpr | K::PrefixExpr
                        if tokens(expr).any(|token| {
                            matches!(
                                token.kind(),
                                K::Plus | K::Minus | K::Star | K::Slash | K::Percent
                            )
                        }) =>
                    {
                        for ty in children.into_iter().flatten() {
                            span.ensure(
                                self.graph.nonnull(ty) == ty
                                    && !matches!(
                                        self.graph.types[ty.0],
                                        Type::Size | Type::TrackSize | Type::Auto
                                    ),
                                "invalid arithmetic operand types",
                            )?;
                        }
                    }
                    K::PostfixIndex => self.check_index(span, expr, scope)?,
                    K::PostfixField => {
                        let reference = compact(expr);
                        span.ensure(
                            !reference.starts_with('&')
                                || scope.contains_key(reference.as_str())
                                || !scope
                                    .contains_key(format!("@conditional:{reference}").as_str()),
                            "conditionally absent output must have a nullable type",
                        )?;
                        if let Some(Some(ty)) = children.first()
                            && let Some((_, Members::Struct(fields))) =
                                self.graph.nominal_type(self.graph.nonnull(*ty))
                            && let Some(name) = tokens(expr).find(|token| token.kind() == K::Ident)
                            && !fields.iter().any(|(field, ..)| field == name.text())
                        {
                            return Err(invalid(
                                span,
                                format!("unknown record field `{}`", name.text()),
                            ));
                        }
                    }
                    _ => {}
                }
                self.infer_expr(span, expr, scope)
            }
        };
        if let Some(actual) = actual {
            if let Some(expected) = expected {
                span.ensure(
                    self.graph.assignable(actual, expected) || base == Some(actual),
                    "expression type does not match its declaration",
                )?;
            }
            self.note_expr_type(span, expr, actual);
        }
        Ok(actual)
    }

    fn note_expr_type(&mut self, span: SourceSpan, expr: &SyntaxNode, ty: TypeId) {
        self.graph.expr_types.insert((span, expr.range()), ty);
    }

    fn set_contextual_expected(
        &self,
        node: &Node,
        entry: &Entry,
        scope: &Locals,
    ) -> Option<TypeId> {
        let path = node.arg(0)?.as_str()?;
        let target = if let Some(&ty) = scope.get(path) {
            ty
        } else {
            let mut segments = path.split('.');
            let head = segments.next()?;
            let mut current = scope.get(head).copied()?;
            for segment in segments {
                let nonnull = self.graph.nonnull(current);
                current = self.graph.member_type(nonnull, segment)?;
            }
            current
        };
        let PropExpr::Expression(_) = &entry.value else {
            return None;
        };
        let (body, _) = entry_body(entry).ok()?;
        let base = self.graph.nonnull(target);
        let mut stack = vec![body];
        while let Some(mut cur) = stack.pop() {
            while cur.kind() == K::ParenExpr {
                let Some(inner) = expressions(&cur).next() else {
                    break;
                };
                cur = inner;
            }
            match cur.kind() {
                K::TernaryExpr | K::MatchExpr => stack.extend(value_branches(&cur)),
                K::ListExpr if matches!(self.graph.types[base.0], Type::List(_)) => {
                    return Some(target);
                }
                K::RecordExpr
                    if matches!(
                        self.graph.types[base.0],
                        Type::Map(_) | Type::Nominal(_) | Type::PayloadFields(_)
                    ) =>
                {
                    return Some(target);
                }
                K::NameExpr | K::CallExpr
                    if self.graph.has_cases(base)
                        && child(&cur, K::Name)
                            .map(|n| compact(&n))
                            .is_some_and(|name| !scope.contains_key(name.as_str())) =>
                {
                    return Some(target);
                }
                _ => {}
            }
        }
        None
    }

    fn coalesce_context(
        &self,
        span: SourceSpan,
        left: Option<TypeId>,
        right: &SyntaxNode,
        expected: Option<TypeId>,
    ) -> Parsed<Option<TypeId>> {
        let Some(left) = left else { return Ok(None) };
        let base = match self.graph.types[left.0] {
            Type::Scalar(_, ValueKind::Null) => return Ok(expected),
            Type::Nullable(base) => base,
            _ => return Ok(None),
        };
        if self.graph.has_cases(base) {
            return Ok(Some(left));
        }
        let mut value = right.clone();
        while value.kind() == K::ParenExpr {
            let inner = need(
                expressions(&value).next(),
                span,
                "missing grouped expression",
            )?;
            value = inner;
        }
        let contextual = match self.graph.types[base.0] {
            Type::List(_) => value.kind() == K::ListExpr,
            Type::Map(_) | Type::Nominal(_) | Type::PayloadFields(_) => {
                value.kind() == K::RecordExpr
            }
            Type::Action(_) | Type::Union(_) | Type::Scalar(_, ValueKind::Str) => {
                crate::expr::leaf_literal(&value)
                    .map_err(|error| invalid(span, error.to_string()))?
                    .is_some_and(|value| {
                        value.as_str().is_some() && self.graph.accepts(base, &value, 0)
                    })
            }
            _ => false,
        };
        Ok(contextual.then_some(base))
    }

    fn coalesce_type(&mut self, left: TypeId, right: Option<TypeId>) -> Option<TypeId> {
        match self.graph.types[left.0] {
            Type::Scalar(_, ValueKind::Null) => right,
            Type::Nullable(base) => self.common_type(base, right?),
            _ => Some(left),
        }
    }

    fn join_branch(
        &mut self,
        span: SourceSpan,
        previous: Option<TypeId>,
        next: Option<TypeId>,
    ) -> Parsed<Option<TypeId>> {
        let (Some(previous), Some(next)) = (previous, next) else {
            return Ok(previous.or(next));
        };
        self.common_type(previous, next)
            .map(Some)
            .ok_or_else(|| invalid(span, "expression branch types do not unify"))
    }

    fn common_type(&mut self, previous: TypeId, next: TypeId) -> Option<TypeId> {
        let previous_base = self.graph.nonnull(previous);
        let next_base = self.graph.nonnull(next);
        if previous_base != next_base
            && matches!(
                (&self.graph.types[previous_base.0], &self.graph.types[next_base.0]),
                (Type::Scalar(name, ValueKind::F64), Type::Scalar(_, ValueKind::I64))
                    | (Type::Scalar(_, ValueKind::I64), Type::Scalar(name, ValueKind::F64))
                    if name == "Duration"
            )
        {
            return None;
        }
        if self.graph.assignable(next, previous) {
            Some(previous)
        } else if self.graph.assignable(previous, next) {
            Some(next)
        } else if matches!(
            self.graph.types[previous.0],
            Type::Scalar(_, ValueKind::Null)
        ) {
            Some(self.nullable(next))
        } else if matches!(self.graph.types[next.0], Type::Scalar(_, ValueKind::Null)) {
            Some(self.nullable(previous))
        } else if self.graph.nonnull(previous) != previous || self.graph.nonnull(next) != next {
            let common =
                self.common_type(self.graph.nonnull(previous), self.graph.nonnull(next))?;
            Some(self.nullable(common))
        } else if matches!(
            (&self.graph.types[previous.0], &self.graph.types[next.0]),
            (Type::Scalar(_, ValueKind::Length), Type::Auto)
                | (Type::Auto, Type::Scalar(_, ValueKind::Length))
        ) {
            Some(self.intern(Type::Size))
        } else {
            None
        }
    }

    fn check_name(
        &mut self,
        span: SourceSpan,
        expr: &SyntaxNode,
        expected: Option<TypeId>,
        scope: &Locals,
    ) -> Parsed<Option<TypeId>> {
        let syntax = need(child(expr, K::Name), span, "missing expression name")?;
        let name = tokens(&syntax)
            .map(|token| token.text().to_owned())
            .collect::<String>();
        let explicit = child(&syntax, K::Turbofish);
        let call = expr.kind() == K::CallExpr;
        if !call && let Some(&ty) = scope.get(name.as_str()) {
            span.ensure(
                explicit.is_none(),
                "type arguments require a generic declaration",
            )?;
            return Ok(Some(ty));
        }
        self.check_context_reference(span, &name)?;
        if call
            && let Some(symbol) = self.generic(span.file_id, &name, crate::asset::SymbolKind::Value)
            && self.generics[symbol].node.tag == "@fn"
        {
            return self
                .check_generic_function(span, expr, symbol, explicit.as_ref(), expected, scope)
                .map(Some);
        }
        if let Some(signature) = self.pure(span.file_id, &name).cloned()
            && signature.function == call
        {
            span.ensure(
                explicit.is_none(),
                "type arguments require a generic function",
            )?;
            let args: Vec<_> = expressions(expr).collect();
            span.ensure(
                expr.children().all(|arg| arg.kind() != K::RecordField)
                    && args.len() == signature.params.len(),
                "pure function expects its declared positional arguments",
            )?;
            for (arg, (_, ty)) in args.iter().zip(signature.params) {
                let actual = self.check_expr(span, arg, Some(ty), scope)?;
                span.ensure(
                    actual.is_some(),
                    "cannot determine pure function argument type",
                )?;
            }
            return Ok(signature.result);
        }
        span.ensure(
            !call || name != "variant",
            "variant is not a source intrinsic",
        )?;
        if !call
            && let Some(expected) = expected
            && matches!(
                self.graph.types[self.graph.nonnull(expected).0],
                Type::Action(_)
            )
        {
            let action = self
                .action_aliases
                .get(&(span.file_id, name.as_str().into()));
            self.check_action_value(span, expected, action.map_or(&name, SmolStr::as_str))?;
        }
        let constructor = if let Some((qualifier, case)) = name.rsplit_once("::") {
            let ty = if let Some(symbol) = self.generic_type(span.file_id, qualifier) {
                let key = if let Some(explicit) = &explicit {
                    self.explicit_instance(span, symbol, explicit)?
                } else {
                    self.infer_enum_instance(span, expr, symbol, case, expected, scope)?
                };
                Some(self.instance_type(span, key)?)
            } else if qualifier == "Consensus" {
                span.ensure(
                    explicit.is_none(),
                    "Consensus case type comes from its annotation",
                )?;
                expected
                    .map(|ty| self.graph.nonnull(ty))
                    .filter(|&ty| matches!(self.graph.types[ty.0], Type::Consensus(_)))
            } else {
                span.ensure(explicit.is_none(), "type arguments require a generic enum")?;
                self.resolve_value_type(span, qualifier)?
            };
            ty.filter(|&ty| self.graph.has_cases(ty))
                .map(|ty| (ty, case))
        } else if !call || children(expr, K::Name).count() == 1 {
            expected
                .filter(|&ty| self.graph.case(ty, &name).is_some())
                .map(|ty| (self.graph.nonnull(ty), name.as_str()))
        } else {
            None
        };
        span.ensure(
            explicit.is_none() || constructor.is_some() && name.contains("::"),
            "type arguments require a generic function or qualified enum case",
        )?;
        if let Some((ty, case)) = constructor {
            let payload = self
                .graph
                .case(ty, case)
                .ok_or_else(|| invalid(span, format!("unknown enum case `{name}`")))?;
            let named = payload.and_then(|id| match &self.graph.types[id.0] {
                Type::PayloadFields(fields) => Some(fields.clone()),
                _ => None,
            });
            if let Some(fields) = &named {
                span.ensure(
                    call && expressions(expr).next().is_none(),
                    "named enum payload requires named arguments",
                )?;
                let mut seen = FxHashSet::default();
                for arg in children(expr, K::RecordField) {
                    let name = need(tokens(&arg).next(), span, "missing payload field")?;
                    span.ensure(
                        seen.insert(SmolStr::new(name.text())),
                        "duplicate payload argument",
                    )?;
                    let expected = need(
                        fields
                            .iter()
                            .find_map(|(field, ty)| (field == name.text()).then_some(*ty)),
                        span,
                        "unknown payload field",
                    )?;
                    self.check_expr(
                        span,
                        &need(expressions(&arg).next(), span, "missing payload argument")?,
                        Some(expected),
                        scope,
                    )?;
                }
                span.ensure(seen.len() == fields.len(), "missing named payload argument")?;
            } else if let Some(payload) = payload {
                let mut args = expressions(expr);
                let value = need(
                    args.next(),
                    span,
                    "enum case payload does not match its declaration",
                )?;
                span.ensure(
                    call && args.next().is_none() && child(expr, K::RecordField).is_none(),
                    "enum case requires one positional payload",
                )?;
                let ty_of_value = self.check_expr(span, &value, Some(payload), scope)?;
                if case == "Same" && matches!(self.graph.types[ty.0], Type::Consensus(_)) {
                    span.ensure(
                        ty_of_value.is_none_or(|actual| {
                            self.graph.nonnull(actual) == actual
                                && !matches!(
                                    self.graph.types[actual.0],
                                    Type::Scalar(_, ValueKind::Null)
                                )
                        }),
                        "Consensus::Same requires a non-null payload",
                    )?;
                }
            } else {
                span.ensure(!call, "unit enum case has no payload")?;
            }
            self.graph
                .constructors
                .insert((span, expr.range()), (case.into(), named.is_some()));
            return Ok(Some(ty));
        }
        if !call
            && let Some(action) = self
                .action_aliases
                .get(&(span.file_id, name.as_str().into()))
        {
            self.graph
                .action_values
                .insert((span, expr.range()), action.clone());
            return Ok(expected
                .filter(|ty| matches!(self.graph.types[self.graph.nonnull(*ty).0], Type::Action(_)))
                .or_else(|| self.scalar_type("String")));
        }
        if call && name == "rich_spans" {
            let args = expr
                .children()
                .filter(|arg| arg.kind() != K::Name)
                .collect::<Vec<_>>();
            let [spans] = args.as_slice() else {
                return Err(invalid(
                    span,
                    "rich_spans expects one list of spans and inline objects",
                ));
            };
            let inline = self.intern(Type::Scalar("@inline".into(), ValueKind::Object));
            let list = self.intern(Type::List(inline));
            self.check_expr(span, spans, Some(list), scope)?;
            return Ok(Some(
                self.intern(Type::Scalar("RichText".into(), ValueKind::Str)),
            ));
        }
        let typed_intrinsic =
            call && crate::expr::requires_concrete_intrinsic_args(&name, expressions(expr).count());
        for arg in expr.children().filter(|arg| arg.kind() != K::Name) {
            if arg.kind() == K::RecordField {
                if let Some(value) = expressions(&arg).next() {
                    self.check_expr(span, &value, None, scope)?;
                }
            } else {
                let ty = self.check_expr(span, &arg, None, scope)?;
                if call && let Some(ty) = ty {
                    if typed_intrinsic && self.graph.opaque(ty) {
                        return Err(invalid(
                            span,
                            format!("intrinsic `{name}` cannot consume an opaque type parameter"),
                        ));
                    }
                    if name == "len" {
                        span.ensure(
                            self.graph.expr_type(ty).is_none_or(|ty| {
                                matches!(
                                    ty.kind,
                                    ValueKind::Str
                                        | ValueKind::List
                                        | ValueKind::Object
                                        | ValueKind::Null
                                        | ValueKind::Vec2
                                        | ValueKind::Vec3
                                        | ValueKind::Vec4
                                )
                            }),
                            "len requires a string, list, map or vector",
                        )?;
                    }
                }
            }
        }
        if call && name == "minmax" {
            let mut bounds = expressions(expr);
            for flex in [false, true] {
                let bound = need(bounds.next(), span, "minmax requires two bounds")?;
                self.check_track_bound(span, &bound, scope, flex)?;
            }
        }
        let inferred = self.infer_expr(span, expr, scope);
        if inferred.is_none() && !call && expected.is_some_and(|ty| self.graph.has_cases(ty)) {
            return Err(invalid(span, format!("unknown enum case `{name}`")));
        }
        Ok(inferred)
    }

    fn resolve_value_type(&mut self, span: SourceSpan, name: &str) -> Parsed<Option<TypeId>> {
        if name == "Consensus" {
            return Ok(None);
        }
        if let Some(id) = self.nominal(span.file_id, name) {
            return Ok(Some(id));
        }
        let alias = visible_symbol(
            &self.aliases,
            &self.module_scopes,
            span.file_id,
            name,
            crate::asset::SymbolKind::Type,
        )
        .map(|(node, _)| node.clone());
        alias.map(|node| self.resolve_alias(&node)).transpose()
    }

    fn check_list(
        &mut self,
        span: SourceSpan,
        expr: &SyntaxNode,
        expected: Option<TypeId>,
        scope: &Locals,
    ) -> Parsed<Option<TypeId>> {
        let element = expected.and_then(|ty| match self.graph.types[self.graph.nonnull(ty).0] {
            Type::List(item) => Some(item),
            _ => None,
        });
        let has_spread = child(expr, K::ListSpread).is_some();
        let mut common = None;
        for item in expr.children() {
            let found = if item.kind() == K::ListSpread {
                let value = need(
                    expressions(&item).next(),
                    span,
                    "missing list spread operand",
                )?;
                if value.kind() == K::ListExpr && value.children().next().is_none() {
                    continue;
                }
                let ty = need(
                    self.check_expr(span, &value, None, scope)?,
                    span,
                    "list spread requires a typed list",
                )?;
                let Type::List(found) = self.graph.types[ty.0] else {
                    return Err(invalid(span, "list spread requires a non-null list"));
                };
                if let Some(item) = element {
                    span.ensure(
                        self.graph.assignable(found, item),
                        "list spread element type does not unify",
                    )?;
                }
                Some(found)
            } else {
                self.check_expr(span, &item, element.or(common), scope)?
            };
            if has_spread && element.is_none() {
                common = self.join_branch(span, common, found)?;
            }
        }
        if let Some(ty) = expected {
            span.ensure(
                self.graph.accepts_kind(ty, ValueKind::List),
                "list does not match its declared type",
            )?;
        }
        if let Some(item) = element.or(common) {
            Ok(Some(self.intern(Type::List(item))))
        } else if expected
            .is_some_and(|ty| self.graph.types[self.graph.nonnull(ty).0] == Type::Value)
        {
            Ok(expected)
        } else {
            Ok(self.infer_index_base(span, expr, scope))
        }
    }

    fn check_track_bound(
        &mut self,
        span: SourceSpan,
        expr: &SyntaxNode,
        scope: &Locals,
        flex: bool,
    ) -> Parsed<()> {
        let mut expr = expr.clone();
        while expr.kind() == K::ParenExpr {
            let inner = need(expressions(&expr).next(), span, "missing minmax bound")?;
            expr = inner;
        }
        let literal =
            crate::expr::leaf_literal(&expr).map_err(|error| invalid(span, error.to_string()))?;
        let track = self.intern(Type::TrackSize);
        let valid = if let Some(value) = literal {
            crate::expr::valid_track_bound(&value, flex)
        } else {
            self.infer_expr(span, &expr, scope)
                .is_none_or(|ty| self.graph.assignable(ty, track))
        };
        span.ensure(valid, "invalid minmax track bound")
    }

    fn check_record(
        &mut self,
        span: SourceSpan,
        expr: &SyntaxNode,
        expected: Option<TypeId>,
        scope: &Locals,
    ) -> Parsed<Option<TypeId>> {
        let base = expected.map(|ty| self.graph.nonnull(ty));
        if let Some(ty) = base {
            span.ensure(
                !self.graph.has_cases(ty) && !self.graph.opaque(ty),
                "enum value requires a linked case constructor",
            )?;
            span.ensure(
                !matches!(&self.graph.types[ty.0], Type::Scalar(name, _) if matches!(name.as_str(), "@inline" | "@span" | "@prompt" | "RichText")),
                "rich text requires a typed span, prompt or RichText value",
            )?;
        }
        let nominal = base.and_then(|ty| match &self.graph.types[ty.0] {
            Type::Nominal(index) => match &self.graph.nominal[*index].1 {
                Members::Struct(fields) => Some(fields.clone()),
                _ => None,
            },
            Type::PayloadFields(fields) => Some(
                fields
                    .iter()
                    .map(|(name, ty)| (name.clone(), *ty, true))
                    .collect(),
            ),
            _ => None,
        });
        let map_item = base.and_then(|ty| match self.graph.types[ty.0] {
            Type::Map(item) => Some(item),
            _ => None,
        });
        let mut explicit = FxHashSet::default();
        let mut covered = std::collections::BTreeMap::new();
        let mut closed = true;
        for field in children(expr, K::RecordField) {
            if has_token(&field, K::Ellipsis) {
                let value = need(
                    expressions(&field).next(),
                    span,
                    "missing record spread operand",
                )?;
                let ty = need(
                    self.check_expr(span, &value, None, scope)?,
                    span,
                    "record spread requires a typed record",
                )?;
                if let Some(fields) = &nominal {
                    span.ensure(
                        Some(ty) == base,
                        "record spread requires the exact same nominal type",
                    )?;
                    covered.extend(fields.iter().map(|(name, ty, _)| (name.clone(), *ty)));
                } else {
                    match &self.graph.types[ty.0] {
                        Type::Record(fields) => {
                            for (name, ty) in fields {
                                span.ensure(
                                    map_item.is_none_or(|item| self.graph.assignable(*ty, item)),
                                    "record spread field type does not match its declaration",
                                )?;
                                covered.insert(name.clone(), *ty);
                            }
                        }
                        Type::Map(item) => {
                            span.ensure(
                                map_item.is_none_or(|ty| self.graph.assignable(*item, ty)),
                                "record spread field type does not match its declaration",
                            )?;
                            closed = false;
                        }
                        _ => {
                            return Err(invalid(
                                span,
                                "anonymous record spread requires a compatible anonymous record",
                            ));
                        }
                    }
                }
                continue;
            }
            let name: SmolStr = need(tokens(&field).next(), span, "missing record field")?
                .text()
                .into();
            span.ensure(explicit.insert(name.clone()), "duplicate record field")?;
            let ty = if let Some(fields) = &nominal {
                Some(
                    fields
                        .iter()
                        .find_map(|(field, ty, _)| (field == &name).then_some(*ty))
                        .ok_or_else(|| invalid(span, format!("unknown record field `{name}`")))?,
                )
            } else {
                map_item
            };
            let actual = if let Some(value) = expressions(&field).next() {
                self.check_expr(span, &value, ty, scope)?
            } else {
                let actual = scope.get(&name).copied().or_else(|| {
                    self.pure(span.file_id, &name)
                        .filter(|sig| !sig.function)
                        .and_then(|sig| sig.result)
                });
                if actual.is_none() {
                    self.check_context_reference(span, &name)?;
                }
                if let Some((actual, expected)) = actual.zip(ty) {
                    span.ensure(
                        self.graph.assignable(actual, expected),
                        "record shorthand field type does not match its declaration",
                    )?;
                }
                actual
            };
            if let Some(ty) = actual.or(ty) {
                covered.insert(name, ty);
            } else {
                closed = false;
            }
        }
        if let Some(fields) = nominal {
            span.ensure(
                fields
                    .iter()
                    .all(|(name, _, required)| !required || covered.contains_key(name)),
                "missing required record field",
            )?;
            if let Some(ty) = base
                && let Some(defaults) = self.nominal_defaults.get(&ty).cloned()
            {
                let mut missing = Vec::new();
                for field in defaults {
                    if !covered.contains_key(&field.name)
                        && let Some(value) = self.field_default(ty, &field)?
                    {
                        missing.push((field.name, value));
                    }
                }
                if !missing.is_empty() {
                    self.graph
                        .generic_defaults
                        .insert((span, expr.range()), missing);
                }
            }
            Ok(base)
        } else if let Some(ty) = expected {
            span.ensure(
                self.graph.accepts_kind(ty, ValueKind::Object),
                "record does not match its declared type",
            )?;
            Ok(base)
        } else if closed {
            Ok(Some(
                self.intern(Type::Record(covered.into_iter().collect())),
            ))
        } else {
            Ok(Some(
                self.intern(Type::Scalar("Object".into(), ValueKind::Object)),
            ))
        }
    }
}

/// Collects retained handles in a lexical block, including handles under structural branches.
pub(crate) fn block_handles(nodes: &[Node]) -> Vec<(&Node, bool)> {
    fn walk<'a>(nodes: &'a [Node], conditional: bool, result: &mut Vec<(&'a Node, bool)>) {
        for node in nodes {
            if node.text("@handle").is_some() {
                result.push((node, conditional));
            }
            if matches!(
                node.tag.as_str(),
                "if" | "else-if" | "else" | "match" | "match-arm"
            ) {
                walk(&node.children, true, result);
            }
        }
    }
    let mut result = Vec::new();
    walk(nodes, false, &mut result);
    result
}
