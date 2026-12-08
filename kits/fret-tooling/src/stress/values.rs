use std::collections::{BTreeMap, BTreeSet, HashMap};

use fret_core::layout::Length;
use fret_data::{
    BlueprintNode, PropExpr, UiValue, ValueKind,
    patch::CompiledModule,
    schema::{Members, Type, TypeGraph, TypeId},
};
use fret_render::Color;

use super::{StressLimit, StressVariant, declaration_name};

const DENSE_ROWS: usize = 8;
const OVERFLOW_ROWS: usize = 32;
const MAX_VALUE_DEPTH: usize = 24;
const MAX_VALUE_NODES: usize = 4_096;

pub(super) struct Synthesizer<'a> {
    graph: &'a TypeGraph,
    variant: StressVariant,
    defaults: HashMap<TypeId, &'a BlueprintNode>,
    keys: BTreeSet<&'a str>,
    bounded: BTreeMap<&'a str, usize>,
    limits: BTreeSet<StressLimit>,
    notes: BTreeSet<&'static str>,
    remaining: usize,
}

#[derive(Clone, Copy)]
struct Sample<'a> {
    label: &'a str,
    row: Option<usize>,
    key: bool,
    secret: bool,
    collections: usize,
}

impl<'a> Synthesizer<'a> {
    pub(super) fn new(
        module: &'a CompiledModule,
        variant: StressVariant,
        templates: impl Iterator<Item = &'a BlueprintNode>,
    ) -> Self {
        let graph = module.type_graph();
        let mut generator = Self {
            graph,
            variant,
            defaults: module
                .documents()
                .declarations("@struct")
                .filter_map(|node| Some((graph.declaration_type(node.span)?, node)))
                .collect(),
            keys: BTreeSet::new(),
            bounded: BTreeMap::new(),
            limits: BTreeSet::new(),
            notes: BTreeSet::new(),
            remaining: 0,
        };
        let mut pending: Vec<_> = templates.collect();
        while let Some(node) = pending.pop() {
            pending.extend(&node.children);
            if node.tag == "for" {
                if let Some(key) = node.prop("key").and_then(|entry| entry.as_str()) {
                    generator.keys.insert(leaf(key));
                }
                if let Some(PropExpr::Literal(UiValue::U64(max))) =
                    node.prop("@bounded-max").map(|entry| &entry.value)
                    && let Ok(max) = usize::try_from(*max)
                    && let Some(PropExpr::Expression(input)) =
                        node.prop("in").map(|entry| &entry.value)
                    && input
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
                {
                    generator
                        .bounded
                        .entry(leaf(input))
                        .and_modify(|bound| *bound = (*bound).min(max))
                        .or_insert(max);
                }
            } else if node.tag == "virtual-for"
                && let Some(adapter) = node
                    .prop("@virtual-adapter")
                    .and_then(|entry| entry.as_str())
            {
                generator.limit(adapter, "virtual data requires a host adapter");
            }
        }
        generator
    }

    pub(super) fn is_state_input(&self, node: &BlueprintNode) -> bool {
        let Some(id) = self.graph.declaration_type(node.span) else {
            return false;
        };
        match self.base_type(id) {
            Some(Type::Scalar(name, ValueKind::Str)) => {
                matches!(name.as_str(), "String" | "RichText")
            }
            Some(Type::List(item)) => !matches!(
                self.base_type(*item),
                Some(Type::Scalar(
                    _,
                    ValueKind::F64 | ValueKind::Length | ValueKind::Bool
                ))
            ),
            _ => false,
        }
    }

    pub(super) fn limit(&mut self, name: &str, reason: &'static str) {
        self.limits.insert(StressLimit {
            name: name.to_owned(),
            reason,
        });
    }

    pub(super) fn into_limits(self) -> Vec<StressLimit> {
        self.limits.into_iter().collect()
    }

