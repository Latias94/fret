use std::collections::BTreeMap;

use fret_data::{BlueprintError, UiValue, ValueKind, patch::CompiledModule};
use smol_str::SmolStr;

// Expanding linked members into editor fields can multiply the graph's size.
// Keep the expansion bounded even for a trusted compiled module.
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
    /// Supplies a named action-wire value for this choice when a payload fixture is available.
    pub fn sample(&self) -> Option<UiValue> {
        self.sample_for(SampleFormat::ActionWire, 0)
    }

    fn sample_for(&self, format: SampleFormat, ordinal: usize) -> Option<UiValue> {
        let name = self.name.as_str();
        let Some(input) = &self.payload else {
            return Some(format.variant(ordinal, name, None));
        };
        let mut value = input.sample_for(format)?;
        if self.named_fields && matches!(format, SampleFormat::ActionWire) {
            value = case("fields", value);
        }
        Some(format.variant(ordinal, name, Some(value)))
    }
}

#[derive(Clone, Copy)]
enum SampleFormat {
    ActionWire,
    Extern,
}

impl SampleFormat {
    fn variant(self, ordinal: usize, name: &str, payload: Option<UiValue>) -> UiValue {
        let tag = UiValue::U64(ordinal as u64);
        match (self, payload) {
            (Self::ActionWire, None) => name.into(),
            (Self::ActionWire, Some(value)) => case(name, value),
            (Self::Extern, None) => tag,
            (Self::Extern, Some(value)) => UiValue::List([tag, value].into()),
        }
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

    /// Supplies a typed starting value in the action-wire representation.
    pub fn sample(&self) -> Option<UiValue> {
        self.sample_for(SampleFormat::ActionWire)
    }

    fn sample_for(&self, format: SampleFormat) -> Option<UiValue> {
        Some(match self {
            Self::Slider(number) => number.sample(false),
            Self::Toggle => UiValue::Bool(false),
            Self::Text => "Preview text".into(),
            Self::Enum(variants) => variants
                .iter()
                .enumerate()
                .find_map(|(index, variant)| variant.sample_for(format, index))?,
            Self::MultiSelect(_) => UiValue::List([].into()),
            Self::Consensus(input) => input.sample_for(format).map_or_else(
                || format.variant(2, "Mixed", None),
                |value| format.variant(0, "Same", Some(value)),
            ),
            Self::Nullable(_) => UiValue::Null,
            Self::Fields(fields) => UiValue::Object(
                fields
                    .iter()
                    .map(|field| Some((field.name.clone(), field.input.sample_for(format)?)))
                    .collect::<Option<BTreeMap<_, _>>>()?
                    .into(),
            ),
            Self::Other => return None,
        })
    }

    fn linked(module: &CompiledModule, ty: u16) -> Self {
        let mut remaining = MAX_EDITOR_TYPES;
        Self::project(module, ty, &mut remaining, 0).unwrap_or(Self::Other)
    }

    fn project(
        module: &CompiledModule,
        ty: u16,
        remaining: &mut usize,
        depth: usize,
    ) -> Option<Self> {
        if depth >= MAX_EDITOR_DEPTH {
            return None;
        }
        *remaining = remaining.checked_sub(1)?;
        let depth = depth + 1;
        let shape = module.bundle_host_type(ty)?;
        if let Some(inner) = shape.nonnull {
            return Some(Self::Nullable(Box::new(Self::project(
                module, inner, remaining, depth,
            )?)));
        }
        if let Some(element) = shape.element() {
            return Some(Self::MultiSelect(Box::new(Self::project(
                module, element, remaining, depth,
            )?)));
        }
        if let Some((fields, _)) = shape.fields() {
            return Some(Self::Fields(
                fields
                    .iter()
                    .map(|(name, ty)| {
                        Some(MockField {
                            name: name.as_str().into(),
                            input: Self::project(module, (*ty)?, remaining, depth)?,
                        })
                    })
                    .collect::<Option<_>>()?,
            ));
        }
        if let Some((name, cases)) = shape.cases() {
            if let Some(inner) = consensus_type(module, name, cases) {
                return Some(Self::Consensus(Box::new(Self::project(
                    module, inner, remaining, depth,
                )?)));
            }
            *remaining = remaining.checked_sub(cases.len())?;
            return Some(Self::Enum(
                cases
                    .iter()
                    .map(|(name, ty)| {
                        let (payload, named_fields) = match *ty {
                            Some(ty) => {
                                let named = module
                                    .bundle_host_type(ty)?
                                    .fields()
                                    .is_some_and(|(_, named)| named);
                                let input = Self::project(
                                    module,
                                    ty,
                                    remaining,
                                    depth + usize::from(named),
                                )?;
                                (Some(input), named)
                            }
                            None => (None, false),
                        };
                        Some(MockVariant {
                            name: name.as_str().into(),
                            payload,
                            named_fields,
                        })
                    })
                    .collect::<Option<_>>()?,
            ));
        }
        Some(match shape.scalar {
            Some(ValueKind::Bool) => Self::Toggle,
            Some(ValueKind::Str) => Self::Text,
            Some(ValueKind::I64) => Self::Slider(MockNumber::Int),
            Some(ValueKind::U64) => Self::Slider(MockNumber::Unsigned),
            Some(ValueKind::F64) => Self::Slider(MockNumber::Number),
            _ => Self::Other,
        })
    }
}

fn consensus_type(
    module: &CompiledModule,
    name: &str,
    cases: &[(String, Option<u16>)],
) -> Option<u16> {
    let [
        (same, Some(inner)),
        (same_null, None),
        (mixed, None),
        (unavailable, Some(reason)),
    ] = cases
    else {
        return None;
    };
    (name.rsplit("::").next() == Some("Consensus")
        && same == "Same"
        && same_null == "SameNull"
        && mixed == "Mixed"
        && unavailable == "Unavailable"
        && module
            .bundle_host_type(*reason)
            .is_some_and(|shape| shape.nonnull.is_none() && shape.scalar == Some(ValueKind::Str)))
    .then_some(*inner)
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
}

impl MockExtern {
    /// Supplies a typed starting value in the v1 host binding representation.
    pub fn sample(&self) -> Option<UiValue> {
        self.input.sample_for(SampleFormat::Extern)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockAction {
    pub name: SmolStr,
    pub payload: Option<MockInput>,
}

pub(super) fn scan(
    module: &CompiledModule,
) -> Result<(Vec<MockExtern>, Vec<MockAction>), BlueprintError> {
    let mut externs: Vec<_> = module
        .public_bundle_externs()?
        .into_iter()
        .map(|(path, read_only, ty)| MockExtern {
            path: path.into(),
            input: MockInput::linked(module, ty),
            read_only,
        })
        .collect();
    externs.sort_unstable_by(|left, right| left.path.cmp(&right.path));
    let actions: BTreeMap<_, _> = module
        .documents()
        .declarations("action")
        .filter_map(|node| {
            let name = node.arg(0)?.as_str()?;
            let payload = module
                .bundle_action_type(name)
                .map(|ty| MockInput::linked(module, ty));
            Some((
                name,
                MockAction {
                    name: name.into(),
                    payload,
                },
            ))
        })
        .collect();
    Ok((externs, actions.into_values().collect()))
}
