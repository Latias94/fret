use std::{collections::BTreeMap, rc::Rc};

use fret_data::{ValueKind, patch::CompiledModule};
use fret_syntax::ast::{self, AstNode};

use crate::project_docs::{SourceModules, key_text, name};

pub(super) const MAX_VALUE_DEPTH: usize = 24;
pub(super) const MAX_VALUE_NODES: usize = 4_096;

#[derive(Debug, Clone)]
pub(super) enum TypeShape {
    Scalar(ValueKind),
    Nullable(Rc<Self>),
    List(Rc<Self>),
    Tuple(Vec<Self>),
    Record(Vec<Field>),
    Enum(Vec<Case>),
    Secret(Rc<Self>),
    RichText,
    Unsupported(&'static str),
}

#[derive(Debug, Clone)]
pub(super) struct Field {
    pub(super) name: String,
    pub(super) ty: TypeShape,
    pub(super) default: Option<ast::Expr>,
}

#[derive(Debug, Clone)]
pub(super) struct Case {
    pub(super) name: String,
    pub(super) payload: Option<TypeShape>,
}

impl TypeShape {
    pub(super) fn from_source(modules: &SourceModules, file: u32, ty: ast::TypeExpr) -> Self {
        SourceTypes {
            modules,
            remaining: MAX_VALUE_NODES,
        }
        .resolve(file, &ty, &BTreeMap::new(), 0)
    }

    /// The linked bus supplies canonical ABI field and case order. Keep CST
    /// defaults and shapes for scalars the public host editor does not expose.
    pub(super) fn link_public(&mut self, compiled: &CompiledModule, id: u16) {
        let mut remaining = MAX_VALUE_NODES;
        *self = self.linked(compiled, id, &mut remaining, 0);
    }

    fn linked(
        &self,
        compiled: &CompiledModule,
        id: u16,
        remaining: &mut usize,
        depth: usize,
    ) -> Self {
        if depth >= MAX_VALUE_DEPTH || *remaining == 0 {
            return Self::Unsupported("fixture size budget limits nested types");
        }
        *remaining -= 1;
        let Some(ty) = compiled.bundle_host_type(id) else {
            return Self::Unsupported("extern has no public ABI shape");
        };
        let unknown = Self::Unsupported("type needs an authored fixture");
        let mut linked = |shape: &Self, id| shape.linked(compiled, id, remaining, depth + 1);
        if let Some(id) = ty.nonnull {
            let shape = if let Self::Nullable(inner) = self {
                inner
            } else {
                self
            };
            return Self::nullable(linked(shape, id));
        }
        if let Some(kind) = ty.scalar {
            return Self::Scalar(kind);
        }
        if matches!(
            self,
            Self::Unsupported("virtual data requires a host adapter")
        ) {
            return self.clone();
        }
        if let Some(id) = ty.element() {
            let shape = if let Self::List(element) = self {
                element
            } else {
                &unknown
            };
            return Self::List(Rc::new(linked(shape, id)));
        }
        if let Some((record, _)) = ty.fields() {
            let fields = if let Self::Record(fields) = self {
                fields.as_slice()
            } else {
                &[]
            };
            return Self::Record(
                record
                    .iter()
                    .map(|(name, id)| {
                        let field = fields.iter().find(|field| &field.name == name);
                        Field {
                            name: name.clone(),
                            ty: id.map_or_else(
                                || unknown.clone(),
                                |id| linked(field.map_or(&unknown, |field| &field.ty), id),
                            ),
                            default: field.and_then(|field| field.default.clone()),
                        }
                    })
                    .collect(),
            );
        }
        if let Some((_, variants)) = ty.cases() {
            let cases = if let Self::Enum(cases) = self {
                cases.as_slice()
            } else {
                &[]
            };
            return Self::Enum(
                variants
                    .iter()
                    .map(|(name, id)| {
                        let payload = cases
                            .iter()
                            .find(|case| &case.name == name)
                            .and_then(|case| case.payload.as_ref());
                        Case {
                            name: name.clone(),
                            payload: id.map(|id| linked(payload.unwrap_or(&unknown), id)),
                        }
                    })
                    .collect(),
            );
        }
        self.clone()
    }

    pub(super) fn contains_secret(&self) -> bool {
        match self {
            Self::Secret(_) => true,
            Self::Nullable(inner) | Self::List(inner) => inner.contains_secret(),
            Self::Tuple(items) => items.iter().any(Self::contains_secret),
            Self::Record(fields) => fields.iter().any(|field| field.ty.contains_secret()),
            Self::Enum(cases) => cases
                .iter()
                .filter_map(|case| case.payload.as_ref())
                .any(Self::contains_secret),
            _ => false,
        }
    }

    pub(super) fn is_state_input(&self) -> bool {
        match self.base() {
            Self::Scalar(ValueKind::Str) | Self::RichText => true,
            Self::List(item) => !matches!(
                item.base(),
                Self::Scalar(ValueKind::F64 | ValueKind::Length | ValueKind::Bool)
            ),
            _ => false,
        }
    }

    pub(super) fn base(&self) -> &Self {
        match self {
            Self::Nullable(inner) => inner,
            _ => self,
        }
    }