    pub(super) fn declaration(
        &mut self,
        node: &BlueprintNode,
        name: &str,
        label: &str,
        secret: bool,
    ) -> Option<UiValue> {
        let Some(id) = self.graph.declaration_type(node.span) else {
            self.limit(name, "declaration has no linked value type");
            return None;
        };
        let label = leaf(label);
        self.remaining = MAX_VALUE_NODES;
        let value = self.value(
            id,
            Sample {
                label,
                row: None,
                key: false,
                secret,
                collections: 0,
            },
            0,
        );
        for reason in std::mem::take(&mut self.notes) {
            self.limit(name, reason);
        }
        value
    }

    fn base_type(&self, id: TypeId) -> Option<&'a Type> {
        match self.graph.get_type(id)? {
            Type::Nullable(inner) => self.graph.get_type(*inner),
            ty => Some(ty),
        }
    }

    fn skip(&mut self, reason: &'static str) -> Option<UiValue> {
        self.notes.insert(reason);
        None
    }

    fn collection_len(&self, sample: Sample<'_>) -> usize {
        let len = match (self.variant, sample.collections == 0) {
            (StressVariant::Empty, _) => 0,
            (StressVariant::Overflow, true) => OVERFLOW_ROWS,
            (StressVariant::Overflow, false) => 4,
            (_, true) => DENSE_ROWS,
            (_, false) => 2,
        };
        self.bounded
            .get(sample.label)
            .map_or(len, |&bound| len.min(bound))
    }

    fn value(&mut self, id: TypeId, sample: Sample<'_>, depth: usize) -> Option<UiValue> {
        if depth >= MAX_VALUE_DEPTH || self.remaining == 0 {
            return self.skip("fixture size budget limits nested values");
        }
        self.remaining -= 1;
        let next = depth + 1;
        match self.graph.get_type(id)? {
            Type::Nullable(inner) => {
                if self.variant == StressVariant::Empty
                    && !sample.key
                    && !matches!(
                        self.graph.get_type(*inner),
                        Some(Type::List(_) | Type::Map(_))
                    )
                {
                    return Some(UiValue::Null);
                }
                self.value(*inner, sample, next)
                    .or_else(|| (!sample.key).then_some(UiValue::Null))
            }
            Type::Scalar(name, kind) => self.scalar(name, *kind, sample),
            Type::Auto => Some(UiValue::Length(Length::Auto)),
            Type::Size | Type::TrackSize => self.scalar("Length", ValueKind::Length, sample),
            Type::Record(_) | Type::PayloadFields(_) => {
                self.skip("anonymous records require authored values")
            }
            Type::RowKey => Some(sample.key_text()),
            Type::List(item) | Type::Map(item) => {
                let is_list = matches!(self.graph.get_type(id), Some(Type::List(_)));
                let values = (0..self.collection_len(sample)).map_while(|row| {
                    self.value(
                        *item,
                        Sample {
                            row: Some(row),
                            key: is_list && self.keys.contains("self"),
                            collections: sample.collections + 1,
                            ..sample
                        },
                        next,
                    )
                });
                if is_list {
                    Some(values.collect::<Vec<_>>().into())
                } else {
                    Some(
                        values
                            .enumerate()
                            .map(|(row, value)| (format!("sample-{:04}", row + 1).into(), value))
                            .collect::<BTreeMap<_, _>>()
                            .into(),
                    )
                }
            }
            Type::Union(values) => {
                let Some(index) = sample.case_index(values.len()) else {
                    return self.skip("finite key domain limits the fixture row count");
                };
                Some(UiValue::from(values[index].as_str()))
            }
            Type::Nominal(_) => self.nominal(id, sample, next),
            Type::Consensus(inner) => {
                if self.variant == StressVariant::Empty {
                    return Some("SameNull".into());
                }
                match sample.row.unwrap_or_default() % 4 {
                    1 => Some("Mixed".into()),
                    2 => Some(case_payload("Unavailable", "Synthetic unavailable".into())),
                    _ => Some(match self.value(*inner, sample, next) {
                        None | Some(UiValue::Null) => "SameNull".into(),
                        Some(value) => case_payload("Same", value),
                    }),
                }
            }
            Type::NodeRef => self.skip("node references require a live authored owner"),
            Type::Action(_) => self.skip("action values require a host action binding"),
            Type::Value => self.skip("dynamic values have no linked shape"),
        }
    }

    fn nominal(&mut self, id: TypeId, sample: Sample<'_>, depth: usize) -> Option<UiValue> {
        let (_, members) = self.graph.nominal_type(id)?;
        match members {
            Members::Struct(fields) => {
                let mut result = BTreeMap::new();
                for (name, ty, required) in fields {
                    let is_key = self.keys.contains(name.as_str()) || key_name(name);
                    let field = Sample {
                        label: name,
                        key: is_key,
                        ..sample
                    };
                    let value = self
                        .field_default(id, field)
                        .cloned()
                        .or_else(|| self.value(*ty, field, depth));
                    if let Some(value) = value {
                        result.insert(name.clone(), value);
                    } else if *required || is_key {
                        return None;
                    }
                }
                Some(result.into())
            }
            Members::Enum(cases) => {
                let case = if sample.key {
                    cases
                        .iter()
                        .filter(|(_, payload)| payload.is_none())
                        .nth(sample.row.unwrap_or_default())
                } else {
                    sample
                        .case_index(cases.len())
                        .and_then(|index| cases.get(index))
                };
                let Some((case, ty)) = case else {
                    return self.skip("finite key domain limits the fixture row count");
                };
                match ty {
                    Some(ty) => self
                        .value(*ty, sample, depth)
                        .map(|value| case_payload(case, value)),
                    None => Some(UiValue::from(case.as_str())),
                }
            }
            Members::Tagged(tag, cases) => {
                let (case, id) = &cases[sample.case_index(cases.len())?];
                if let Some((_, Members::Struct(fields))) = self.graph.nominal_type(*id)
                    && fields
                        .iter()
                        .any(|(name, ty, _)| name == tag && self.accepts_case_label(*ty, case))
                    && let UiValue::Object(mut fields) = self.value(*id, sample, depth)?
                {
                    std::sync::Arc::make_mut(&mut fields)
                        .insert(tag.clone(), UiValue::from(case.as_str()));
                    Some(UiValue::Object(fields))
                } else {
                    self.skip("tagged record has no synthesizable discriminant")
                }
            }
        }
    }

    fn accepts_case_label(&self, id: TypeId, case: &str) -> bool {
        match self.base_type(id) {
            Some(Type::Scalar(_, ValueKind::Str) | Type::RowKey | Type::Value) => true,
            Some(Type::Union(values)) => values.iter().any(|value| value == case),
            _ => self.graph.nominal_type(id).is_some_and(|(_, members)| {
                matches!(members, Members::Enum(cases) if cases.iter().any(|(name, payload)| name == case && payload.is_none()))
            }),
        }
    }

    fn field_default(&self, id: TypeId, sample: Sample<'_>) -> Option<&'a UiValue> {
        if sample.key || sample.secret {
            return None;
        }
        if matches!(
            sample.label,
            "label" | "title" | "text" | "message" | "description" | "detail" | "subtitle"
        ) {
            return None;
        }
        let field = self
            .defaults
            .get(&id)?
            .children
            .iter()
            .find(|node| declaration_name(node) == Some(sample.label))?;
        match &field.prop("default")?.value {
            PropExpr::Literal(value) => Some(value),
            _ => None,
        }
    }

    fn scalar(&mut self, name: &str, kind: ValueKind, sample: Sample<'_>) -> Option<UiValue> {
        let ordinal = sample.row.map_or(1, |row| row as u32 + 1);
        let empty = self.variant == StressVariant::Empty;
        let overflow = self.variant == StressVariant::Overflow;
        let magnitude = if empty {
            0.0
        } else if overflow {
            1.0
        } else {
            0.625
        };
        Some(match name {
            "Material" => {
                self.notes
                    .insert("registered material is exercised only in its pending state");
                return Some(UiValue::I64(0));
            }
            "Asset" => return self.skip("asset values require a supplied resource"),
            "PartName" => return self.skip("part names require an authored owner"),
            "Role" => return Some("group".into()),
            "Filter" => return Some(if empty { "none" } else { "grayscale(0.3)" }.into()),
            _ => match kind {
                ValueKind::Null => UiValue::Null,
                ValueKind::Bool if sample.key => {
                    if ordinal > 2 {
                        return self.skip("finite key domain limits the fixture row count");
                    }
                    UiValue::Bool(ordinal == 2)
                }
                ValueKind::Bool => UiValue::Bool(
                    !empty
                        && sample.row.is_none_or(|row| row % 5 != 4)
                        && !matches!(sample.label, "disabled" | "hidden" | "loading" | "busy"),
                ),
                ValueKind::I64 => UiValue::I64(if empty && !sample.key {
                    0
                } else {
                    i64::from(ordinal)
                }),
                ValueKind::U64 => UiValue::U64(if empty && !sample.key {
                    0
                } else {
                    u64::from(ordinal)
                }),
                ValueKind::F64 => UiValue::F64(magnitude),
                ValueKind::Vec2 => UiValue::Vec2([magnitude as f32, 0.0]),
                ValueKind::Vec3 => UiValue::Vec3([magnitude as f32, 0.0, magnitude as f32]),
                ValueKind::Vec4 => UiValue::Vec4([magnitude as f32, 0.0, magnitude as f32, 1.0]),
                ValueKind::Length => UiValue::Length(Length::Px(96.0 * magnitude as f32)),
                ValueKind::Color => Color::from_srgb8(74, 109, 192, 255).into(),
                ValueKind::Str => self.text(sample, ordinal),
                ValueKind::Texture => return self.skip("textures require a registered resource"),
                ValueKind::List | ValueKind::Object => {
                    return self.skip("dynamic values have no linked shape");
                }
            },
        })
    }

    fn text(&self, sample: Sample<'_>, ordinal: u32) -> UiValue {
        if sample.key {
            return sample.key_text();
        }
        if self.variant == StressVariant::Empty {
            return "".into();
        }
        if sample.secret {
            return if self.variant == StressVariant::Overflow {
                "stress-only-not-a-secret-".repeat(6).into()
            } else {
                format!("stress-only-not-a-secret-{ordinal:04}").into()
            };
        }
        if self.variant.rtl() {
            return format!("معاينة المحتوى التجريبي {ordinal:02} (Fret)").into();
        }
        let label = sample.label.replace(['_', '-'], " ");
        let mut text = format!("Sample {label}");
        if sample.row.is_some() {
            text.push_str(&format!(" {ordinal:02}"));
        }
        if self.variant == StressVariant::Overflow {
            text.push_str(" — Extended preview with café, e\u{301}, 東京 and 👩‍💻. ");
            text.push_str("LongUnbrokenPreviewIdentifier".repeat(4).as_str());
            text.push_str(" Additional words exercise wrapping and truncation.");
        }
        text.into()
    }
}

impl Sample<'_> {
    fn case_index(self, count: usize) -> Option<usize> {
        let row = self.row.unwrap_or_default();
        if self.key {
            (row < count).then_some(row)
        } else {
            row.checked_rem(count)
        }
    }

    fn key_text(self) -> UiValue {
        format!("stress-row-{:04}", self.row.unwrap_or_default() + 1).into()
    }
}

fn case_payload(case: &str, value: UiValue) -> UiValue {
    BTreeMap::from([(case.into(), value)]).into()
}

fn leaf(name: &str) -> &str {
    name.rsplit(['.', ':']).next().unwrap_or(name)
}

fn key_name(name: &str) -> bool {
    matches!(name, "id" | "key" | "uuid" | "slug")
        || ["_id", "-id", "_key", "-key", "Id", "Key"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}
