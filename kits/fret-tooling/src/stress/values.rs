use std::collections::{BTreeMap, BTreeSet};

use fret_core::layout::Length;
use fret_data::{UiValue, ValueKind};
use fret_render::Color;
use fret_syntax::{
    BuiltinDirective,
    ast::{self, AstNode},
    decode_string_literal,
};

use crate::project_docs::{key_text, name};

use super::{
    StressLimit, StressVariant,
    types::{MAX_VALUE_DEPTH, MAX_VALUE_NODES, TypeShape},
};

const DENSE_ROWS: usize = 8;
const OVERFLOW_ROWS: usize = 32;

pub(super) struct Synthesizer {
    variant: StressVariant,
    keys: BTreeSet<String>,
    direct_keys: BTreeSet<String>,
    bounded: BTreeMap<String, usize>,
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
    local: bool,
    collections: usize,
}

impl Synthesizer {
    pub(super) fn new<'a>(
        variant: StressVariant,
        components: impl Iterator<Item = &'a ast::Component>,
    ) -> Self {
        let mut synth = Self {
            variant,
            keys: BTreeSet::new(),
            direct_keys: BTreeSet::new(),
            bounded: BTreeMap::new(),
            limits: BTreeSet::new(),
            notes: BTreeSet::new(),
            remaining: 0,
        };
        for loop_ in components.flat_map(|component| {
            component
                .syntax()
                .descendants()
                .filter_map(ast::ForNode::cast)
        }) {
            synth.read_loop(&loop_);
        }
        synth
    }

    fn read_loop(&mut self, loop_: &ast::ForNode) {
        let Some(source) = loop_.source() else { return };
        let iterable = source.iterable().and_then(place_leaf);
        if let Some((key, field)) = source.key_expression().and_then(place_leaf) {
            if field {
                self.keys.insert(key);
            } else if loop_
                .patterns()
                .next()
                .and_then(|pat| pat.binder())
                .and_then(|binder| binder.identifier())
                .is_some_and(|binder| binder.text() == key)
                && let Some((input, _)) = &iterable
            {
                self.direct_keys.insert(input.clone());
            }
        }
        if let Some((input, _)) = iterable {
            for max in loop_
                .directives()
                .filter(|directive| directive.builtin() == Some(BuiltinDirective::Bounded))
                .filter_map(|directive| directive.payload())
                .flat_map(|payload| payload.arguments().collect::<Vec<_>>())
                .filter(|arg| arg.key().is_some_and(|key| key_text(key) == "max"))
                .filter_map(|arg| {
                    arg.value()?
                        .syntax()
                        .text()
                        .trim()
                        .replace('_', "")
                        .parse::<usize>()
                        .ok()
                })
            {
                self.bounded
                    .entry(input.clone())
                    .and_modify(|prior| *prior = max.min(*prior))
                    .or_insert(max);
            }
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
        shape: &TypeShape,
        name: &str,
        label: &str,
        secret: bool,
        local: bool,
    ) -> Option<UiValue> {
        self.remaining = MAX_VALUE_NODES;
        let value = self.value(
            shape,
            Sample {
                label,
                row: None,
                key: false,
                secret,
                local,
                collections: 0,
            },
            0,
        );
        for reason in std::mem::take(&mut self.notes) {
            self.limit(name, reason);
        }
        value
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

    fn value(&mut self, shape: &TypeShape, sample: Sample<'_>, depth: usize) -> Option<UiValue> {
        if depth >= MAX_VALUE_DEPTH || self.remaining == 0 {
            return self.skip("fixture size budget limits nested values");
        }
        self.remaining -= 1;
        let next = depth + 1;
        match shape {
            TypeShape::Nullable(inner) => {
                if self.variant == StressVariant::Empty
                    && !sample.key
                    && !matches!(inner.base(), TypeShape::List(_))
                {
                    return Some(UiValue::Null);
                }
                self.value(inner, sample, next)
                    .or_else(|| (!sample.key).then_some(UiValue::Null))
            }
            TypeShape::Secret(inner) => self.value(
                inner,
                Sample {
                    secret: true,
                    ..sample
                },
                next,
            ),
            TypeShape::Scalar(kind) => self.scalar(*kind, sample),
            TypeShape::List(item) => Some(
                (0..self.collection_len(sample))
                    .map_while(|row| {
                        self.value(
                            item,
                            Sample {
                                row: Some(row),
                                key: self.direct_keys.contains(sample.label),
                                collections: sample.collections + 1,
                                ..sample
                            },
                            next,
                        )
                    })
                    .collect::<Vec<_>>()
                    .into(),
            ),
            TypeShape::Tuple(items) => items
                .iter()
                .map(|item| self.value(item, sample, next))
                .collect::<Option<Vec<_>>>()
                .map(UiValue::from),
            TypeShape::Record(fields) => {
                let mut values = Vec::with_capacity(fields.len());
                for field in fields {
                    let field_sample = Sample {
                        key: self.keys.contains(&field.name) || key_name(&field.name),
                        label: &field.name,
                        ..sample
                    };
                    let value = field
                        .default
                        .as_ref()
                        .filter(|_| {
                            !field_sample.key && !field_sample.secret && !prose_field(&field.name)
                        })
                        .and_then(|value| literal_default(&field.ty, value))
                        .or_else(|| self.value(&field.ty, field_sample, next))?;
                    values.push((&field.name, value));
                }
                if sample.local {
                    // Runtime state uses ABI field order for record projection.
                    Some(
                        values
                            .into_iter()
                            .map(|(_, value)| value)
                            .collect::<Vec<_>>()
                            .into(),
                    )
                } else {
                    Some(
                        values
                            .into_iter()
                            .map(|(name, value)| (name.as_str().into(), value))
                            .collect::<BTreeMap<_, _>>()
                            .into(),
                    )
                }
            }
            TypeShape::Enum(cases) => {
                let row = sample.row.unwrap_or_default();
                let selected = if sample.key {
                    cases
                        .iter()
                        .enumerate()
                        .filter(|(_, case)| case.payload.is_none())
                        .nth(row)
                } else {
                    row.checked_rem(cases.len())
                        .and_then(|ordinal| cases.get(ordinal).map(|case| (ordinal, case)))
                };
                let Some((ordinal, case)) = selected else {
                    return self.skip("finite key domain limits the fixture row count");
                };
                let tag = UiValue::U64(ordinal as u64);
                match &case.payload {
                    Some(shape) => self
                        .value(shape, sample, next)
                        .map(|value| vec![tag, value].into()),
                    None => Some(tag),
                }
            }
            TypeShape::RichText if sample.local => {
                let span: UiValue = vec![
                    self.text(sample, 1),
                    UiValue::Null,
                    UiValue::Null,
                    UiValue::Null,
                ]
                .into();
                Some(vec![span].into())
            }
            TypeShape::RichText => self.skip("rich text requires authored spans"),
            TypeShape::Unsupported(reason) => self.skip(reason),
        }
    }

    fn scalar(&mut self, kind: ValueKind, sample: Sample<'_>) -> Option<UiValue> {
        let ordinal = sample.row.map_or(1, |row| row as u32 + 1);
        let empty = self.variant == StressVariant::Empty;
        let magnitude = match self.variant {
            StressVariant::Empty => 0.0,
            StressVariant::Overflow => 1.0,
            _ => 0.625,
        };
        Some(match kind {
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
            ValueKind::Length => UiValue::Length(Length::Px(96.0 * magnitude as f32)),
            ValueKind::Color => Color::from_srgb8(74, 109, 192, 255).into(),
            ValueKind::Str => self.text(sample, ordinal),
            _ => return self.skip("scalar needs an authored fixture"),
        })
    }

    fn text(&self, sample: Sample<'_>, ordinal: u32) -> UiValue {
        if sample.key {
            return format!("stress-row-{ordinal:04}").into();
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

fn place_leaf(expr: ast::Expr) -> Option<(String, bool)> {
    match expr {
        ast::Expr::Name(expr) => Some((name(expr.name()?).rsplit("::").next()?.to_owned(), false)),
        ast::Expr::Field(expr) => Some((expr.member()?.text().to_owned(), true)),
        ast::Expr::Group(expr) => place_leaf(ast::child(expr.syntax())?),
        _ => None,
    }
}

fn literal_default(shape: &TypeShape, value: &ast::Expr) -> Option<UiValue> {
    let source = value.syntax().text().trim();
    if source == "null" && matches!(shape, TypeShape::Nullable(_)) {
        return Some(UiValue::Null);
    }
    match shape.base() {
        TypeShape::Enum(cases) => {
            let case = source.strip_prefix('.')?;
            let index = cases
                .iter()
                .position(|entry| entry.name == case && entry.payload.is_none())?;
            Some(UiValue::U64(index as u64))
        }
        TypeShape::Scalar(kind) => Some(match kind {
            ValueKind::Str => decode_string_literal(source)?.into(),
            ValueKind::Color => Color::from_hex(source)?.into(),
            ValueKind::Bool => UiValue::Bool(source.parse().ok()?),
            ValueKind::I64 => UiValue::I64(source.replace('_', "").parse().ok()?),
            ValueKind::U64 => UiValue::U64(
                source
                    .strip_suffix("u64")
                    .unwrap_or(source)
                    .replace('_', "")
                    .parse()
                    .ok()?,
            ),
            ValueKind::F64 => UiValue::F64(source.replace('_', "").parse().ok()?),
            ValueKind::Length => UiValue::Length(Length::Px(
                source.strip_suffix("px")?.replace('_', "").parse().ok()?,
            )),
            _ => return None,
        }),
        _ => None,
    }
}

fn prose_field(name: &str) -> bool {
    matches!(
        name,
        "label" | "title" | "text" | "message" | "description" | "detail" | "subtitle"
    )
}

fn key_name(name: &str) -> bool {
    matches!(name, "id" | "key" | "uuid" | "slug")
        || ["_id", "_key", "Id", "Key"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}
