//! Semantic names and the ABI's exact, bundle-local type graph.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

use fret_loader::*;
use fret_syntax::{
    SyntaxKind as K, SyntaxNode,
    ast::{self, AstNode},
};

use crate::{Blake3Hasher, linker::LinkedProgram};

use super::{Taint, key, name};

pub(crate) type Ty = u16;
pub(crate) type Substitution = BTreeMap<String, Ty>;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum TypeKey {
    Decl(usize, u32, Vec<Ty>),
    Anonymous(u8, Vec<(String, Ty)>),
    Adapter(Ty),
    SchemaParameter(usize, u32, String),
}

#[derive(Debug, Clone)]
pub(crate) struct Nominal {
    pub(crate) kind: NominalTypeKind,
    pub(crate) name: String,
    pub(crate) origin: Option<(usize, u32)>,
    pub(crate) members: Vec<(String, Ty)>,
    pub(crate) units: BTreeSet<u16>,
    pub(crate) adapter: bool,
    arguments: Vec<Ty>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum TypeError {
    Unknown,
    NestedSecret,
    Cycle,
    Capacity,
}

impl TypeError {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Unknown => "E201",
            Self::NestedSecret => "E506",
            Self::Cycle => "E216",
            Self::Capacity => "W603",
        }
    }
}

pub(crate) fn base(ty: Ty) -> Ty {
    ty & !NULLABLE_TYPE_BIT
}

pub(crate) fn optional(ty: Ty) -> bool {
    ty & NULLABLE_TYPE_BIT != 0
}

pub(crate) const fn nullable(ty: Ty) -> Ty {
    ty | NULLABLE_TYPE_BIT
}

const BUILTIN_TYPES: &[(&str, Ty)] = &[
    ("Bool", TY_BOOL_ID),
    ("Int", TY_INT_ID),
    ("u64", TY_U64_ID),
    ("Number", TY_NUMBER_ID),
    ("Ratio", TY_RATIO_ID),
    ("RatioScale", TY_RATIO_SCALE_ID),
    ("Length", TY_LENGTH_ID),
    ("Angle", TY_ANGLE_ID),
    ("Duration", TY_DURATION_ID),
    ("Color", TY_COLOR_ID),
    ("Gradient", TY_GRADIENT_ID),
    ("String", TY_STRING_ID),
    ("RichSpan", TY_RICH_SPAN_ID),
    ("RichText", TY_RICH_TEXT_ID),
    ("Size", TY_SIZE_SPEC_ID),
    ("TrackSize", TY_TRACK_SIZE_ID),
];

pub(crate) fn builtin(n: &str) -> Option<Ty> {
    if n == "NonPercentLength" {
        return Some(TY_LENGTH_ID);
    }
    BUILTIN_TYPES
        .iter()
        .find_map(|&(name, ty)| (name == n).then_some(ty))
}

#[derive(Debug)]
enum Constructor {
    Tuple,
    List,
    Secret,
    Adapter,
    Nominal(usize, u32),
}

/// The portion of a parameter type that can constrain a type argument.
#[derive(Debug)]
pub(super) struct InferencePattern(Rc<Pattern>);

#[derive(Debug)]
enum Pattern {
    Fixed,
    Parameter(String),
    Nullable(Rc<Pattern>),
    Apply(Constructor, Vec<Rc<Pattern>>),
}

impl InferencePattern {
    pub(super) fn new(
        program: &LinkedProgram,
        module: usize,
        node: &ast::TypeExpr,
        parameters: &[String],
        bound: &Substitution,
    ) -> Option<Self> {
        let variables = parameters
            .iter()
            .filter(|key| !bound.contains_key(*key))
            .map(|key| (key.clone(), Rc::new(Pattern::Parameter(key.clone()))))
            .collect::<BTreeMap<_, _>>();
        if variables.is_empty() {
            return None;
        }
        let pattern = Pattern::parse(program, module, node, &variables, 0)?;
        (!matches!(pattern.as_ref(), Pattern::Fixed)).then_some(Self(pattern))
    }

    pub(super) fn infer(&self, types: &Types, value: Ty, bound: &mut Substitution) {
        self.0.infer(types, value, bound);
    }
}

