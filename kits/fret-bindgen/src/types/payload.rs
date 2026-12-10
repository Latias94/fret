use std::fmt::Write;

use super::{Codec, OPTION, VALUE};
use crate::{BindingPayload, BindingPayloadField};

pub(crate) struct Field<T> {
    pub source: String,
    pub ident: String,
    pub source_type: String,
    pub ty: T,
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
    let len = fields.len();
    let _ = writeln!(
        out,
        "{indent}let field = |index: usize, name: &str| match value {{"
    );
    let _ = writeln!(
        out,
        "{indent}    {VALUE}::List(fields) if fields.len() == {len} => fields.get(index),"
    );
    let _ = writeln!(
        out,
        "{indent}    {VALUE}::Object(fields) if fields.len() == {len} => fields.get(name),"
    );
    let _ = writeln!(out, "{indent}    _ => {OPTION}::None,\n{indent}}};");
    let _ = writeln!(out, "{indent}{OPTION}::Some({constructor} {{");
    for (index, field) in fields.iter().enumerate() {
        let _ = writeln!(
            out,
            "{indent}    {}: {}(field({index}, {:?})?)?,",
            field.ident,
            field.ty.decode(),
            field.source
        );
    }
    let _ = writeln!(out, "{indent}}})");
}
