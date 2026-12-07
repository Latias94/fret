//! Links authored value declarations before the retained compiler consumes their storage kinds.

use rustc_hash::{FxHashMap, FxHashSet};

use super::*;
use crate::{
    ValueKind,
    action_wire::MAX_WIRE_DEPTH,
    blueprint::parameter_name,
    expr::{EnumCase, ExprType, MatchDomain, TypedPattern, index_key_error},
    patch::CustomTagSpec,
};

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
    declarations: FxHashMap<SourceSpan, TypeId>,
    event_codecs: FxHashMap<SourceSpan, crate::action_wire::WireCodec>,
    facts: FxHashMap<(u32, SmolStr), (FactId, TypeId)>,
    domains: FxHashMap<(SourceSpan, SmolStr), MatchDomain>,
    patterns: FxHashMap<SourceSpan, TypedPattern>,
    material_layouts: FxHashMap<SmolStr, crate::asset::material::MaterialLayoutDigest>,
    controller_outputs: FxHashMap<(SourceSpan, SmolStr), TypeId>,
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
                _ => {}
            }
        }
        false
    }
}

impl TypeGraph {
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

    pub(crate) fn choreography_domain(&self, span: SourceSpan) -> Option<MatchDomain> {
        self.domain(*self.declarations.get(&span)?)
    }

    pub(crate) fn match_domain(&self, span: SourceSpan, expr: &SyntaxNode) -> Option<MatchDomain> {
        self.domains.get(&(span, compact(expr).into())).cloned()
    }

    fn domain(&self, id: TypeId) -> Option<MatchDomain> {
        let base = self.nonnull(id);
        let nullable = base != id;
        let cases = |name: &SmolStr, cases: &[(SmolStr, Option<TypeId>)]| MatchDomain::Enum {
            name: name.clone(),
            nullable,
            cases: cases
                .iter()
                .map(|(name, payload)| EnumCase {
                    name: name.clone(),
                    payload: payload.map(|ty| {
                        let (storage, nullable) = self.storage(ty);
                        ExprType::new(
                            ValueKind::named(storage).unwrap_or(ValueKind::Object),
                            nullable,
                        )
                    }),
                })
                .collect(),
        };
        Some(match &self.types[base.0] {
            Type::Nominal(index) => {
                let (name, members) = &self.nominal[*index];
                let Members::Enum(variants) = members else {
                    return None;
                };
                cases(name, variants)
            }
            Type::Consensus(item) => cases(
                &"Consensus".into(),
                &[
                    ("Same".into(), Some(*item)),
                    ("SameNull".into(), None),
                    ("Mixed".into(), None),
                    ("Unavailable".into(), self.case(id, "Unavailable")?),
                ],
            ),
            Type::Union(values) => MatchDomain::Literals {
                nullable,
                values: values.iter().cloned().map(UiValue::from).collect(),
            },
            Type::Scalar(_, ValueKind::Bool) => MatchDomain::Literals {
                nullable,
                values: vec![true.into(), false.into()],
            },
            Type::Scalar(_, ValueKind::Null) => MatchDomain::Literals {
                nullable,
                values: vec![UiValue::Null],
            },
            _ => return None,
        })
    }

    pub(crate) fn nonnull(&self, id: TypeId) -> TypeId {
        match self.types[id.0] {
            Type::Nullable(inner) => inner,
            _ => id,
        }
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
        match (&self.types[actual_base.0], &self.types[base.0]) {
            (Type::Scalar(_, ValueKind::Null), _) => expected != base,
            (Type::List(actual), Type::List(expected))
            | (Type::Map(actual), Type::Map(expected)) => self.assignable(*actual, *expected),
            (Type::Scalar(_, ValueKind::I64 | ValueKind::U64 | ValueKind::Str), Type::RowKey) => {
                true
            }
            (Type::Scalar(_, ValueKind::I64), Type::Scalar(_, ValueKind::F64)) => true,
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
            (Type::Nominal(a), Type::Nominal(b)) => {
                let (left, members) = &self.nominal[*a];
                let (right, other_members) = &other.nominal[*b];
                left == right
                    && self.nominal_modules.get(a) == other.nominal_modules.get(b)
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
            Type::Map(_) => "object",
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
            Type::Scalar(_, expected) => {
                *expected == kind || *expected == ValueKind::F64 && kind == ValueKind::I64
            }
            Type::Action(_) | Type::Union(_) | Type::NodeRef => kind == ValueKind::Str,
            Type::List(_) => kind == ValueKind::List,
            Type::Map(_) => kind == ValueKind::Object,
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
            (Type::List(item), UiValue::List(values)) => {
                values.iter().all(|value| self.accepts(*item, value, next))
            }
            (Type::Map(item), UiValue::Object(values)) => values
                .values()
                .all(|value| self.accepts(*item, value, next)),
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
                self.case(id, key)
                    .flatten()
                    .is_some_and(|ty| self.accepts(ty, value, depth))
            })
    }
}