impl Pattern {
    fn parse(
        program: &LinkedProgram,
        module: usize,
        node: &ast::TypeExpr,
        variables: &BTreeMap<String, Rc<Self>>,
        depth: usize,
    ) -> Option<Rc<Self>> {
        if depth >= 128 {
            return None;
        }
        let parse =
            |child: ast::TypeExpr| Self::parse(program, module, &child, variables, depth + 1);
        let inner = if let Some(tuple) = node.tuple() {
            Self::apply(
                Constructor::Tuple,
                tuple.elements().map(parse).collect::<Option<_>>()?,
            )
        } else if let Some(group) = node.grouping() {
            parse(group.inner()?)?
        } else {
            let name = node.name().map(|n| name(&n))?;
            let arguments = if let Some(args) = node.arguments() {
                args.types().map(parse).collect::<Option<Vec<_>>>()?
            } else {
                Vec::new()
            };
            if arguments.is_empty() {
                variables
                    .get(&name)
                    .cloned()
                    .unwrap_or_else(|| Rc::new(Self::Fixed))
            } else if arguments
                .iter()
                .all(|arg| matches!(arg.as_ref(), Self::Fixed))
            {
                Rc::new(Self::Fixed)
            } else {
                let constructor = match name.as_str() {
                    "List" => Constructor::List,
                    "Secret" => Constructor::Secret,
                    "VirtualAdapter" => Constructor::Adapter,
                    _ => {
                        let symbol = program.resolve(module, &name)?;
                        if let Some(alias) = ast::TypeAlias::cast(symbol.node.clone()) {
                            let params = alias.type_params()?;
                            if params.names().count() != arguments.len() {
                                return None;
                            }
                            let variables = params
                                .names()
                                .map(|key| key.text().to_owned())
                                .zip(arguments)
                                .collect();
                            let derived = Self::parse(
                                program,
                                symbol.module,
                                &alias.type_expr()?,
                                &variables,
                                depth + 1,
                            )?;
                            return Some(Self::with_nullability(derived, node.is_nullable()));
                        }
                        Constructor::Nominal(symbol.module, symbol.node.range().start)
                    }
                };
                Self::apply(constructor, arguments)
            }
        };
        Some(Self::with_nullability(inner, node.is_nullable()))
    }

    fn apply(constructor: Constructor, arguments: Vec<Rc<Self>>) -> Rc<Self> {
        if arguments
            .iter()
            .all(|arg| matches!(arg.as_ref(), Self::Fixed))
        {
            Rc::new(Self::Fixed)
        } else {
            Rc::new(Self::Apply(constructor, arguments))
        }
    }

    fn with_nullability(pattern: Rc<Self>, is_nullable: bool) -> Rc<Self> {
        if is_nullable && !matches!(pattern.as_ref(), Self::Fixed | Self::Nullable(_)) {
            Rc::new(Self::Nullable(pattern))
        } else {
            pattern
        }
    }