    fn nullable(inner: Self) -> Self {
        match inner {
            Self::Nullable(_) => inner,
            _ => Self::Nullable(Rc::new(inner)),
        }
    }
}

struct SourceTypes<'a> {
    modules: &'a SourceModules,
    remaining: usize,
}

type Arguments = BTreeMap<String, TypeShape>;

impl SourceTypes<'_> {
    fn resolve(
        &mut self,
        file: u32,
        ty: &ast::TypeExpr,
        args: &Arguments,
        depth: usize,
    ) -> TypeShape {
        if depth >= MAX_VALUE_DEPTH || self.remaining == 0 {
            return TypeShape::Unsupported("fixture size budget limits nested types");
        }
        self.remaining -= 1;
        let shape = self.inner(file, ty, args, depth + 1);
        if ty.is_nullable() {
            TypeShape::nullable(shape)
        } else {
            shape
        }
    }

    fn inner(
        &mut self,
        file: u32,
        ty: &ast::TypeExpr,
        args: &Arguments,
        depth: usize,
    ) -> TypeShape {
        use TypeShape::*;

        if let Some(tuple) = ty.tuple() {
            return Tuple(
                tuple
                    .elements()
                    .map(|element| self.resolve(file, &element, args, depth))
                    .collect(),
            );
        }
        if let Some(inner) = ty.grouping().and_then(|group| group.inner()) {
            return self.resolve(file, &inner, args, depth);
        }
        let Some(symbol) = ty.name().map(name) else {
            return Unsupported("type needs an authored fixture");
        };
        if let Some(bound) = args.get(&symbol) {
            return bound.clone();
        }
        let scalar = match symbol.as_str() {
            "String" => ValueKind::Str,
            "Bool" => ValueKind::Bool,
            "Int" => ValueKind::I64,
            "u64" | "RowKey" => ValueKind::U64,
            "Number" | "Ratio" | "RatioScale" | "Duration" | "Angle" => ValueKind::F64,
            "Length" | "NonPercentLength" | "Size" => ValueKind::Length,
            "Color" => ValueKind::Color,
            "RichText" => return RichText,
            "VirtualAdapter" => return Unsupported("virtual data requires a host adapter"),
            "Asset" => return Unsupported("asset values require a supplied resource"),
            "List" | "Secret" => {
                let Some(element) = ty.arguments().and_then(|args| args.types().next()) else {
                    return Unsupported("type argument needs an authored fixture");
                };
                let element = Rc::new(self.resolve(file, &element, args, depth));
                return if symbol == "List" {
                    List(element)
                } else {
                    Secret(element)
                };
            }
            _ => return self.nominal(file, ty, args, depth, &symbol),
        };
        Scalar(scalar)
    }

    fn nominal(
        &mut self,
        file: u32,
        ty: &ast::TypeExpr,
        args: &Arguments,
        depth: usize,
        symbol: &str,
    ) -> TypeShape {
        let Some(binding) = self.modules.resolve(file, symbol) else {
            return TypeShape::Unsupported("type needs an authored fixture");
        };
        let node = binding.node.clone();
        let owner = binding.file;
        let parameters = ast::child::<ast::TypeParams>(&node);
        let supplied = ty.arguments();
        let args: Arguments = parameters
            .iter()
            .flat_map(|params| params.names())
            .zip(supplied.iter().flat_map(|args| args.types()))
            .map(|(param, ty)| {
                (
                    param.text().to_owned(),
                    self.resolve(file, &ty, args, depth),
                )
            })
            .collect();
        if let Some(alias) = ast::TypeAlias::cast(node.clone()).and_then(|alias| alias.type_expr())
        {
            return self.resolve(owner, &alias, &args, depth);
        }
        if let Some(record) = ast::Struct::cast(node.clone()) {
            return TypeShape::Record(
                record
                    .fields()
                    .filter_map(|field| {
                        Some(Field {
                            name: key_text(field.key()?),
                            ty: self.resolve(owner, &field.type_expr()?, &args, depth),
                            default: field.default_value(),
                        })
                    })
                    .collect(),
            );
        }
        if let Some(enumeration) = ast::Enum::cast(node) {
            return TypeShape::Enum(
                enumeration
                    .cases()
                    .filter_map(|case| {
                        Some(Case {
                            name: name(case.name()?),
                            payload: case
                                .payload()
                                .map(|payload| self.payload(owner, &payload, &args, depth)),
                        })
                    })
                    .collect(),
            );
        }
        TypeShape::Unsupported("type needs an authored fixture")
    }

    fn payload(
        &mut self,
        file: u32,
        payload: &ast::PayloadDecl,
        args: &Arguments,
        depth: usize,
    ) -> TypeShape {
        if let Some(ty) = payload.positional() {
            return self.resolve(file, &ty, args, depth);
        }
        TypeShape::Record(
            payload
                .fields()
                .filter_map(|field| {
                    Some(Field {
                        name: key_text(field.key()?),
                        ty: self.resolve(file, &field.type_expr()?, args, depth),
                        default: None,
                    })
                })
                .collect(),
        )
    }
}
