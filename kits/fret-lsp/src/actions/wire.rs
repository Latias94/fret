use std::{collections::HashSet, fmt::Write as _};

use fret_data::{
    ActionWireEnvelope, ValueKind,
    schema::{Members, Type, TypeGraph, TypeId},
};
use fret_syntax::ast::{self, AstNode, TypeExpr};
use fret_tooling::semantic::{DocumentIndex, ReferenceKind, SymbolSite};
use serde_json::{Value, json};

use crate::{
    index::Index,
    project::LinkedDocument,
    syntax::{bytes, path, spelling},
};

use super::{Field, Payload, Signature, reference, underlying_type};

impl Signature<'_> {
    pub(crate) fn wire_documentation(
        &self,
        index: &Index,
        linked: Option<&LinkedDocument>,
    ) -> String {
        let ty = self.linked_type(linked);
        let action = json!(self.host_id);
        let mut budget = 64;
        let draft_value =
            |node, budget: &mut usize| authored_value(index, self.document, node, budget);
        let (variant, shape, example) = match &self.payload {
            Payload::Absent => ("NoPayload", r#""absent""#.to_owned(), Some(json!("absent"))),
            Payload::Value(node) => {
                let value = if let Some((graph, id)) = ty {
                    linked_value(graph, id, &mut budget)
                } else {
                    draft_value(node, &mut budget)
                };
                (
                    "Payload(value)",
                    format!(r#"{{"value": <{}>}}"#, spelling(node.syntax()).0),
                    value.map(|value| json!({"value": value})),
                )
            }
            Payload::Fields(fields) => {
                let shape = fields
                    .iter()
                    .map(|field| {
                        format!("{}: <{}>", json!(field.name), spelling(field.ty.syntax()).0)
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let values = if let Some((graph, id)) = ty {
                    linked_value(graph, id, &mut budget)
                } else {
                    fields
                        .iter()
                        .map(|field| {
                            Some((field.name.clone(), draft_value(&field.ty, &mut budget)?))
                        })
                        .collect::<Option<serde_json::Map<_, _>>>()
                        .map(Value::Object)
                };
                (
                    "Fields",
                    format!(r#"{{"fields": {{{shape}}}}}"#),
                    values.map(|values| json!({"fields": values})),
                )
            }
        };
        let example =
            example.map(|payload| format!(r#"{{"action":{action},"payload":{payload}}}"#));
        let qualifier = if ty.is_some() { "" } else { "Declared " };
        let mut doc = format!("{qualifier}`ActionWireEnvelope` · `{variant}`\n\n");
        if let Some(example) = example.filter(|json| {
            linked.is_none_or(|linked| {
                ActionWireEnvelope::from_json_with_schema(json, &linked.module).is_ok()
            })
        }) {
            let _ = write!(doc, "```json\n{example}\n```");
        } else {
            let _ = write!(
                doc,
                "```text\n{{\"action\":{action},\"payload\":{shape}}}\n```"
            );
        }
        match &self.payload {
            Payload::Absent => doc.push_str(
                "\n\nEmpty parentheses send `NoPayload`. Explicit null requires a value payload.",
            ),
            Payload::Value(node) if self.value_permits_null(index, linked, node) => {
                doc.push_str("\n\nExplicit null sends `Payload(Null)` using `{\"value\":null}`.");
            }
            Payload::Fields(_) => {
                doc.push_str("\n\nEvery declared field is required, including nullable fields.")
            }
            Payload::Value(_) => {}
        }
        if let Some((graph, id)) = ty {
            WireNotes::linked(graph, id).append(&mut doc);
        } else {
            let mut notes = WireNotes::default();
            match &self.payload {
                Payload::Absent => {}
                Payload::Value(node) => notes.authored(index, self.document, node, 0),
                Payload::Fields(fields) => {
                    for field in fields {
                        notes.authored(index, self.document, &field.ty, 0);
                    }
                }
            }
            notes.append(&mut doc);
        }
        doc
    }

    pub(crate) fn field_documentation(
        &self,
        index: &Index,
        linked: Option<&LinkedDocument>,
        field: &Field,
    ) -> String {
        let mut doc = format!(
            "Field `{}` in the `payload.fields` object of `ActionWireEnvelope` for `{}`.",
            field.name, self.host_id
        );
        if let Some((graph, id)) = self.linked_type(linked)
            && let Some(Type::PayloadFields(fields)) = graph.get_type(id)
            && let Some((_, ty)) = fields.iter().find(|(name, _)| name.as_str() == field.name)
        {
            WireNotes::linked(graph, *ty).append(&mut doc);
        } else {
            let mut notes = WireNotes::default();
            notes.authored(index, self.document, &field.ty, 0);
            notes.append(&mut doc);
        }
        doc
    }

    pub(crate) fn value_permits_null(
        &self,
        index: &Index,
        linked: Option<&LinkedDocument>,
        ty: &TypeExpr,
    ) -> bool {
        self.linked_type(linked).map_or_else(
            || self.permits_null(index, ty),
            |(graph, id)| {
                matches!(
                    graph.get_type(id),
                    Some(Type::Nullable(_) | Type::Value | Type::Scalar(_, ValueKind::Null))
                )
            },
        )
    }

    fn linked_type<'a>(
        &self,
        linked: Option<&'a LinkedDocument>,
    ) -> Option<(&'a TypeGraph, TypeId)> {
        let linked = linked?;
        let id = linked.declaration_type(self.document.uri(), bytes(self.declaration.range()))?;
        Some((linked.module.type_graph(), id))
    }
}

fn linked_value(graph: &TypeGraph, id: TypeId, budget: &mut usize) -> Option<Value> {
    *budget = budget.checked_sub(1)?;
    let value = |ty, budget: &mut usize| linked_value(graph, ty, budget);
    Some(match graph.get_type(id)? {
        Type::Value | Type::Nullable(_) => Value::Null,
        Type::Scalar(_, kind) => match kind {
            ValueKind::Null => Value::Null,
            ValueKind::Bool => json!(true),
            ValueKind::I64 => json!(0),
            ValueKind::U64 => unsigned(),
            ValueKind::F64 => json!(0.0),
            ValueKind::Str => json!("text"),
            ValueKind::Length => json!("180px"),
            ValueKind::List => json!([]),
            ValueKind::Object => json!({}),
            _ => return None,
        },
        Type::RowKey => unsigned(),
        Type::Auto | Type::Size | Type::TrackSize => json!("auto"),
        Type::List(ty) => Value::Array(value(*ty, budget).into_iter().collect()),
        Type::PayloadFields(fields) | Type::Record(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, ty)| Some((key.to_string(), value(*ty, budget)?)))
                .collect::<Option<_>>()?,
        ),
        Type::Union(variants) => json!(variants.first()?.as_str()),
        Type::Nominal(_) => match graph.nominal_type(id)?.1 {
            Members::Enum(cases) => {
                let (case, ty) = cases.first()?;
                if let Some(ty) = ty {
                    let mut example = value(*ty, budget)?;
                    if matches!(graph.get_type(*ty), Some(Type::PayloadFields(_))) {
                        example = json!({"fields": example});
                    }
                    json!({(case.as_str()): example})
                } else {
                    json!(case.as_str())
                }
            }
            Members::Struct(fields) => Value::Object(
                fields
                    .iter()
                    .filter(|(_, _, required)| *required)
                    .map(|(key, ty, _)| Some((key.to_string(), value(*ty, budget)?)))
                    .collect::<Option<_>>()?,
            ),
            Members::Tagged(..) => return None,
        },
        _ => return None,
    })
}

fn authored_value(
    index: &Index,
    document: &DocumentIndex,
    ty: &TypeExpr,
    budget: &mut usize,
) -> Option<Value> {
    *budget = budget.checked_sub(1)?;
    let (document, ty, nullable) = underlying_type(index, document, ty.clone());
    if nullable {
        return Some(Value::Null);
    }
    let name = ty.name()?;
    let kind = path(&name);
    Some(match kind.as_str() {
        "Bool" => json!(true),
        "Int" => json!(0),
        "Number" | "Ratio" => json!(0.0),
        "u64" | "RowKey" => unsigned(),
        "String" => json!("text"),
        "Length" | "Size" | "TrackSize" => json!("180px"),
        "List" => {
            let item = ty.arguments()?.types().next()?;
            Value::Array(
                authored_value(index, document, &item, budget)
                    .into_iter()
                    .collect(),
            )
        }
        _ if ty.arguments().is_none() => {
            let site = nominal(index, document, &name)?;
            let declaration = site.syntax()?;
            if let Some(enumeration) = ast::Enum::cast(declaration.clone()) {
                let case = enumeration.cases().next()?;
                let label = path(&case.name()?);
                let Some(payload) = case.payload() else {
                    return Some(json!(label));
                };
                let value = if let Some(ty) = payload.positional() {
                    authored_value(index, site.index, &ty, budget)?
                } else {
                    let fields = payload
                        .fields()
                        .map(|field| {
                            let key = field.key()?.identifier()?.text().to_owned();
                            let value =
                                authored_value(index, site.index, &field.type_expr()?, budget)?;
                            Some((key, value))
                        })
                        .collect::<Option<serde_json::Map<_, _>>>()?;
                    json!({"fields": fields})
                };
                json!({(label): value})
            } else {
                let record = ast::Struct::cast(declaration)?;
                Value::Object(
                    record
                        .fields()
                        .filter(|field| field.default_value().is_none())
                        .map(|field| {
                            let key = field.key()?.identifier()?.text().to_owned();
                            let value =
                                authored_value(index, site.index, &field.type_expr()?, budget)?;
                            Some((key, value))
                        })
                        .collect::<Option<_>>()?,
                )
            }
        }
        _ => return None,
    })
}

fn unsigned() -> Value {
    json!({"$u64": "18446744073709551615"})
}

fn nominal<'a>(
    index: &'a Index,
    document: &'a DocumentIndex,
    name: &ast::Name,
) -> Option<SymbolSite<'a>> {
    let reference = reference(document, name, ReferenceKind::Type)?;
    index
        .resolve_reference(document, reference)
        .map(|(site, _)| site)
}

#[derive(Default)]
struct WireNotes {
    unsigned: bool,
    signed: bool,
    enumeration: bool,
}

impl WireNotes {
    fn linked(graph: &TypeGraph, root: TypeId) -> Self {
        let mut notes = Self::default();
        let mut seen = HashSet::new();
        let mut pending = vec![root];
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            match graph.get_type(id) {
                Some(Type::Scalar(_, kind)) => {
                    notes.unsigned |=
                        matches!(kind, ValueKind::U64 | ValueKind::List | ValueKind::Object);
                    notes.signed |= *kind == ValueKind::I64;
                }
                Some(Type::Value | Type::RowKey) => {
                    notes.unsigned = true;
                    notes.signed = true;
                }
                Some(Type::Nullable(ty) | Type::List(ty)) => pending.push(*ty),
                Some(Type::PayloadFields(fields) | Type::Record(fields)) => {
                    pending.extend(fields.iter().map(|(_, ty)| *ty))
                }
                Some(Type::Nominal(_)) => {
                    match graph.nominal_type(id).map(|(_, members)| members) {
                        Some(Members::Struct(fields)) => {
                            pending.extend(fields.iter().map(|(_, ty, _)| *ty))
                        }
                        Some(Members::Enum(cases)) => {
                            notes.enumeration = true;
                            pending.extend(cases.iter().filter_map(|(_, ty)| *ty));
                        }
                        Some(Members::Tagged(_, cases)) => {
                            pending.extend(cases.iter().map(|(_, ty)| *ty))
                        }
                        None => {}
                    }
                }
                _ => {}
            }
        }
        notes
    }

    fn authored(&mut self, index: &Index, document: &DocumentIndex, ty: &TypeExpr, depth: usize) {
        if depth >= 32 {
            return;
        }
        let (document, ty, _) = underlying_type(index, document, ty.clone());
        let Some(name) = ty.name() else { return };
        match path(&name).as_str() {
            "u64" | "RowKey" => self.unsigned = true,
            "Int" => self.signed = true,
            "List" => {
                if let Some(item) = ty.arguments().and_then(|args| args.types().next()) {
                    self.authored(index, document, &item, depth + 1);
                }
            }
            _ => {
                self.enumeration |= nominal(index, document, &name).is_some_and(|site| {
                    site.symbol().kind == fret_tooling::semantic::SymbolKind::Enum
                });
            }
        }
    }

    fn append(&self, doc: &mut String) {
        if self.unsigned {
            let _ = write!(
                doc,
                "\n\n`u64` uses a canonical decimal string inside `{}`. The digits must be `0` or start with `1`–`9` and fit in 64 bits.",
                unsigned()
            );
        }
        if self.signed {
            doc.push_str("\n\n`Int` uses an exact signed decimal JSON number. Web and WASM hosts need lossless parsing for integers outside `[-9007199254740991, 9007199254740991]`.");
        }
        if self.enumeration {
            doc.push_str("\n\nAn enum case uses `\"Case\"`, `{\"Case\":value}` or `{\"Case\":{\"fields\":{…}}}` according to its declaration.");
        }
    }
}