    fn infer(&self, types: &Types, value: Ty, bound: &mut Substitution) {
        if value == TY_NULL_LITERAL {
            return;
        }
        match self {
            Self::Fixed => {}
            Self::Parameter(key) => {
                bound.entry(key.clone()).or_insert(value);
            }
            Self::Nullable(pattern) => pattern.infer(types, base(value), bound),
            Self::Apply(constructor, args) => match constructor {
                Constructor::Tuple => {
                    if let Some(ty) = types.get(value).filter(|ty| {
                        ty.kind == NominalTypeKind::Tuple && ty.members.len() == args.len()
                    }) {
                        for (pattern, (_, field)) in args.iter().zip(&ty.members) {
                            pattern.infer(types, *field, bound);
                        }
                    }
                }
                Constructor::Nominal(module, offset) => {
                    if let Some(ty) = types.get(value).filter(|ty| {
                        ty.origin == Some((*module, *offset)) && ty.arguments.len() == args.len()
                    }) {
                        for (pattern, &arg) in args.iter().zip(&ty.arguments) {
                            pattern.infer(types, arg, bound);
                        }
                    }
                }
                Constructor::List | Constructor::Adapter => {
                    if let Some(ty) = types.get(value)
                        && (matches!(constructor, Constructor::List)
                            && ty.kind == NominalTypeKind::List
                            || matches!(constructor, Constructor::Adapter) && ty.adapter)
                        && let Some(elem) = types.list_elem(value)
                        && let [pattern] = args.as_slice()
                    {
                        pattern.infer(types, elem, bound);
                    }
                }
                Constructor::Secret => {
                    if let [pattern] = args.as_slice() {
                        let inner = types.secret_inner(value).map_or(value, |inner| {
                            if optional(value) {
                                nullable(inner)
                            } else {
                                inner
                            }
                        });
                        pattern.infer(types, inner, bound);
                    }
                }
            },
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Types {
    entries: Vec<Nominal>,
    interned: BTreeMap<TypeKey, Ty>,
    aliases: BTreeMap<TypeKey, Ty>,
    active: BTreeSet<(usize, u32)>,
}

impl Types {
    pub(super) fn type_label(&self, ty: Ty) -> String {
        let mut label = String::new();
        self.write_type_label(ty, &mut label, 0);
        label
    }

    fn write_type_label(&self, ty: Ty, label: &mut String, depth: usize) {
        // Bound the display expansion of shared structural types.
        if depth >= 128 || label.len() >= 4096 {
            label.push_str("...");
            return;
        }
        if ty == TY_NULL_LITERAL {
            label.push_str("null");
            return;
        }
        let atom = match base(ty) {
            TY_ASSET_ICON_ID => Some("AssetRef<Icon>"),
            TY_ASSET_IMAGE_ID => Some("AssetRef<Image>"),
            TY_ASSET_CUE_ID => Some("AssetRef<Cue>"),
            TY_ASSET_FONT_ID => Some("AssetRef<Font>"),
            TY_ASSET_CURSOR_ID => Some("AssetRef<Cursor>"),
            ty => BUILTIN_TYPES
                .iter()
                .find_map(|&(name, id)| (id == ty).then_some(name)),
        };
        if let Some(atom) = atom {
            label.push_str(atom);
        } else if let Some(nominal) = self.get(ty).filter(|nominal| nominal.adapter) {
            label.push_str(&nominal.name);
            if let Some(element) = self.list_elem(ty) {
                label.push('<');
                self.write_type_label(element, label, depth + 1);
                label.push('>');
            }
        } else if let Some(nominal) = self.get(ty) {
            let (prefix, suffix) = match nominal.kind {
                NominalTypeKind::List => ("List<", ">"),
                NominalTypeKind::SecretWrap => ("Secret<", ">"),
                NominalTypeKind::Tuple => ("(", ")"),
                _ if nominal.name.is_empty() => ("{", "}"),
                _ => {
                    label.push_str(&nominal.name);
                    if optional(ty) && nominal.arguments.is_empty() {
                        label.push('?');
                    }
                    if nominal.arguments.is_empty() {
                        return;
                    }
                    ("<", ">")
                }
            };
            label.push_str(prefix);
            let fields = nominal.arguments.iter().map(|&ty| ("", ty)).chain(
                nominal
                    .members
                    .iter()
                    .filter(|_| nominal.name.is_empty())
                    .map(|(name, ty)| (if prefix == "{" { name.as_str() } else { "" }, *ty)),
            );
            for (i, (name, ty)) in fields.enumerate() {
                if i > 0 {
                    label.push_str(", ");
                }
                if label.len() >= 4096 {
                    label.push_str("...");
                    break;
                }
                if !name.is_empty() {
                    label.push_str(name);
                    label.push_str(": ");
                }
                self.write_type_label(ty, label, depth + 1);
            }
            label.push_str(suffix);
        }
        if optional(ty) {
            label.push('?');
        }
    }

    pub(crate) fn get(&self, ty: Ty) -> Option<&Nominal> {
        self.entries
            .get(usize::from(base(ty).checked_sub(FIRST_NOMINAL_TYPE_ID)?))
    }

    pub(crate) fn host_types(
        &self,
        encoded: &EncodedTypes,
        actions: &BTreeMap<String, Ty>,
    ) -> Result<crate::HostTypes, LoadError> {
        let id = |ty| encoded.id(ty).ok_or(LoadError::InvalidHeaderOrDigest);
        let mut result = crate::HostTypes::default();
        for (&local, entry) in encoded.ids.iter().zip(&self.entries) {
            let members = entry.members.iter().enumerate().map(|(index, (name, ty))| {
                let unit = u16::try_from(index).is_ok_and(|index| entry.units.contains(&index));
                Ok((name.clone(), if unit { None } else { Some(id(*ty)?) }))
            });
            result.nominal.insert(
                local,
                crate::HostType {
                    kind: entry.kind,
                    name: entry.name.clone(),
                    members: members.collect::<Result<_, LoadError>>()?,
                },
            );
        }
        for (name, &ty) in actions {
            result.actions.insert(name.clone(), id(ty)?);
        }
        Ok(result)
    }

    fn intern(&mut self, key: TypeKey, nominal: Nominal) -> Result<Ty, TypeError> {
        if let Some(id) = self.interned.get(&key) {
            return Ok(*id);
        }
        let id = u16::try_from(self.entries.len())
            .ok()
            .and_then(|i| i.checked_add(FIRST_NOMINAL_TYPE_ID))
            .filter(|id| *id < NULLABLE_TYPE_BIT)
            .ok_or(TypeError::Capacity)?;
        self.entries.push(nominal);
        self.interned.insert(key, id);
        Ok(id)
    }

    pub(super) fn schema_parameter(
        &mut self,
        module: usize,
        start: u32,
        name: &str,
    ) -> Result<Ty, TypeError> {
        self.intern(
            TypeKey::SchemaParameter(module, start, name.to_owned()),
            Nominal {
                kind: NominalTypeKind::Struct,
                name: name.to_owned(),
                origin: None,
                members: Vec::new(),
                units: BTreeSet::new(),
                adapter: false,
                arguments: Vec::new(),
            },
        )
    }

    pub(crate) fn anonymous(
        &mut self,
        kind: NominalTypeKind,
        members: Vec<(String, Ty)>,
    ) -> Result<Ty, TypeError> {
        self.intern(
            TypeKey::Anonymous(kind as u8, members.clone()),
            Nominal {
                kind,
                name: String::new(),
                origin: None,
                members,
                units: BTreeSet::new(),
                adapter: false,
                arguments: Vec::new(),
            },
        )
    }

    pub(crate) fn list(&mut self, elem: Ty) -> Result<Ty, TypeError> {
        self.anonymous(NominalTypeKind::List, vec![(String::new(), elem)])
    }

    pub(crate) fn tuple(&mut self, members: impl IntoIterator<Item = Ty>) -> Result<Ty, TypeError> {
        self.anonymous(
            NominalTypeKind::Tuple,
            members
                .into_iter()
                .enumerate()
                .map(|(i, ty)| (i.to_string(), ty))
                .collect(),
        )
    }

    pub(crate) fn secret(&mut self, inner: Ty) -> Result<Ty, TypeError> {
        if self.secret_inner(inner).is_some() {
            return Err(TypeError::NestedSecret);
        }
        self.anonymous(NominalTypeKind::SecretWrap, vec![(String::new(), inner)])
    }

    pub(crate) fn lift(&mut self, ty: Ty) -> Result<Ty, TypeError> {
        if let Some(inner) = self.secret_inner(ty) {
            if optional(ty) {
                self.secret(nullable(inner))
            } else {
                Ok(ty)
            }
        } else {
            self.secret(ty)
        }
    }

    pub(crate) fn secret_inner(&self, ty: Ty) -> Option<Ty> {
        let nominal = self.get(ty)?;
        (nominal.kind == NominalTypeKind::SecretWrap)
            .then(|| nominal.members.first().map(|pair| pair.1))
            .flatten()
    }

    pub(crate) fn list_elem(&self, ty: Ty) -> Option<Ty> {
        let nominal = self.get(ty)?;
        let first = nominal.members.first()?.1;
        if nominal.adapter {
            self.list_elem(first)
        } else {
            (nominal.kind == NominalTypeKind::List).then_some(first)
        }
    }

    pub(crate) fn field(&self, ty: Ty, member: &str) -> Option<(u16, Ty)> {
        let nominal = self.get(ty)?;
        if nominal.adapter
            || !matches!(
                nominal.kind,
                NominalTypeKind::Struct | NominalTypeKind::Tuple
            )
        {
            return None;
        }
        let (i, (_, ty)) = nominal
            .members
            .iter()
            .enumerate()
            .find(|(_, (n, _))| n == member)?;
        Some((u16::try_from(i).ok()?, *ty))
    }

    pub(crate) fn variant(&self, ty: Ty, variant: &str) -> Option<(u16, Option<Ty>)> {
        let nominal = self.get(ty)?;
        if nominal.kind != NominalTypeKind::Enum {
            return None;
        }
        let (index, (_, ty)) = nominal
            .members
            .iter()
            .enumerate()
            .find(|(_, (n, _))| n == variant)?;
        let index = u16::try_from(index).ok()?;
        Some((index, (!nominal.units.contains(&index)).then_some(*ty)))
    }

    pub(crate) fn taint(&self, ty: Ty) -> Taint {
        if self.secret_inner(ty).is_some() && !optional(ty) {
            return Taint::OuterSecret;
        }
        let mut visited = BTreeSet::new();
        let mut work = vec![ty];
        while let Some(ty) = work.pop() {
            if visited.insert(base(ty))
                && let Some(nominal) = self.get(ty)
            {
                if nominal.kind == NominalTypeKind::SecretWrap {
                    return Taint::ContainsSecret;
                }
                work.extend(nominal.members.iter().map(|pair| pair.1));
            }
        }
        Taint::Public
    }

    pub(crate) fn resolve(
        &mut self,
        program: &LinkedProgram,
        module: usize,
        node: &ast::TypeExpr,
        subst: &Substitution,
    ) -> Result<Ty, TypeError> {
        let ty = if let Some(tuple) = node.tuple() {
            let items = tuple
                .elements()
                .map(|t| self.resolve(program, module, &t, subst))
                .collect::<Result<Vec<_>, _>>()?;
            self.tuple(items)?
        } else if let Some(inner) = node.grouping().and_then(|t| t.inner()) {
            self.resolve(program, module, &inner, subst)?
        } else {
            let name = node.name().map(|n| name(&n)).ok_or(TypeError::Unknown)?;
            let args = node
                .arguments()
                .into_iter()
                .flat_map(|a| a.types().collect::<Vec<_>>())
                .collect::<Vec<_>>();
            if name == "AssetRef" {
                match args.as_slice() {
                    [arg] => match arg.name().map(|n| super::name(&n)).as_deref() {
                        Some("Icon") => TY_ASSET_ICON_ID,
                        Some("Image") => TY_ASSET_IMAGE_ID,
                        Some("Cue") => TY_ASSET_CUE_ID,
                        Some("Font") => TY_ASSET_FONT_ID,
                        Some("Cursor") => TY_ASSET_CURSOR_ID,
                        _ => return Err(TypeError::Unknown),
                    },
                    _ => return Err(TypeError::Unknown),
                }
            } else {
                let args = args
                    .iter()
                    .map(|t| self.resolve(program, module, t, subst))
                    .collect::<Result<Vec<_>, _>>()?;
                self.named(program, module, &name, &args, subst)?
            }
        };
        Ok(if node.is_nullable() { nullable(ty) } else { ty })
    }

    pub(crate) fn named(
        &mut self,
        program: &LinkedProgram,
        module: usize,
        n: &str,
        args: &[Ty],
        subst: &Substitution,
    ) -> Result<Ty, TypeError> {
        match (n, args) {
            ("List", &[ty]) => return self.list(ty),
            ("Secret", &[ty]) => return self.secret(ty),
            ("VirtualAdapter", &[ty]) => {
                let list = self.list(ty)?;
                return self.intern(
                    TypeKey::Adapter(ty),
                    Nominal {
                        kind: NominalTypeKind::Struct,
                        name: n.to_owned(),
                        origin: None,
                        members: vec![(String::new(), list), (String::new(), TY_U64_ID)],
                        units: BTreeSet::new(),
                        adapter: true,
                        arguments: Vec::new(),
                    },
                );
            }
            ("TextStyle", []) => return self.text_style(),
            ("VirtualCell", &[ty]) => return self.virtual_cell(ty),
            (_, []) => {
                if let Some(ty) = subst.get(n).copied().or_else(|| builtin(n)) {
                    return Ok(ty);
                }
            }
            _ => {}
        }
        if let Some(symbol) = program.resolve(module, n) {
            self.declaration(program, symbol.module, &symbol.node, args)
        } else if n == "RowKey" && args.is_empty() {
            Ok(TY_U64_ID)
        } else {
            Err(TypeError::Unknown)
        }
    }

    pub(crate) fn virtual_cell(&mut self, payload: Ty) -> Result<Ty, TypeError> {
        self.anonymous(
            NominalTypeKind::Struct,
            [
                ("col_index", TY_INT_ID),
                ("col_key", TY_U64_ID),
                ("region", TY_STRING_ID),
                ("row_index", TY_INT_ID),
                ("row_key", TY_U64_ID),
                ("value", payload),
            ]
            .into_iter()
            .map(|(name, ty)| (name.to_owned(), ty))
            .collect(),
        )
    }

    pub(crate) fn text_style(&mut self) -> Result<Ty, TypeError> {
        self.anonymous(
            NominalTypeKind::Struct,
            [
                ("font_family", TY_STRING_ID),
                ("font_size", TY_LENGTH_ID),
                ("font_weight", TY_INT_ID),
                ("line_height", TY_RATIO_SCALE_ID),
                ("font_style", TY_U64_ID),
                ("font_numeric", TY_U64_ID),
                ("letter_spacing", TY_LENGTH_ID),
                ("lang", nullable(TY_STRING_ID)),
                ("overflow_wrap", TY_U64_ID),
            ]
            .into_iter()
            .map(|(n, ty)| (n.to_owned(), ty))
            .collect(),
        )
    }

    pub(crate) fn declaration(
        &mut self,
        program: &LinkedProgram,
        module: usize,
        node: &SyntaxNode,
        args: &[Ty],
    ) -> Result<Ty, TypeError> {
        let key = TypeKey::Decl(module, node.range().start, args.to_vec());
        if let Some(ty) = self.interned.get(&key).or_else(|| self.aliases.get(&key)) {
            return Ok(*ty);
        }
        let params = ast::child::<ast::TypeParams>(node);
        let names = params
            .as_ref()
            .map(|p| p.names().map(|t| t.text().to_owned()).collect::<Vec<_>>())
            .unwrap_or_default();
        if names.len() != args.len() {
            return Err(TypeError::Unknown);
        }
        // Exact recursive nominals reserve an id before resolving their fields. A
        // changing specialization must still terminate within the source depth budget.
        let declaration = (module, node.range().start);
        if self.active.len() >= 128 || !self.active.insert(declaration) {
            return Err(TypeError::Cycle);
        }
        let subst = names.into_iter().zip(args.iter().copied()).collect();
        let result = self.define(program, module, node, &key, &subst, args);
        self.active.remove(&declaration);
        result
    }

    fn define(
        &mut self,
        program: &LinkedProgram,
        module: usize,
        node: &SyntaxNode,
        id: &TypeKey,
        subst: &Substitution,
        args: &[Ty],
    ) -> Result<Ty, TypeError> {
        if let Some(alias) = ast::TypeAlias::cast(node.clone()) {
            let t = alias.type_expr().ok_or(TypeError::Unknown)?;
            let ty = self.resolve(program, module, &t, subst)?;
            self.aliases.insert(id.clone(), ty);
            return Ok(ty);
        }
        let kind = match node.kind() {
            K::Struct => NominalTypeKind::Struct,
            K::Enum => NominalTypeKind::Enum,
            _ => return Err(TypeError::Unknown),
        };
        let package = program
            .modules
            .get(module)
            .and_then(|m| program.packages.get(m.package))
            .ok_or(TypeError::Unknown)?;
        let n = ast::child::<ast::Name>(node)
            .map(|n| name(&n))
            .ok_or(TypeError::Unknown)?;
        let ty = self.intern(
            id.clone(),
            Nominal {
                kind,
                name: format!("{}::{n}", package.manifest.name),
                origin: Some((module, node.range().start)),
                members: Vec::new(),
                units: BTreeSet::new(),
                adapter: false,
                arguments: args.to_vec(),
            },
        )?;
        let mut members = Vec::new();
        let mut units = BTreeSet::new();
        if let Some(decl) = ast::Struct::cast(node.clone()) {
            for field in decl.fields() {
                let n = field.key().map(|k| key(&k)).ok_or(TypeError::Unknown)?;
                let t = field.type_expr().ok_or(TypeError::Unknown)?;
                members.push((n, self.resolve(program, module, &t, subst)?));
            }
        } else if let Some(decl) = ast::Enum::cast(node.clone()) {
            for (i, case) in decl.cases().enumerate() {
                let n = case.name().map(|n| name(&n)).ok_or(TypeError::Unknown)?;
                let field = if let Some(payload) = case.payload() {
                    self.payload(program, module, &payload, subst)?
                        .ok_or(TypeError::Unknown)?
                } else {
                    units.insert(u16::try_from(i).map_err(|_| TypeError::Capacity)?);
                    // Unit variants still occupy a table slot. Bool is a public
                    // verifier-valid placeholder, distinguished by the unit bit.
                    TY_BOOL_ID
                };
                members.push((n, field));
            }
        }
        let entry = self
            .entries
            .get_mut(usize::from(ty - FIRST_NOMINAL_TYPE_ID))
            .ok_or(TypeError::Unknown)?;
        entry.members = members;
        entry.units = units;
        Ok(ty)
    }

    pub(crate) fn payload(
        &mut self,
        program: &LinkedProgram,
        module: usize,
        payload: &ast::PayloadDecl,
        subst: &Substitution,
    ) -> Result<Option<Ty>, TypeError> {
        if let Some(t) = payload.positional() {
            return self.resolve(program, module, &t, subst).map(Some);
        }
        let fields = payload
            .fields()
            .map(|field| {
                let n = field.key().map(|k| key(&k)).ok_or(TypeError::Unknown)?;
                let ty = self.resolve(
                    program,
                    module,
                    &field.type_expr().ok_or(TypeError::Unknown)?,
                    subst,
                )?;
                Ok((n, ty))
            })
            .collect::<Result<Vec<_>, TypeError>>()?;
        if fields.is_empty() {
            Ok(None)
        } else {
            self.anonymous(NominalTypeKind::Struct, fields).map(Some)
        }
    }

    /// Hash a canonical type graph. Back edges identify traversal ordinals, so
    /// renumbering the bundle's TypeIds leaves FFI and token hashes intact.
    pub(crate) fn abi_hash(&self, root: Ty) -> u64 {
        let mut hasher = Blake3Hasher::new();
        let mut seen = BTreeMap::<Ty, usize>::new();
        let mut work = vec![root];
        while let Some(ty) = work.pop() {
            hasher.update(&[u8::from(optional(ty))]);
            if let Some(nominal) = self.get(ty) {
                if let Some(index) = seen.get(&base(ty)) {
                    hasher.update(&[0xff]);
                    hasher.update(&(*index as u32).to_le_bytes());
                    continue;
                }
                seen.insert(base(ty), seen.len());
                hasher.update(&[0xfe, nominal.kind as u8]);
                hash_string(&mut hasher, &nominal.name);
                hasher.update(&(nominal.members.len() as u32).to_le_bytes());
                for (i, (name, _)) in nominal.members.iter().enumerate() {
                    hash_string(&mut hasher, name);
                    hasher.update(&[u8::from(
                        u16::try_from(i).is_ok_and(|i| nominal.units.contains(&i)),
                    )]);
                }
                work.extend(nominal.members.iter().rev().map(|pair| pair.1));
            } else {
                hasher.update(&base(ty).to_le_bytes());
            }
        }
        let [a, b, c, d, e, f, g, h, ..] = hasher.finalize();
        u64::from_le_bytes([a, b, c, d, e, f, g, h])
    }

    pub(crate) fn encode(&self, role: BundleRole) -> Result<EncodedTypes, LoadError> {
        let mut parents = vec![Vec::new(); self.entries.len()];
        let mut unboxed_parents = vec![Vec::new(); self.entries.len()];
        let mut pending = vec![0usize; self.entries.len()];
        let mut inherent = vec![TAINT_PUBLIC; self.entries.len()];
        let mut tainted = VecDeque::new();
        for (i, entry) in self.entries.iter().enumerate() {
            if entry.kind == NominalTypeKind::SecretWrap {
                *inherent
                    .get_mut(i)
                    .ok_or(LoadError::InvalidHeaderOrDigest)? = TAINT_OUTER_SECRET;
                tainted.push_back(i);
            }
            for (_, ty) in &entry.members {
                if let Some(child) = base(*ty)
                    .checked_sub(FIRST_NOMINAL_TYPE_ID)
                    .map(usize::from)
                {
                    parents
                        .get_mut(child)
                        .ok_or(LoadError::InvalidHeaderOrDigest)?
                        .push(i);
                    if entry.kind != NominalTypeKind::List {
                        unboxed_parents
                            .get_mut(child)
                            .ok_or(LoadError::InvalidHeaderOrDigest)?
                            .push(i);
                        *pending.get_mut(i).ok_or(LoadError::InvalidHeaderOrDigest)? += 1;
                    }
                }
            }
        }
        while let Some(child) = tainted.pop_front() {
            for &parent in parents.get(child).ok_or(LoadError::InvalidHeaderOrDigest)? {
                let t = inherent
                    .get_mut(parent)
                    .ok_or(LoadError::InvalidHeaderOrDigest)?;
                if *t == TAINT_PUBLIC {
                    *t = TAINT_CONTAINS_SECRET;
                    tainted.push_back(parent);
                }
            }
        }
        let mut ready: VecDeque<_> = pending
            .iter()
            .enumerate()
            .filter_map(|(i, count)| (*count == 0).then_some(i))
            .collect();
        let mut order = Vec::new();
        let mut ids = vec![0; self.entries.len()];
        while let Some(i) = ready.pop_front() {
            let id = u16::try_from(order.len()).map_err(|_| LoadError::QuotaExceededFailClosed)?
                + FIRST_NOMINAL_TYPE_ID;
            *ids.get_mut(i).ok_or(LoadError::InvalidHeaderOrDigest)? = id;
            order.push(i);
            for &parent in unboxed_parents
                .get(i)
                .ok_or(LoadError::InvalidHeaderOrDigest)?
            {
                let count = pending
                    .get_mut(parent)
                    .ok_or(LoadError::InvalidHeaderOrDigest)?;
                *count -= 1;
                if *count == 0 {
                    ready.push_back(parent);
                }
            }
        }
        if order.len() != self.entries.len() {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let mut encoded = EncodedTypes {
            ids,
            headers: Vec::new(),
            children: Vec::new(),
            units: Vec::new(),
            secrets: BTreeMap::new(),
        };
        for i in order {
            let entry = self
                .entries
                .get(i)
                .ok_or(LoadError::InvalidHeaderOrDigest)?;
            let children = entry
                .members
                .iter()
                .map(|pair| encoded.id(pair.1).ok_or(LoadError::InvalidHeaderOrDigest))
                .collect::<Result<Vec<_>, _>>()?;
            if entry.kind == NominalTypeKind::SecretWrap {
                let inner = *children.first().ok_or(LoadError::InvalidHeaderOrDigest)?;
                let outer = *encoded.ids.get(i).ok_or(LoadError::InvalidHeaderOrDigest)?;
                encoded.secrets.insert(inner, outer);
            }
            encoded.headers.push(NominalTypeHeader {
                kind: entry.kind,
                declared_taint: *inherent.get(i).ok_or(LoadError::InvalidHeaderOrDigest)?,
                child_offset: u32::try_from(encoded.children.len())
                    .map_err(|_| LoadError::QuotaExceededFailClosed)?,
                child_count: u16::try_from(children.len())
                    .map_err(|_| LoadError::QuotaExceededFailClosed)?,
            });
            encoded.children.extend(children);
            encoded.units.push(entry.units.clone());
        }
        verify_type_table(&encoded.headers, &encoded.children, role)?;
        Ok(encoded)
    }
}

fn hash_string(hasher: &mut Blake3Hasher, text: &str) {
    hasher.update(&(text.len() as u32).to_le_bytes());
    hasher.update(text.as_bytes());
}

#[derive(Debug)]
pub(crate) struct EncodedTypes {
    ids: Vec<Ty>,
    pub(crate) headers: Vec<NominalTypeHeader>,
    pub(crate) children: Vec<Ty>,
    pub(crate) units: Vec<BTreeSet<u16>>,
    secrets: BTreeMap<Ty, Ty>,
}

impl EncodedTypes {
    pub(crate) fn id(&self, ty: Ty) -> Option<Ty> {
        if ty == TY_NULL_LITERAL || is_valid_builtin_base(base(ty)) {
            return Some(ty);
        }
        Some(
            *self
                .ids
                .get(usize::from(base(ty).checked_sub(FIRST_NOMINAL_TYPE_ID)?))?
                | (ty & NULLABLE_TYPE_BIT),
        )
    }

    fn header(&self, id: Ty) -> Option<&NominalTypeHeader> {
        self.headers
            .get(usize::from(base(id).checked_sub(FIRST_NOMINAL_TYPE_ID)?))
    }

    pub(crate) fn kind(&self, id: Ty) -> Option<NominalTypeKind> {
        Some(self.header(id)?.kind)
    }
    pub(crate) fn inherent(&self, id: Ty) -> Option<u8> {
        Some(self.header(id)?.declared_taint)
    }
    pub(crate) fn taint(&self, id: Ty) -> Option<u8> {
        taint_of_type_id(id, &|id| self.inherent(id))
    }
    pub(crate) fn slot_count(&self, id: Ty) -> Option<u16> {
        Some(self.header(id)?.child_count)
    }

    pub(crate) fn child(&self, id: Ty, slot: u16) -> Option<Ty> {
        let header = self.header(id)?;
        let slot = if header.kind == NominalTypeKind::List {
            0
        } else {
            slot
        };
        if slot >= header.child_count
            || self
                .units
                .get(usize::from(base(id).checked_sub(FIRST_NOMINAL_TYPE_ID)?))?
                .contains(&slot)
        {
            return None;
        }
        self.children
            .get((header.child_offset as usize).checked_add(usize::from(slot))?)
            .copied()
    }

    pub(crate) fn secret_inner(&self, id: Ty) -> Option<Ty> {
        (self.kind(id)? == NominalTypeKind::SecretWrap)
            .then(|| self.child(id, 0))
            .flatten()
    }

    pub(crate) fn secret_of(&self, inner: Ty) -> Option<Ty> {
        self.secrets.get(&inner).copied()
    }

    pub(crate) fn coarse(&self, id: Ty) -> Option<u8> {
        let ty = base(self.secret_inner(id).unwrap_or(id));
        builtin_coarse_ty(ty).or_else(|| {
            self.kind(ty).map(|kind| {
                if kind == NominalTypeKind::Enum {
                    11
                } else {
                    14
                }
            })
        })
    }
}