#[derive(Default)]
struct Linker {
    graph: TypeGraph,
    interned: FxHashMap<Type, TypeId>,
    names: FxHashMap<(u32, SmolStr), (TypeId, bool)>,
    visible: Vec<FxHashSet<u32>>,
    namespaces: Vec<SmolStr>,
    output_signatures: FxHashMap<usize, Locals>,
    event_signatures: FxHashMap<usize, FxHashMap<SmolStr, Option<TypeId>>>,
    action_signatures: FxHashMap<SmolStr, Option<TypeId>>,
    tag_events: FxHashMap<SmolStr, Vec<crate::schema::EventDescriptor>>,
    tag_parts: FxHashMap<SmolStr, Vec<String>>,
    tag_uniforms: FxHashMap<SmolStr, Vec<crate::schema::UniformDescriptor>>,
    tag_arguments: FxHashMap<SmolStr, TagArguments>,
    adapters: FxHashMap<SmolStr, crate::schema::AdapterDescriptor>,
    cells: FxHashMap<TypeId, TypeId>,
    cell_region: Option<TypeId>,
    tag_outputs: FxHashMap<SmolStr, Vec<crate::schema::OutputDescriptor>>,
    exported_tokens: FxHashMap<(u32, SmolStr), TypeId>,
}

impl Linker {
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
            || matches!(self.graph.types[id.0], Type::Scalar(_, ValueKind::Null))
        {
            id
        } else {
            self.intern(Type::Nullable(id))
        }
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
        Ok(index)
    }

    fn nominal(&self, file: u32, name: &str) -> Option<TypeId> {
        if let Some((id, _)) = self.names.get(&(file, name.into())) {
            return Some(*id);
        }
        let scope = self
            .namespaces
            .get(file as usize)
            .map_or("", SmolStr::as_str);
        let resolve = |file, namespace: &str| {
            let relative = if scope == namespace {
                ""
            } else if scope.is_empty() {
                namespace
            } else {
                namespace.strip_prefix(scope)?.strip_prefix("::")?
            };
            let name = if relative.is_empty() {
                name
            } else {
                name.strip_prefix(relative)?.strip_prefix("::")?
            };
            self.names
                .get(&(file, name.into()))
                .filter(|(_, exported)| *exported)
                .map(|(id, _)| *id)
        };
        let mut found = self
            .visible
            .get(file as usize)
            .into_iter()
            .flatten()
            .filter_map(|&index| resolve(index, &self.namespaces[index as usize]));
        let first = found.next();
        if found.next().is_some() {
            None
        } else {
            first.or_else(|| self.names.get(&(u32::MAX, name.into())).map(|(id, _)| *id))
        }
    }

    fn read(&mut self, scope: SourceSpan, source: &str) -> Parsed<TypeId> {
        let parse = fret_syntax::parse_type(source);
        if let Some(diagnostic) = parse.diagnostics().first() {
            return Err(invalid(scope, diagnostic.message.clone()));
        }
        self.read_syntax(
            scope,
            &need(
                child(&parse.root(), K::TypeExpr),
                scope,
                "missing declared type",
            )?,
        )
    }

    fn read_syntax(&mut self, scope: SourceSpan, syntax: &SyntaxNode) -> Parsed<TypeId> {
        let ty = if let Some(name) = child(syntax, K::Name) {
            let name = compact(&name);
            let args = children(syntax, K::TypeExpr).collect::<Vec<_>>();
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
                ("NodeRef", []) => Type::NodeRef,
                ("Action", []) => Type::Action(None),
                ("List" | "Map" | "Consensus" | "Action" | "VirtualCell", _) => {
                    return Err(invalid(
                        scope,
                        format!("invalid type arguments for `{name}`"),
                    ));
                }
                (_, []) => {
                    if let Some(kind) = scalar(&name) {
                        Type::Scalar(name.into(), kind)
                    } else if let Some(id) = self.nominal(scope.file_id, &name) {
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
            self.intern(Type::Nullable(id))
        } else {
            id
        })
    }
}

