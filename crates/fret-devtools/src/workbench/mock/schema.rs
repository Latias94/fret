use std::collections::{BTreeMap, BTreeSet};

use fret_data::{
    ActionWireEnvelope, BlueprintNode, PropExpr, UiValue, ValueKind,
    patch::CompiledModule,
    schema::{Members, Type, TypeGraph, TypeId},
};
use smol_str::SmolStr;

// A linked nominal graph is acyclic, but expanding shared members into editor fields can
// multiply its size. Keep the expansion bounded even for a trusted compiled module.
const MAX_EDITOR_TYPES: usize = 4096;
const MAX_EDITOR_DEPTH: usize = 126;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockNumber {
    Int,
    Unsigned,
    Number,
}

impl MockNumber {
    pub(super) fn sample(self, zero: bool) -> UiValue {
        let number = u8::from(!zero);
        match self {
            Self::Int => UiValue::I64(i64::from(number)),
            Self::Unsigned => UiValue::U64(u64::from(number)),
            Self::Number => UiValue::F64(f64::from(number)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockField {
    pub name: SmolStr,
    pub input: MockInput,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockVariant {
    pub name: SmolStr,
    pub payload: Option<MockInput>,
    /// The case uses the `fields` wrapper around its payload object.
    pub named_fields: bool,
}

impl MockVariant {
    /// Supplies a typed value for this choice when a payload fixture is available.
    pub fn sample(&self) -> Option<UiValue> {
        let name = self.name.as_str();
        let Some(input) = &self.payload else {
            return Some(name.into());
        };
        let mut value = input.sample()?;
        if self.named_fields {
            value = case("fields", value);
        }
        Some(case(name, value))
    }
}

/// An editor description derived from the linked type of an extern or action payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockInput {
    Slider(MockNumber),
    Toggle,
    Text,
    Enum(Vec<MockVariant>),
    MultiSelect(Box<Self>),
    /// The editor can supply `Same(value)`, `SameNull`, `Mixed` or `Unavailable(reason)`.
    Consensus(Box<Self>),
    Nullable(Box<Self>),
    Fields(Vec<MockField>),
    /// The linked type has no editor projection or exceeds the projection budget.
    Other,
}

impl MockInput {
    pub(super) fn nonnull(&self) -> &Self {
        match self {
            Self::Nullable(input) => input,
            _ => self,
        }
    }

    /// Supplies a typed starting value where the editor has a synthetic fixture.
    pub fn sample(&self) -> Option<UiValue> {
        Some(match self {
            Self::Slider(number) => number.sample(false),
            Self::Toggle => UiValue::Bool(false),
            Self::Text => "Preview text".into(),
            Self::Enum(variants) => variants.iter().find_map(MockVariant::sample)?,
            Self::MultiSelect(_) => UiValue::List([].into()),
            Self::Consensus(input) => input
                .sample()
                .map_or_else(|| "Mixed".into(), |value| case("Same", value)),
            Self::Nullable(_) => UiValue::Null,
            Self::Fields(fields) => UiValue::Object(
                fields
                    .iter()
                    .map(|field| Some((field.name.clone(), field.input.sample()?)))
                    .collect::<Option<BTreeMap<_, _>>>()?
                    .into(),
            ),
            Self::Other => return None,
        })
    }

    fn linked(graph: &TypeGraph, ty: TypeId) -> Self {
        let mut remaining = MAX_EDITOR_TYPES;
        Self::project(graph, ty, &mut remaining, 0).unwrap_or(Self::Other)
    }

    fn project(graph: &TypeGraph, ty: TypeId, remaining: &mut usize, depth: usize) -> Option<Self> {
        if depth >= MAX_EDITOR_DEPTH {
            return None;
        }
        *remaining = remaining.checked_sub(1)?;
        let depth = depth + 1;
        Some(match graph.get_type(ty) {
            Some(Type::Scalar(_, ValueKind::Bool)) => Self::Toggle,
            Some(Type::Scalar(name, ValueKind::Str)) if name == "String" => Self::Text,
            Some(Type::Scalar(_, ValueKind::I64)) => Self::Slider(MockNumber::Int),
            Some(Type::Scalar(_, ValueKind::U64)) => Self::Slider(MockNumber::Unsigned),
            Some(Type::Scalar(_, ValueKind::F64)) => Self::Slider(MockNumber::Number),
            Some(Type::Union(values)) => {
                *remaining = remaining.checked_sub(values.len())?;
                Self::Enum(
                    values
                        .iter()
                        .map(|name| MockVariant {
                            name: name.clone(),
                            payload: None,
                            named_fields: false,
                        })
                        .collect(),
                )
            }
            Some(Type::Nominal(_)) => match graph.nominal_type(ty).map(|(_, members)| members) {
                Some(Members::Enum(variants)) => {
                    *remaining = remaining.checked_sub(variants.len())?;
                    Self::Enum(
                        variants
                            .iter()
                            .map(|(name, ty)| {
                                let (payload, named_fields) = match *ty {
                                    Some(ty) => {
                                        let named = matches!(
                                            graph.get_type(ty),
                                            Some(Type::PayloadFields(_))
                                        );
                                        let input = Self::project(
                                            graph,
                                            ty,
                                            remaining,
                                            depth + usize::from(named),
                                        )?;
                                        (Some(input), named)
                                    }
                                    None => (None, false),
                                };
                                Some(MockVariant {
                                    name: name.clone(),
                                    payload,
                                    named_fields,
                                })
                            })
                            .collect::<Option<_>>()?,
                    )
                }
                Some(Members::Struct(fields)) => Self::fields(
                    graph,
                    fields.iter().map(|(name, ty, _)| (name, *ty)),
                    remaining,
                    depth,
                )?,
                _ => Self::Other,
            },
            Some(Type::Record(fields) | Type::PayloadFields(fields)) => Self::fields(
                graph,
                fields.iter().map(|(name, ty)| (name, *ty)),
                remaining,
                depth,
            )?,
            Some(Type::Nullable(ty)) => {
                Self::Nullable(Box::new(Self::project(graph, *ty, remaining, depth)?))
            }
            Some(Type::List(ty)) => {
                Self::MultiSelect(Box::new(Self::project(graph, *ty, remaining, depth)?))
            }
            Some(Type::Consensus(ty)) => {
                Self::Consensus(Box::new(Self::project(graph, *ty, remaining, depth)?))
            }
            _ => Self::Other,
        })
    }

    fn fields<'a>(
        graph: &TypeGraph,
        fields: impl Iterator<Item = (&'a SmolStr, TypeId)>,
        remaining: &mut usize,
        depth: usize,
    ) -> Option<Self> {
        Some(Self::Fields(
            fields
                .map(|(name, ty)| {
                    Some(MockField {
                        name: name.clone(),
                        input: Self::project(graph, ty, remaining, depth)?,
                    })
                })
                .collect::<Option<_>>()?,
        ))
    }
}

fn case(name: &str, value: UiValue) -> UiValue {
    UiValue::Object(BTreeMap::from([(name.into(), value)]).into())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockExtern {
    pub path: SmolStr,
    pub input: MockInput,
    /// Indicates that the authored UI may only read this path.
    pub read_only: bool,
    codec: Option<SmolStr>,
}

impl MockExtern {
    pub(super) fn initial_value(&self) -> Option<UiValue> {
        let value = self.input.sample()?;
        let Some(codec) = self.codec.as_deref() else {
            return Some(value);
        };
        let value = if codec == "filter-text" && self.input == MockInput::Text {
            "none".into()
        } else {
            value
        };
        (ActionWireEnvelope::decode_payload_with_codec(codec, &value)? == value).then_some(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockAction {
    pub name: SmolStr,
    pub payload: Option<MockInput>,
}

fn name(node: &BlueprintNode) -> Option<&str> {
    node.arg(0)?.as_str()
}

pub(super) fn scan(module: &CompiledModule) -> (Vec<MockExtern>, Vec<MockAction>) {
    let source = module.documents();
    let types = module.type_graph();
    let private: BTreeSet<_> = source
        .declarations("extern")
        .filter(|node| node.prop("@secret").is_some())
        .filter_map(name)
        .collect();
    let externs: BTreeMap<_, _> = source
        .declarations("extern")
        .filter_map(|node| {
            let path = name(node)?;
            if private.contains(path) {
                return None;
            }
            let input = types
                .declaration_type(node.span)
                .map_or(MockInput::Other, |ty| MockInput::linked(types, ty));
            Some((
                path,
                MockExtern {
                    path: path.into(),
                    input,
                    read_only: node.prop("read-only").is_some_and(|entry| {
                        matches!(entry.value, PropExpr::Literal(UiValue::Bool(true)))
                    }),
                    codec: node
                        .prop("@codec")
                        .and_then(|entry| entry.as_str())
                        .map(Into::into),
                },
            ))
        })
        .collect();
    let actions: BTreeMap<_, _> = source
        .declarations("action")
        .filter_map(|node| {
            let name = name(node)?;
            let payload = types
                .declaration_type(node.span)
                .map(|ty| MockInput::linked(types, ty));
            Some((
                name,
                MockAction {
                    name: name.into(),
                    payload,
                },
            ))
        })
        .collect();
    (
        externs.into_values().collect(),
        actions.into_values().collect(),
    )
}
