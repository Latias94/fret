use std::fmt::Write;

use fret_data::{BlueprintNode, UiBlueprint};

use super::{Codec, OPTION, VALUE};
use crate::{Attributes, BindingPayload, BindingPayloadField};

pub(crate) struct Field<T> {
    pub source: String,
    pub ident: String,
    pub source_type: String,
    pub ty: T,
    pub attributes: Attributes,
}

pub(crate) enum Payload<T> {
    Unit,
    Tuple { ty: T, source_type: String },
    NamedFields(Vec<Field<T>>),
}

impl<T> Payload<T> {
    pub fn manifest(&self) -> BindingPayload
    where
        T: AsRef<str>,
    {
        match self {
            Self::Unit => BindingPayload::Unit,
            Self::Tuple { ty, source_type } => BindingPayload::Tuple {
                source_type: source_type.clone(),
                rust_type: ty.as_ref().to_owned(),
            },
            Self::NamedFields(fields) => BindingPayload::NamedFields(
                fields
                    .iter()
                    .map(|field| BindingPayloadField {
                        name: field.source.clone(),
                        source_type: field.source_type.clone(),
                        rust_type: field.ty.as_ref().to_owned(),
                    })
                    .collect(),
            ),
        }
    }

    pub fn render_variant(&self, out: &mut String, variant: &str)
    where
        T: AsRef<str>,
    {
        match self {
            Self::Unit => {
                let _ = writeln!(out, "    {variant},");
            }
            Self::Tuple { ty, .. } => {
                let _ = writeln!(out, "    {variant}({}),", ty.as_ref());
            }
            Self::NamedFields(fields) => {
                let _ = writeln!(out, "    {variant} {{");
                for field in fields {
                    field.attributes.render(out, "        ");
                    let _ = writeln!(out, "        {}: {},", field.ident, field.ty.as_ref());
                }
                out.push_str("    },\n");
            }
        }
    }
}

impl Payload<Codec> {
    pub fn signature(&self) -> Option<String> {
        match self {
            Self::Unit => None,
            Self::Tuple { ty, .. } => Some(ty.signature.clone()),
            Self::NamedFields(fields) => Some(format!(
                "{{{}}}",
                fields
                    .iter()
                    .map(|field| format!(
                        "{:?}={}:{}",
                        field.source, field.ident, field.ty.signature
                    ))
                    .collect::<Vec<_>>()
                    .join(", "),
            )),
        }
    }
}

impl<T> Field<T> {
    pub fn new(
        source: String,
        ident: String,
        ty: T,
        fallback: &str,
        blueprint: &UiBlueprint,
        node: Option<&BlueprintNode>,
    ) -> Self {
        Self {
            source,
            ident,
            source_type: authored_type(node).unwrap_or(fallback).to_owned(),
            ty,
            attributes: node
                .map_or_else(Attributes::default, |node| Attributes::new(blueprint, node)),
        }
    }
}

pub(super) fn authored_type(node: Option<&BlueprintNode>) -> Option<&str> {
    node?.prop("@type")?.as_str()
}

pub(crate) fn field_pattern(fields: &[Field<Codec>]) -> String {
    let bindings = fields
        .iter()
        .enumerate()
        .map(|(index, field)| format!("{}: field_{index}", field.ident))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{ {bindings} }}")
}

pub(crate) fn encode_fields(out: &mut String, fields: &[Field<Codec>], indent: &str, suffix: &str) {
    let _ = writeln!(
        out,
        "{indent}let fields = ::std::collections::BTreeMap::from(["
    );
    for (index, field) in fields.iter().enumerate() {
        let _ = writeln!(
            out,
            "{indent}    ({:?}.into(), {}(field_{index}){suffix}),",
            field.source,
            field.ty.encode(),
        );
    }
    let _ = writeln!(out, "{indent}]);");
}

pub(crate) fn decode_fields(
    out: &mut String,
    fields: &[Field<Codec>],
    constructor: &str,
    indent: &str,
) {
    let _ = writeln!(out, "{indent}let fields = value.as_object()?;");
    let _ = writeln!(
        out,
        "{indent}if fields.len() != {} {{ return {OPTION}::None; }}",
        fields.len()
    );
    let _ = writeln!(out, "{indent}{OPTION}::Some({constructor} {{");
    for field in fields {
        let _ = writeln!(
            out,
            "{indent}    {}: {}(fields.get({:?})?)?,",
            field.ident,
            field.ty.decode(),
            field.source
        );
    }
    let _ = writeln!(out, "{indent}}})");
}

pub(super) fn enum_object(case: &str, payload: &str) -> String {
    format!(
        "{OPTION}::Some({VALUE}::Object(::std::collections::BTreeMap::from([({case:?}.into(), {payload})]).into()))"
    )
}