fn scalar(name: &str) -> Option<ValueKind> {
    Some(match name {
        "Bool" => ValueKind::Bool,
        "Int" | "I64" | "Material" => ValueKind::I64,
        "u64" | "U64" => ValueKind::U64,
        "Number" | "Angle" | "Duration" | "F64" => ValueKind::F64,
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
    link_registered_types(&mut linker, tags)?;
    let mut nodes: Vec<_> = source.declarations.iter().collect();
    while let Some(node) = nodes.pop() {
        nodes.extend(&node.children);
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
    }
    for node in &source.declarations {
        if !matches!(
            node.tag.as_str(),
            "extern" | "state" | "computed" | "action"
        ) {
            continue;
        }
        let Some(entry) = node.prop("@type") else {
            node.span
                .ensure(node.tag == "action", "IR declaration is missing its type")?;
            continue;
        };
        let spelling = entry.require_text("invalid IR type")?;
        let suffix = spelling.strip_suffix('?');
        let name = suffix.unwrap_or(spelling);
        let nullable = suffix.is_some();
        let ty = if name == "RowKey" {
            Type::RowKey
        } else {
            let kind = need(scalar(name), entry.span, "unsupported portable type")?;
            Type::Scalar(name.into(), kind)
        };
        let mut id = linker.intern(ty);
        if nullable {
            id = linker.intern(Type::Nullable(id));
        }
        let (storage, _) = linker.graph.storage(id);
        if node.tag == "extern" {
            node.span.ensure(
                node.arg(1).and_then(Entry::as_str) == Some(storage)
                    && node.prop("@nullable").is_some() == nullable,
                "IR extern metadata does not match its type",
            )?;
        } else if matches!(node.tag.as_str(), "state" | "computed") {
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
        for mut id in member_types(&graph.nominal[index].1) {
            loop {
                match graph.types[id.0] {
                    Type::Nominal(next) => {
                        visit(graph, next, state, depth + 1, span)?;
                        break;
                    }
                    Type::List(item)
                    | Type::Map(item)
                    | Type::Nullable(item)
                    | Type::Consensus(item)
                    | Type::Action(Some(item)) => id = item,
                    _ => break,
                }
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
            linker.graph.nominal_modules.insert(index, package.into());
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
        linker.graph.nominal_modules.insert(index, package.into());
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
            let ty = case
                .payload
                .as_deref()
                .map(|kind| linker.read(span, kind))
                .transpose()?;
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
        if node.tag != "use" && templates.contains_key(&(file, node.tag.clone())) {
            node.span.ensure(
                crate::schema::registered_tag(tags, &node.tag).is_none(),
                "template conflicts with a registered tag",
            )?;
            let mut entries = node.entries.to_vec();
            entries.insert(0, literal(node.span, None, node.tag.clone()));
            node.entries = entries.into();
            node.tag = "use".into();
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

pub(crate) fn link(source: &mut UiBlueprint, tags: &[CustomTagSpec]) -> Parsed<Arc<TypeGraph>> {
    let mut linker = Linker {
        visible: crate::asset::visibility(source),
        namespaces: source
            .dependencies
            .iter()
            .map(|dep| dep.namespace.clone())
            .collect(),
        ..Linker::default()
    };
    let mut templates = FxHashMap::default();
    let mut nominals = Vec::new();
    for (index, node) in source.declarations.iter().enumerate() {
        match node.tag.as_str() {
            "@enum" | "@struct" => {
                let index = linker.reserve(node.span, node.name()?, node.exported)?;
                if let Some(dependency) = source.dependencies.get(node.span.file_id as usize) {
                    linker
                        .graph
                        .nominal_modules
                        .insert(index, dependency.uri.as_str().into());
                }
                let id = linker.intern(Type::Nominal(index));
                linker.graph.declarations.insert(node.span, id);
                nominals.push((index, node));
            }
            "template" => {
                let name = node.name()?;
                let file = node.span.file_id;
                templates.insert((file, SmolStr::new(name)), index);
                if node.exported {
                    for (owner, visible) in linker
                        .visible
                        .iter()
                        .enumerate()
                        .filter(|(_, visible)| visible.contains(&file))
                    {
                        let _ = visible;
                        let definition = source.namespace(file);
                        let scope = source.namespace(owner as u32);
                        let relative = if definition == scope {
                            ""
                        } else if scope.is_empty() {
                            definition
                        } else if let Some(relative) = definition
                            .strip_prefix(scope)
                            .and_then(|rest| rest.strip_prefix("::"))
                        {
                            relative
                        } else {
                            continue;
                        };
                        let alias = if relative.is_empty() {
                            name.into()
                        } else {
                            format!("{relative}::{name}").into()
                        };
                        node.span.ensure(
                            templates.insert((owner as u32, alias), index).is_none(),
                            "ambiguous imported template",
                        )?;
                    }
                }
            }
            _ => {}
        }
    }
    link_registered_types(&mut linker, tags)?;
    for &(index, node) in &nominals {
        let mut names = FxHashSet::default();
        let mut cases = Vec::new();
        let mut fields = Vec::new();
        for member in &node.children {
            let name: SmolStr = member.name()?.into();
            member
                .span
                .ensure(names.insert(name.clone()), "duplicate type member")?;
            let ty = member
                .prop("@type")
                .map(|entry| linker.read(entry.span, entry.as_str().unwrap_or_default()))
                .transpose()?;
            if node.tag == "@enum" {
                cases.push((name, ty));
            } else {
                let ty = need(ty, member.span, "missing struct field type")?;
                fields.push((name, ty, member.prop("default").is_none()));
            }
        }
        linker.graph.nominal[index].1 = if node.tag == "@enum" {
            Members::Enum(cases)
        } else {
            Members::Struct(fields)
        };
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
                &templates,
                tags,
            )?;
        }
        linker.link_declarations(declaration)?;
    }
    for declaration in &source.declarations {
        let tokens = match declaration.tag.as_str() {
            "tokens" => std::slice::from_ref(declaration),
            "theme" if declaration.exported => &declaration.children,
            _ => continue,
        };
        for token in tokens
            .iter()
            .filter(|block| block.tag == "tokens")
            .flat_map(|block| &block.children)
            .filter(|token| token.exported)
        {
            if let Some(&ty) = linker.graph.declarations.get(&token.span) {
                linker
                    .exported_tokens
                    .insert((token.span.file_id, token.tag.clone()), ty);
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
    let mut globals = FxHashMap::<u32, Locals>::default();
    let mut signatures = FxHashMap::default();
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
            globals.entry(file).or_default().insert(name.into(), id);
        }
        if declaration.tag == "action" {
            linker.action_signatures.insert(
                declaration.name()?.into(),
                linker.graph.declarations.get(&declaration.span).copied(),
            );
        }
        if declaration.tag == "template" {
            let mut events = FxHashMap::default();
            for event in declaration
                .children
                .iter()
                .filter(|node| node.tag == "event")
            {
                event.span.ensure(
                    events
                        .insert(
                            event.name()?.into(),
                            linker.graph.declarations.get(&event.span).copied(),
                        )
                        .is_none(),
                    "duplicate template event",
                )?;
            }
            linker.event_signatures.insert(index, events);
            let mut params = Locals::default();
            for child in declaration
                .children
                .iter()
                .filter(|child| child.tag == "param")
            {
                if let Some(&id) = linker.graph.declarations.get(&child.span) {
                    params.insert(child.name()?.into(), id);
                }
            }
            signatures.insert(index, params);
            let mut outputs = Locals::default();
            for output in declaration
                .children
                .iter()
                .filter(|child| child.tag == "out")
            {
                let name = output.name()?;
                if let Some(&ty) = linker.graph.declarations.get(&output.span) {
                    output.span.ensure(
                        outputs.insert(name.into(), ty).is_none(),
                        "duplicate template output",
                    )?;
                }
            }
            linker.output_signatures.insert(index, outputs);
        }
    }
    super::output_cycles::check(&source.declarations, &templates, &linker.tag_outputs)?;
    for (index, declaration) in source.declarations.iter_mut().enumerate() {
        let mut locals = globals
            .get(&declaration.span.file_id)
            .cloned()
            .unwrap_or_default();
        if let Some(events) = linker.event_signatures.get(&index) {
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
        linker.check_node(declaration, &mut locals, &templates, &signatures, None)?;
    }
    Ok(Arc::new(linker.graph))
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

type Locals = FxHashMap<SmolStr, TypeId>;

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
    fn link_declarations(&mut self, node: &mut Node) -> Parsed<()> {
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
        let scope = self
            .namespaces
            .get(file as usize)
            .map_or("", SmolStr::as_str);
        let requested = node.tag.trim_start_matches('$');
        let mut matches = self
            .visible
            .get(file as usize)
            .into_iter()
            .flatten()
            .filter_map(|&file| {
                let namespace = self.namespaces.get(file as usize)?;
                let relative = if scope.is_empty() {
                    namespace.as_str()
                } else {
                    namespace.strip_prefix(scope)?.strip_prefix("::")?
                };
                let key = requested.strip_prefix(relative)?.strip_prefix("::")?;
                self.exported_tokens
                    .get(&(file, format!("${key}").into()))
                    .copied()
            });
        let ty = need(
            matches.next(),
            node.span,
            "unknown or private token override",
        )?;
        node.span
            .ensure(matches.next().is_none(), "ambiguous token override")?;
        Ok(ty)
    }

    fn output_locals(
        &mut self,
        nodes: &[Node],
        templates: &FxHashMap<(u32, SmolStr), usize>,
        locals: &mut Locals,
    ) -> Parsed<()> {
        for (node, conditional) in block_handles(nodes) {
            let handle = node.text("@handle").expect("handle was collected");
            let mut outputs = if node.tag == "use" {
                templates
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
        templates: &FxHashMap<(u32, SmolStr), usize>,
        control: Option<&str>,
    ) -> Parsed<Option<TypeId>> {
        let name = event.name()?;
        if owner.tag == "use" {
            let index = templates.get(&(owner.span.file_id, owner.name()?.into()));
            return Ok(index
                .and_then(|index| self.event_signatures.get(index))
                .and_then(|events| events.get(name))
                .copied()
                .flatten());
        }
        let payload = self
            .descriptor_event(owner, control, name)
            .map(|event| event.payload.clone());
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

    fn check_node(
        &mut self,
        node: &mut Node,
        scope: &mut Locals,
        templates: &FxHashMap<(u32, SmolStr), usize>,
        signatures: &FxHashMap<usize, Locals>,
        control: Option<&str>,
    ) -> Parsed<()> {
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
        let callee = if node.tag == "use" {
            templates
                .get(&(file, node.name()?.into()))
                .and_then(|index| signatures.get(index))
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
        let emit_payload = if node.tag == "emit" {
            let action = node.require_arg(0)?;
            let signature = match &action.value {
                PropExpr::Expression(path) if path.starts_with("self::") => {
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
                node.span.ensure(
                    payload.is_some() == node.prop("arg").is_some(),
                    "event or action payload does not match its signature",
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
            } else if let Some(callee) = callee {
                if entry.name.is_some() && entry.annotation.as_deref() != Some("@args-pack:") {
                    callee.get(parameter_name(field)).copied()
                } else {
                    None
                }
            } else if (entry.name.is_none()
                && position == 1
                && matches!(
                    node.tag.as_str(),
                    "param" | "state" | "computed" | "out" | "let"
                ))
                || (field == "default" && matches!(node.tag.as_str(), "@member" | "consume"))
            {
                declared
            } else {
                None
            };
            if entry.name.is_none() {
                position += 1;
            }
            if let Some(expected) = expected {
                let emit_arg = node.tag == "emit" && field == "arg";
                self.check_entry(entry, expected, scope)
                    .map_err(|mut error| {
                        if emit_arg {
                            error.message = format!(
                                "action payload does not match its signature: {}",
                                error.message
                            );
                        }
                        error
                    })?;
            }
            if let PropExpr::Literal(UiValue::Object(reference)) = &entry.value
                && let Some(name) = reference.get("@node-ref").and_then(UiValue::as_str)
            {
                entry.span.ensure(
                    scope.contains_key(format!("&{name}").as_str()),
                    "unknown lexical NodeRef in focus topology",
                )?;
            }
            if let PropExpr::Expression(text) = &entry.value {
                let parse = fret_syntax::parse_expr(text);
                for field in parse.root().descendants() {
                    match field.kind() {
                        K::PostfixField => {}
                        K::PostfixIndex => {
                            self.check_index(entry.span, &field, scope)?;
                            continue;
                        }
                        K::BinaryExpr | K::PrefixExpr
                            if tokens(&field).any(|token| {
                                matches!(
                                    token.kind(),
                                    K::Plus | K::Minus | K::Star | K::Slash | K::Percent
                                )
                            }) =>
                        {
                            for operand in expressions(&field) {
                                if self
                                    .infer_expr(entry.span, &operand, scope)
                                    .is_some_and(|ty| self.graph.nonnull(ty) != ty)
                                {
                                    return Err(invalid(
                                        entry.span,
                                        "invalid arithmetic operand types",
                                    ));
                                }
                            }
                            continue;
                        }
                        _ => continue,
                    }
                    let reference = compact(&field);
                    entry.span.ensure(
                        !reference.starts_with('&')
                            || scope.contains_key(&*reference)
                            || !scope.contains_key(format!("@conditional:{reference}").as_str()),
                        "conditionally absent output must have a nullable type",
                    )?;
                    if scope.contains_key("@event-handler")
                        && let Some(base) = expressions(&field).next()
                        && let Some(ty) = self.infer_expr(entry.span, &base, scope)
                        && let Type::Nominal(index) = self.graph.types[self.graph.nonnull(ty).0]
                        && let Members::Struct(fields) = &self.graph.nominal[index].1
                        && let Some(name) = tokens(&field).find(|token| token.kind() == K::Ident)
                        && !fields.iter().any(|(field, _, _)| field == name.text())
                    {
                        return Err(invalid(
                            entry.span,
                            format!("unknown record field `{}`", name.text()),
                        ));
                    }
                }
                for scrutinee in parse
                    .root()
                    .descendants()
                    .filter(|node| node.kind() == K::MatchExpr)
                    .filter_map(|node| expressions(&node).next())
                {
                    if let Some(id) = self.infer_expr(entry.span, &scrutinee, scope)
                        && let Some(domain) = self.graph.domain(id)
                    {
                        self.graph
                            .domains
                            .insert((entry.span, compact(&scrutinee).into()), domain);
                    }
                }
            }
        }
        node.entries = entries.into();
        let mut locals = scope.clone();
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
            {
                locals.insert(node.text("item").unwrap_or_default().into(), item);
            }
            if let Some(name) = node.text("@index") {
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
                locals.insert(item.into(), ty);
                if let Some(index) = node.text("@index") {
                    let int = self.intern(Type::Scalar("Int".into(), ValueKind::I64));
                    locals.insert(index.into(), int);
                }
            }
        }
        if node.tag == "slot" {
            for entry in node.entries.iter().filter(|entry| {
                entry.name.is_some() && !entry.field().starts_with('@') && entry.field() != "part"
            }) {
                if let Some(ty) = self.infer_entry(entry, scope) {
                    locals.insert(entry.field().into(), ty);
                }
            }
        }
        if node.tag == "match" {
            let scrutinee = node.require_arg(0)?;
            let ty = self.infer_entry(scrutinee, scope);
            let domain = ty.and_then(|id| self.graph.domain(id));
            let mut patterns = Vec::new();
            for arm in &mut node.children {
                let authored = need(arm.prop("@pattern"), arm.span, "missing match pattern")?;
                let parse = fret_syntax::parse_expr(&format!(
                    "match (null) {{ {} => null }}",
                    authored.as_str().unwrap_or_default()
                ));
                let pattern = need(
                    parse
                        .root()
                        .descendants()
                        .find(|node| node.kind() == K::Pattern),
                    authored.span,
                    "missing match pattern",
                )?;
                let pattern = TypedPattern::parse(&pattern, domain.as_ref())
                    .map_err(|error| invalid(authored.span, error.to_string()))?;
                let mut locals = locals.clone();
                if let Some((binder, _)) = pattern.binding()
                    && let Some(id) = ty
                {
                    let mut payload_type = None;
                    for alternative in pattern.alternatives() {
                        if let crate::expr::PatternCase::Variant { name, .. } = alternative {
                            let payload = self.graph.case(id, name).flatten();
                            arm.span.ensure(
                                payload_type.is_none() || payload_type == payload,
                                "OR payload types must agree",
                            )?;
                            payload_type = payload;
                        }
                    }
                    if let Some(payload) = payload_type {
                        locals.insert(binder.into(), payload);
                    }
                }
                if let Some((name, _)) = pattern.binding() {
                    let mut entries = arm.entries.to_vec();
                    entries.push(literal(arm.span, Some("@pattern-binder"), name));
                    arm.entries = entries.into();
                }
                self.check_node(arm, &mut locals, templates, signatures, child_control)?;
                patterns.push(pattern.clone());
                self.graph.patterns.insert(arm.span, pattern);
            }
            TypedPattern::validate_match(&patterns, domain.as_ref())
                .map_err(|error| invalid(node.span, error))?;
            return Ok(());
        }
        self.output_locals(&node.children, templates, &mut locals)?;
        let mut lets = FxHashSet::default();
        for index in 0..node.children.len() {
            let child = &node.children[index];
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
            if child.tag == "on"
                && let Some(binder) = child.text("@event-binder")
            {
                let ty = need(
                    self.event_type(node, child, templates, control)?,
                    child.span,
                    "event payload binder requires a value-bearing event",
                )?;
                self.graph.declarations.insert(child.span, ty);
                let mut event_locals = locals.clone();
                event_locals.insert(binder.into(), ty);
                event_locals.insert("@event-handler".into(), ty);
                self.check_node(
                    &mut node.children[index],
                    &mut event_locals,
                    templates,
                    signatures,
                    child_control,
                )?;
                continue;
            }
            let child = &mut node.children[index];
            self.check_node(child, &mut locals, templates, signatures, child_control)?;
            if child.tag == "let" {
                let name = child.name()?;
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
                            .and_then(|entry| self.infer_entry(entry, &locals))
                    })
                {
                    locals.insert(name.into(), id);
                    self.graph.declarations.insert(child.span, id);
                }
            }
        }
        Ok(())
    }

    fn infer_entry(&mut self, entry: &Entry, scope: &Locals) -> Option<TypeId> {
        if let PropExpr::Expression(expr) = &entry.value {
            let parse = fret_syntax::parse_expr(expr);
            return expressions(&parse.root())
                .next()
                .and_then(|expr| self.infer_expr(entry.span, &expr, scope));
        }
        let value = entry.literal()?;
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
        match expr.kind() {
            K::NameExpr | K::CallExpr => {
                let name = compact(&child(expr, K::Name)?);
                scope.get(name.as_str()).copied().or_else(|| {
                    let (ty, case) = name.rsplit_once("::")?;
                    let id = self.nominal(span.file_id, ty)?;
                    self.graph.case(id, case).map(|_| id)
                })
            }
            K::ParenExpr => self.infer_expr(span, &expressions(expr).next()?, scope),
            K::TernaryExpr | K::MatchExpr => self.infer_common(span, value_branches(expr), scope),
            K::BinaryExpr if has_token(expr, K::Coalesce) => {
                let mut operands = expressions(expr);
                let left = self.infer_expr(span, &operands.next()?, scope)?;
                let right = self.infer_expr(span, &operands.next()?, scope)?;
                let base = self.graph.nonnull(left);
                (matches!(self.graph.types[base.0], Type::Scalar(_, ValueKind::Null))
                    || base != left && base == self.graph.nonnull(right))
                .then_some(right)
            }
            K::LiteralExpr | K::PrefixExpr => {
                let value = crate::expr::leaf_literal(expr).ok()??;
                self.infer_entry(&literal(span, None, value), scope)
            }
            K::FmtString => Some(self.intern(Type::Scalar("String".into(), ValueKind::Str))),
            K::PostfixField => {
                if let Some(id) = scope.get(compact(expr).as_str()) {
                    return Some(*id);
                }
                let base = self.infer_expr(span, &expressions(expr).next()?, scope)?;
                let field = tokens(expr).find(|token| token.kind() == K::Ident)?;
                let nonnull = self.graph.nonnull(base);
                let ty = match self.graph.types[nonnull.0] {
                    Type::Nominal(index) => {
                        if let Members::Struct(fields) = &self.graph.nominal[index].1 {
                            fields
                                .iter()
                                .find_map(|(name, ty, _)| (name == field.text()).then_some(*ty))
                        } else {
                            None
                        }
                    }
                    Type::Map(item) => return Some(self.nullable(item)),
                    _ => None,
                }?;
                Some(if base == nonnull {
                    ty
                } else {
                    self.nullable(ty)
                })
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

    fn infer_common(
        &mut self,
        span: SourceSpan,
        mut values: impl Iterator<Item = SyntaxNode>,
        scope: &Locals,
    ) -> Option<TypeId> {
        let first = self.infer_expr(span, &values.next()?, scope)?;
        values.try_fold(first, |left, right| {
            let right = self.infer_expr(span, &right, scope)?;
            if left == right {
                Some(left)
            } else if matches!(self.graph.types[left.0], Type::Scalar(_, ValueKind::Null)) {
                Some(self.nullable(right))
            } else if matches!(self.graph.types[right.0], Type::Scalar(_, ValueKind::Null))
                || self.graph.nonnull(left) == self.graph.nonnull(right)
            {
                Some(self.nullable(left))
            } else {
                None
            }
        })
    }

    fn infer_index_base(
        &mut self,
        span: SourceSpan,
        expr: &SyntaxNode,
        scope: &Locals,
    ) -> Option<TypeId> {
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

    fn check_entry(&mut self, entry: &mut Entry, expected: TypeId, scope: &Locals) -> Parsed<()> {
        if let Some(value) = entry.literal() {
            if let Type::Action(Some(payload)) = self.graph.types[self.graph.nonnull(expected).0]
                && let Some(name) = value.as_str()
                && let Some(declared) = self.action_signatures.get(name)
            {
                entry.span.ensure(
                    *declared == Some(payload),
                    "action signature does not match its declared type",
                )?;
            }
            return entry.span.ensure(
                self.graph.accepts(expected, &value, 0),
                "value does not match its declared type",
            );
        }
        if let PropExpr::Expression(text) = &entry.value {
            let parse = fret_syntax::parse_expr(text);
            if let Some(expr) = expressions(&parse.root()).next() {
                let mut edits = Vec::new();
                let value = self.check_expr(entry.span, &expr, expected, scope, &mut edits)?;
                if let Some(value) = value
                    && !matches!(entry.field(), "@type")
                {
                    entry.value = PropExpr::Literal(value);
                } else if !edits.is_empty() {
                    let mut text = text.to_string();
                    edits.sort_unstable_by_key(|(range, _)| std::cmp::Reverse(range.start));
                    for (range, replacement) in edits {
                        text.replace_range(range.start as usize..range.end as usize, &replacement);
                    }
                    entry.value = PropExpr::Expression(text.into());
                }
            }
        }
        Ok(())
    }

    fn check_expr(
        &mut self,
        span: SourceSpan,
        expr: &SyntaxNode,
        expected: TypeId,
        scope: &Locals,
        edits: &mut Vec<(TextRange, String)>,
    ) -> Parsed<Option<UiValue>> {
        let base = self.graph.nonnull(expected);
        if let Some(value) =
            crate::expr::leaf_literal(expr).map_err(|error| invalid(span, error.to_string()))?
        {
            span.ensure(
                self.graph.accepts(expected, &value, 0),
                "value does not match its declared type",
            )?;
            return Ok(Some(value));
        }
        if expr.kind() == K::ParenExpr
            && let Some(inner) = expressions(expr).next()
        {
            return self.check_expr(span, &inner, expected, scope, edits);
        }
        if let Some(actual) = self.infer_expr(span, expr, scope) {
            span.ensure(
                self.graph.assignable(actual, expected),
                "expression type does not match its declaration",
            )?;
        }
        match expr.kind() {
            K::TernaryExpr | K::MatchExpr if self.graph.has_cases(expected) => {
                for result in value_branches(expr) {
                    self.check_expr(span, &result, expected, scope, edits)?;
                }
                Ok(None)
            }
            K::ListExpr => {
                let Type::List(item) = self.graph.types[base.0] else {
                    span.ensure(
                        self.graph.accepts_kind(expected, ValueKind::List),
                        "list does not match its declared type",
                    )?;
                    return Ok(None);
                };
                Ok(self
                    .check_collection(
                        span,
                        expressions(expr).map(|expr| (expr, item)),
                        scope,
                        edits,
                    )?
                    .map(|values| UiValue::List(values.into())))
            }
            K::RecordExpr => {
                let fields = match &self.graph.types[base.0] {
                    Type::Nominal(index) => match &self.graph.nominal[*index].1 {
                        Members::Struct(fields) => Some(fields.clone()),
                        Members::Enum(_) | Members::Tagged(..) => None,
                    },
                    _ => None,
                };
                let map_item = match self.graph.types[base.0] {
                    Type::Map(item) => Some(item),
                    _ => None,
                };
                let mut seen = FxHashSet::default();
                let mut values = Vec::new();
                let mut constant = true;
                for field in children(expr, K::RecordField) {
                    let token = need(tokens(&field).next(), span, "missing record field")?;
                    let name = SmolStr::new(token.text());
                    span.ensure(seen.insert(name.clone()), "duplicate record field")?;
                    let ty = if let Some(fields) = &fields {
                        Some(
                            fields
                                .iter()
                                .find_map(|(key, ty, _)| (key == &name).then_some(*ty))
                                .ok_or_else(|| {
                                    invalid(span, format!("unknown record field `{name}`"))
                                })?,
                        )
                    } else {
                        map_item
                    };
                    let value = if let Some(ty) = ty {
                        self.check_expr(
                            span,
                            &need(
                                expressions(&field).next(),
                                span,
                                "missing record field value",
                            )?,
                            ty,
                            scope,
                            edits,
                        )?
                    } else {
                        None
                    };
                    if let Some(value) = value {
                        values.push((name, value));
                    } else {
                        constant = false;
                    }
                }
                if let Some(fields) = fields {
                    span.ensure(
                        fields
                            .iter()
                            .all(|(name, _, required)| !required || seen.contains(name)),
                        "missing required record field",
                    )?;
                }
                Ok(constant.then(|| {
                    UiValue::Object(
                        values
                            .into_iter()
                            .collect::<std::collections::BTreeMap<_, _>>()
                            .into(),
                    )
                }))
            }
            K::NameExpr | K::CallExpr if self.graph.has_cases(expected) => {
                let name = compact(&need(child(expr, K::Name), span, "missing enum case")?);
                if scope.contains_key(name.as_str()) {
                    return Ok(None);
                }
                let case = if let Some((qualifier, case)) = name.rsplit_once("::") {
                    let valid = self.nominal(span.file_id, qualifier) == Some(base)
                        || qualifier == "Consensus"
                            && matches!(self.graph.types[base.0], Type::Consensus(_));
                    span.ensure(valid, "enum constructor belongs to a different type")?;
                    case
                } else {
                    &name
                };
                let payload = self
                    .graph
                    .case(expected, case)
                    .ok_or_else(|| invalid(span, format!("unknown enum case `{name}`")))?;
                let args = expressions(expr).collect::<Vec<_>>();
                match (payload, args.as_slice(), expr.kind()) {
                    (None, [], K::NameExpr) => {
                        let mut quoted = String::new();
                        crate::schema::canonical_json::quote(case, &mut quoted);
                        edits.push((expr.range(), quoted));
                        Ok(Some(UiValue::from(case)))
                    }
                    (Some(ty), [value], K::CallExpr) => {
                        let payload = self.check_expr(span, value, ty, scope, edits)?;
                        span.ensure(
                            case != "Same"
                                || !matches!(self.graph.types[base.0], Type::Consensus(_))
                                || payload != Some(UiValue::Null),
                            "Consensus::Same requires a non-null payload",
                        )?;
                        if let Some(payload) = payload {
                            Ok(Some(UiValue::Object(
                                std::collections::BTreeMap::from([(case.into(), payload)]).into(),
                            )))
                        } else {
                            let (range, value) = (expr.range(), value.range());
                            edits.push((
                                TextRange::new(range.start, value.start),
                                format!("variant(\"{case}\", "),
                            ));
                            Ok(None)
                        }
                    }
                    _ => Err(invalid(
                        span,
                        "enum case payload does not match its declaration",
                    )),
                }
            }
            _ => Ok(None),
        }
    }

    fn check_collection(
        &mut self,
        span: SourceSpan,
        expressions: impl Iterator<Item = (SyntaxNode, TypeId)>,
        scope: &Locals,
        edits: &mut Vec<(TextRange, String)>,
    ) -> Parsed<Option<Vec<UiValue>>> {
        let mut values = Vec::new();
        let mut constant = true;
        for (expr, item) in expressions {
            if let Some(value) = self.check_expr(span, &expr, item, scope, edits)? {
                values.push(value);
            } else {
                constant = false;
            }
        }
        Ok(constant.then_some(values))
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
