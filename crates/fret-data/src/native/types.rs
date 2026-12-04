//! Links native value declarations before the retained compiler consumes their storage kinds.

use rustc_hash::{FxHashMap, FxHashSet};

use super::*;
use crate::{
    ValueKind,
    blueprint::parameter_name,
    expr::{NativeEnumCase, NativeMatchDomain, NativePattern, NativeValueType},
    patch::CustomTagSpec,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TypeId(usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FactId(usize);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Type {
    Scalar(SmolStr, ValueKind),
    Value,
    RowKey,
    List(TypeId),
    Map(TypeId),
    Nullable(TypeId),
    Action(Option<TypeId>),
    Union(Vec<SmolStr>),
    Nominal(usize),
    Consensus(TypeId),
}

#[derive(Clone, Debug)]
enum Members {
    Enum(Vec<(SmolStr, Option<TypeId>)>),
    Struct(Vec<(SmolStr, TypeId, bool)>),
}

#[derive(Debug, Default)]
pub(crate) struct TypeGraph {
    types: Vec<Type>,
    nominal: Vec<(SmolStr, Members)>,
    declarations: FxHashMap<SourceSpan, TypeId>,
    facts: FxHashMap<(u32, SmolStr), (FactId, TypeId)>,
    domains: FxHashMap<(SourceSpan, SmolStr), NativeMatchDomain>,
    patterns: FxHashMap<SourceSpan, NativePattern>,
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

    pub(crate) fn accepts_kind(&self, kind: ValueKind) -> bool {
        self.graph.accepts_kind(self.id, kind)
    }
}

impl TypeGraph {
    pub(crate) fn get(self: &Arc<Self>, span: SourceSpan) -> Option<LinkedType> {
        Some(LinkedType {
            graph: Arc::clone(self),
            id: *self.declarations.get(&span)?,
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

    pub(crate) fn pattern(&self, span: SourceSpan) -> Option<&NativePattern> {
        self.patterns.get(&span)
    }

    pub(crate) fn match_domain(
        &self,
        span: SourceSpan,
        expr: &SyntaxNode,
    ) -> Option<NativeMatchDomain> {
        self.domains.get(&(span, compact(expr).into())).cloned()
    }

    fn domain(&self, id: TypeId) -> Option<NativeMatchDomain> {
        let base = self.nonnull(id);
        let nullable = base != id;
        let cases = |name: &SmolStr, cases: &[(SmolStr, Option<TypeId>)]| NativeMatchDomain::Enum {
            name: name.clone(),
            nullable,
            cases: cases
                .iter()
                .map(|(name, payload)| NativeEnumCase {
                    name: name.clone(),
                    payload: payload.map(|ty| {
                        let (storage, nullable) = self.storage(ty);
                        NativeValueType::new(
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
            Type::Union(values) => NativeMatchDomain::Literals {
                nullable,
                values: values.iter().cloned().map(UiValue::from).collect(),
            },
            Type::Scalar(_, ValueKind::Bool) => NativeMatchDomain::Literals {
                nullable,
                values: vec![true.into(), false.into()],
            },
            Type::Scalar(_, ValueKind::Null) => NativeMatchDomain::Literals {
                nullable,
                values: vec![UiValue::Null],
            },
            _ => return None,
        })
    }

    fn nonnull(&self, id: TypeId) -> TypeId {
        match self.types[id.0] {
            Type::Nullable(inner) => inner,
            _ => id,
        }
    }

    fn same(&self, left: TypeId, other: &Self, right: TypeId) -> bool {
        match (&self.types[left.0], &other.types[right.0]) {
            (Type::List(a), Type::List(b))
            | (Type::Map(a), Type::Map(b))
            | (Type::Nullable(a), Type::Nullable(b))
            | (Type::Consensus(a), Type::Consensus(b))
            | (Type::Action(Some(a)), Type::Action(Some(b))) => self.same(*a, other, *b),
            (Type::Nominal(a), Type::Nominal(b)) => {
                let (left, members) = &self.nominal[*a];
                let (right, other_members) = &other.nominal[*b];
                left == right
                    && match (members, other_members) {
                        (Members::Enum(a), Members::Enum(b)) => {
                            a.len() == b.len()
                                && a.iter().zip(b).all(|((a, ty), (b, other_ty))| {
                                    a == b
                                        && match (ty, other_ty) {
                                            (Some(a), Some(b)) => self.same(*a, other, *b),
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
                                            && self.same(*ty, other, *other_ty)
                                    },
                                )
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
            Type::Union(_) => "string",
            Type::List(_) => "list",
            Type::Map(_) => "object",
            Type::Nominal(index) => match &self.nominal[*index].1 {
                Members::Enum(cases) if cases.iter().all(|(_, payload)| payload.is_none()) => {
                    "string"
                }
                Members::Enum(_) => "any",
                Members::Struct(_) => "object",
            },
            Type::Value | Type::RowKey | Type::Consensus(_) => "any",
            Type::Nullable(_) => unreachable!("nullable type is normalized"),
        };
        (base, id != id_)
    }

    fn case(&self, id: TypeId, name: &str) -> Option<Option<TypeId>> {
        match &self.types[self.nonnull(id).0] {
            Type::Nominal(index) => match &self.nominal[*index].1 {
                Members::Enum(cases) => cases
                    .iter()
                    .find_map(|(case, ty)| (case == name).then_some(*ty)),
                Members::Struct(_) => None,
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
            Type::Action(_) | Type::Union(_) => kind == ValueKind::Str,
            Type::List(_) => kind == ValueKind::List,
            Type::Map(_) => kind == ValueKind::Object,
            Type::Nominal(index) => match &self.nominal[*index].1 {
                Members::Enum(cases) => match kind {
                    ValueKind::Str => cases.iter().any(|(_, payload)| payload.is_none()),
                    ValueKind::Object => cases.iter().any(|(_, payload)| payload.is_some()),
                    _ => false,
                },
                Members::Struct(_) => kind == ValueKind::Object,
            },
            Type::Consensus(_) => matches!(kind, ValueKind::Str | ValueKind::Object),
            Type::Nullable(_) => false,
        }
    }

    fn accepts(&self, id: TypeId, value: &UiValue, depth: usize) -> bool {
        if depth >= 126 || !self.accepts_kind(id, value.into()) {
            return false;
        }
        let next = depth + 1;
        match (&self.types[self.nonnull(id).0], value) {
            (Type::List(item), UiValue::List(values)) => {
                values.iter().all(|value| self.accepts(*item, value, next))
            }
            (Type::Map(item), UiValue::Object(values)) => values
                .iter()
                .all(|(key, value)| key != "$u64" && self.accepts(*item, value, next)),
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
            },
            (Type::Consensus(_), UiValue::Object(values)) => {
                self.accepts_variant(id, values.iter(), values.len(), next)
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
    exported_tokens: FxHashMap<(u32, SmolStr), TypeId>,
}

impl Linker {
    fn intern(&mut self, ty: Type) -> TypeId {
        *self.interned.entry(ty).or_insert_with_key(|ty| {
            let id = TypeId(self.graph.types.len());
            self.graph.types.push(ty.clone());
            id
        })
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
                ("Value", []) => Type::Value,
                ("RowKey", []) => Type::RowKey,
                ("Action", []) => Type::Action(None),
                ("List" | "Map" | "Consensus" | "Action", _) => {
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
                let value = crate::expr::decode_native_string(&token)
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
        "String" | "Filter" | "Role" | "PartName" | "NodeRef" | "RichText" | "Asset" => {
            ValueKind::Str
        }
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
        let ids: Vec<_> = match &graph.nominal[index].1 {
            Members::Enum(cases) => cases.iter().filter_map(|(_, ty)| *ty).collect(),
            Members::Struct(fields) => fields.iter().map(|(_, ty, _)| *ty).collect(),
        };
        for mut id in ids {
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
                    let PropExpr::NativeExpression(text) = &entry.value else {
                        return Err(invalid(entry.span, "slot alias must be a lexical name"));
                    };
                    entry.span.ensure(
                        crate::blueprint::namespace_segment(text),
                        "slot alias must be a lexical name",
                    )?;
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
        visible: crate::asset::native_visibility(source),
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
            "@enum" | "@struct" => nominals.push((
                linker.reserve(node.span, node.name()?, node.exported)?,
                node,
            )),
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
    let descriptors = tags
        .iter()
        .filter_map(CustomTagSpec::authoring_descriptor)
        .flat_map(|tag| tag.types)
        .collect::<Vec<_>>();
    let mut registered = Vec::new();
    for descriptor in &descriptors {
        if registered
            .iter()
            .any(|(existing, _)| *existing == descriptor)
        {
            continue;
        }
        let span = SourceSpan {
            file_id: u32::MAX,
            ..SourceSpan::default()
        };
        registered.push((descriptor, linker.reserve(span, &descriptor.id, true)?));
    }
    for (descriptor, index) in registered {
        let mut fields = Vec::new();
        for field in &descriptor.fields {
            let span = SourceSpan {
                file_id: u32::MAX,
                ..SourceSpan::default()
            };
            let ty = if field.kind == "List" {
                let item = linker.intern(Type::Value);
                linker.intern(Type::List(item))
            } else {
                linker.read(span, &field.kind)?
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
        if declaration.tag == "template" {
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
    for declaration in &mut source.declarations {
        let mut locals = globals
            .get(&declaration.span.file_id)
            .cloned()
            .unwrap_or_default();
        linker.check_node(declaration, &mut locals, &templates, &signatures)?;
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

type Locals = FxHashMap<SmolStr, TypeId>;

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
        &self,
        nodes: &[Node],
        templates: &FxHashMap<(u32, SmolStr), usize>,
        locals: &mut Locals,
    ) -> Parsed<()> {
        for call in nodes.iter().filter(|node| node.tag == "use") {
            let Some(handle) = call.text("@handle") else {
                continue;
            };
            let Some(index) = templates.get(&(call.span.file_id, call.name()?.into())) else {
                continue;
            };
            for (name, ty) in self.output_signatures.get(index).into_iter().flatten() {
                locals.insert(format!("&{handle}.{name}").into(), *ty);
            }
        }
        Ok(())
    }

    fn check_node(
        &mut self,
        node: &mut Node,
        scope: &mut Locals,
        templates: &FxHashMap<(u32, SmolStr), usize>,
        signatures: &FxHashMap<usize, Locals>,
    ) -> Parsed<()> {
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
        let mut entries = node.entries.to_vec();
        let mut position = 0;
        let mut contributed = FxHashSet::default();
        for entry in &mut entries {
            let field = entry.field();
            let expected = if let Some(fact) = field.strip_prefix("@fact:") {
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
            } else if let Some(callee) = callee {
                if entry.name.is_some() && entry.annotation.as_deref() != Some("@native-pack:") {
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
                self.check_entry(entry, expected, scope)?;
            }
            if let PropExpr::NativeExpression(text) = &entry.value {
                let parse = fret_syntax::parse_expr(text);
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
            check_output_cycles(&node.children)?;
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
        if node.tag == "slot" && node.prop("merge-props").is_none() {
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
                let pattern = NativePattern::parse(&pattern, domain.as_ref())
                    .map_err(|error| invalid(authored.span, error.to_string()))?;
                let mut locals = locals.clone();
                if let Some((binder, _)) = pattern.binding()
                    && let Some(id) = ty
                {
                    let mut payload_type = None;
                    for alternative in pattern.alternatives() {
                        if let crate::expr::NativePatternCase::Variant { name, .. } = alternative {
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
                self.check_node(arm, &mut locals, templates, signatures)?;
                patterns.push(pattern.clone());
                self.graph.patterns.insert(arm.span, pattern);
            }
            NativePattern::validate_match(&patterns, domain.as_ref())
                .map_err(|error| invalid(node.span, error))?;
            return Ok(());
        }
        self.output_locals(&node.children, templates, &mut locals)?;
        let mut lets = FxHashSet::default();
        for child in &mut node.children {
            self.check_node(child, &mut locals, templates, signatures)?;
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
        if let PropExpr::NativeExpression(expr) = &entry.value {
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
            K::LiteralExpr | K::PrefixExpr => {
                let value = crate::expr::native_leaf_literal(expr).ok()??;
                self.infer_entry(&literal(span, None, value), scope)
            }
            K::FmtString => Some(self.intern(Type::Scalar("String".into(), ValueKind::Str))),
            K::PostfixField => {
                if let Some(id) = scope.get(compact(expr).as_str()) {
                    return Some(*id);
                }
                let base = self.infer_expr(span, &expressions(expr).next()?, scope)?;
                let field = tokens(expr).find(|token| token.kind() == K::Ident)?;
                match self.graph.types[self.graph.nonnull(base).0] {
                    Type::Nominal(index) => {
                        if let Members::Struct(fields) = &self.graph.nominal[index].1 {
                            fields
                                .iter()
                                .find_map(|(name, ty, _)| (name == field.text()).then_some(*ty))
                        } else {
                            None
                        }
                    }
                    Type::Map(item) => Some(item),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn check_entry(&mut self, entry: &mut Entry, expected: TypeId, scope: &Locals) -> Parsed<()> {
        if let Some(value) = entry.literal() {
            return entry.span.ensure(
                self.graph.accepts(expected, &value, 0),
                "value does not match its declared type",
            );
        }
        if let PropExpr::NativeExpression(text) = &entry.value {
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
                    entry.value = PropExpr::NativeExpression(text.into());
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
        if let Some(value) = crate::expr::native_leaf_literal(expr)
            .map_err(|error| invalid(span, error.to_string()))?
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
            let compatible = actual == expected
                || actual == base
                || matches!(
                    (&self.graph.types[base.0], &self.graph.types[actual.0]),
                    (Type::Value, _)
                        | (
                            Type::RowKey,
                            Type::Scalar(_, ValueKind::I64 | ValueKind::U64 | ValueKind::Str)
                        )
                        | (
                            Type::Scalar(_, ValueKind::F64),
                            Type::Scalar(_, ValueKind::I64)
                        )
                );
            span.ensure(compatible, "expression type does not match its declaration")?;
        }
        match expr.kind() {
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
                        Members::Enum(_) => None,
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

fn check_output_cycles(nodes: &[Node]) -> Parsed<()> {
    fn visit<'a>(
        name: &'a str,
        nodes: &FxHashMap<&'a str, &'a Node>,
        active: &mut FxHashSet<&'a str>,
        done: &mut FxHashSet<&'a str>,
    ) -> Parsed<()> {
        let Some(node) = nodes.get(name) else {
            return Ok(());
        };
        if done.contains(name) {
            return Ok(());
        }
        node.span.ensure(
            active.insert(name) && active.len() < 126,
            "cyclic or excessively deep output dependency",
        )?;
        if let PropExpr::NativeExpression(text) = &node.require_arg(1)?.value {
            let parse = fret_syntax::parse_expr(text);
            for reference in parse
                .root()
                .descendants()
                .filter(|node| node.kind() == K::NameExpr)
            {
                let path = compact(&reference);
                if let Some((&name, _)) = nodes.get_key_value(path.as_str()) {
                    visit(name, nodes, active, done)?;
                }
            }
        }
        active.remove(name);
        done.insert(name);
        Ok(())
    }
    let definitions = nodes
        .iter()
        .filter(|node| matches!(node.tag.as_str(), "out" | "computed"))
        .map(|node| Ok((node.name()?, node)))
        .collect::<Parsed<FxHashMap<_, _>>>()?;
    let mut done = FxHashSet::default();
    for &name in definitions.keys() {
        visit(name, &definitions, &mut FxHashSet::default(), &mut done)?;
    }
    Ok(())
}
