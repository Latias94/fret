use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write,
};

use fret_data::{
    UiBlueprint, ValueKind,
    schema::{Members, Type, TypeGraph, TypeId},
};

use crate::{Error, RustEdition, default_identifier, pascal_case, unique};

const VALUE: &str = "::fret_data::UiValue";
const STRING: &str = "::std::sync::Arc<::core::primitive::str>";
const KEY: &str = "::fret_data::reflect::SmolStr";
const OPTION: &str = "::core::option::Option";

#[derive(Clone, Debug)]
pub(super) struct Codec {
    pub rust: String,
    pub signature: String,
    index: usize,
}

impl Codec {
    pub fn encode(&self) -> String {
        format!("fret_encode_{}", self.index)
    }

    pub fn decode(&self) -> String {
        format!("fret_decode_{}", self.index)
    }
}

pub(super) struct Codecs<'a> {
    graph: &'a TypeGraph,
    edition: RustEdition,
    names: HashMap<TypeId, (String, String)>,
    used_names: BTreeMap<String, String>,
    manifest_types: BTreeMap<String, String>,
    type_signatures: BTreeMap<String, String>,
    codecs: HashMap<TypeId, Codec>,
    code: String,
    dynamic: bool,
    consensus: bool,
}

impl<'a> Codecs<'a> {
    pub fn new(graph: &'a TypeGraph, edition: RustEdition) -> Self {
        let used_names = [
            "Action",
            "Actions",
            "Assets",
            "Bindings",
            "Consensus",
            "Dependencies",
            "Locals",
            "Parts",
            "Paths",
            "PathWriter",
            "ReadKey",
            "ReadPath",
            "ReadSchemaPath",
            "Schema",
            "SchemaLocalPath",
            "SchemaPath",
            "Slots",
            "Templates",
            "Themes",
        ]
        .into_iter()
        .map(|name| (name.to_owned(), format!("generated {name}")))
        .collect();
        Self {
            graph,
            edition,
            names: HashMap::new(),
            used_names,
            manifest_types: BTreeMap::new(),
            type_signatures: BTreeMap::new(),
            codecs: HashMap::new(),
            code: String::new(),
            dynamic: false,
            consensus: false,
        }
    }

    pub fn source_types(&mut self, blueprint: &UiBlueprint) -> Result<(), Error> {
        let mut published = Vec::new();
        for node in &blueprint.declarations {
            if !matches!(node.tag.as_str(), "@enum" | "@struct") {
                continue;
            }
            let name = crate::canonical_name(blueprint, node).ok_or_else(|| {
                fret_data::BlueprintError::new(node.span, "missing linked type name")
            })?;
            let id = self.graph.declaration_type(node.span).ok_or_else(|| {
                fret_data::BlueprintError::new(node.span, "missing linked type declaration")
            })?;
            let mut source = name.into_owned();
            if !node.exported
                && node.span.file_id != 0
                && let Some(dependency) = blueprint.dependencies.get(node.span.file_id as usize)
            {
                source = format!("{}#{source}", dependency.uri);
            }
            let rust = pascal_case(&source);
            self.names.insert(id, (source, rust));
            if node.exported {
                published.push(id);
            }
        }
        for id in published {
            self.codec(id)?;
        }
        Ok(())
    }

    pub fn get(&self, id: TypeId) -> &Type {
        self.graph.get_type(id).expect("type ID from this graph")
    }

    pub fn codec(&mut self, id: TypeId) -> Result<Codec, Error> {
        if let Some(codec) = self.codecs.get(&id) {
            return Ok(codec.clone());
        }
        let (rust, encode, decode) = match self.get(id).clone() {
            Type::Scalar(_, kind) => self.scalar(kind),
            Type::Value => {
                self.dynamic = true;
                (
                    VALUE.to_owned(),
                    "fret_valid_wire_value(&value, 0).then_some(value)".to_owned(),
                    "fret_valid_wire_value(value, 0).then(|| value.clone())".to_owned(),
                )
            }
            Type::RowKey => (
                "::fret_data::ValueKey".to_owned(),
                format!(
                    "match value {{
                    ::fret_data::ValueKey::Str(value) => Some({VALUE}::Str(value)),
                    ::fret_data::ValueKey::I64(value) => Some({VALUE}::I64(value)),
                    ::fret_data::ValueKey::U64(value) => Some({VALUE}::U64(value)),
                    _ => None,
                }}"
                ),
                format!(
                    "match value {{
                    {VALUE}::Str(value) => Some(::fret_data::ValueKey::Str(value.clone())),
                    {VALUE}::I64(value) => Some(::fret_data::ValueKey::I64(*value)),
                    {VALUE}::U64(value) => Some(::fret_data::ValueKey::U64(*value)),
                    _ => None,
                }}"
                ),
            ),
            Type::List(item) => {
                let item = self.codec(item)?;
                (
                    format!("::std::vec::Vec<{}>", item.rust),
                    format!(
                        "let items: ::std::vec::Vec<_> = value.into_iter().map({}).collect::<Option<_>>()?;\nSome({VALUE}::List(items.into()))",
                        item.encode()
                    ),
                    format!("value.as_list()?.iter().map({}).collect()", item.decode()),
                )
            }
            Type::Map(item) => {
                let item = self.codec(item)?;
                (
                    format!("::std::collections::BTreeMap<{KEY}, {}>", item.rust),
                    format!(
                        "let fields: ::fret_data::value::UiObject = value.into_iter().map(|(key, value)| {{\n    if key == \"$u64\" {{ return None; }}\n    Some((key, {}(value)?))\n}}).collect::<Option<_>>()?;\nSome({VALUE}::Object(fields.into()))",
                        item.encode()
                    ),
                    format!(
                        "value.as_object()?.iter().map(|(key, value)| {{\n    if key == \"$u64\" {{ return None; }}\n    Some((key.clone(), {}(value)?))\n}}).collect()",
                        item.decode()
                    ),
                )
            }
            Type::Nullable(inner) => {
                let inner = self.codec(inner)?;
                (
                    format!("{OPTION}<{}>", inner.rust),
                    format!(
                        "match value {{\n    Some(value) => {}(value).filter(|value| value != &{VALUE}::Null),\n    None => Some({VALUE}::Null),\n}}",
                        inner.encode()
                    ),
                    format!(
                        "match value {{\n    {VALUE}::Null => Some(None),\n    value => {}(value).map(Some),\n}}",
                        inner.decode()
                    ),
                )
            }
            Type::Action(_) => scalar(ValueKind::Str),
            Type::Union(names) => {
                let labels = names
                    .iter()
                    .map(|name| format!("{name:?}"))
                    .collect::<Vec<_>>()
                    .join(" | ");
                (
                    STRING.to_owned(),
                    format!("matches!(value.as_ref(), {labels}).then_some({VALUE}::Str(value))"),
                    format!(
                        "let name = value.as_str()?;\nmatches!(name, {labels}).then(|| ::std::sync::Arc::from(name))"
                    ),
                )
            }
            Type::Nominal(_) => self.nominal(id)?,
            Type::Consensus(inner) => self.consensus(inner)?,
        };
        let codec = Codec {
            signature: self.signature(id, &rust),
            rust,
            index: self.codecs.len(),
        };
        let ty = &codec.rust;
        let encode_name = codec.encode();
        let decode_name = codec.decode();
        let _ = writeln!(
            self.code,
            "\n#[allow(dead_code)]\nfn {encode_name}(value: {ty}) -> {OPTION}<{VALUE}> {{"
        );
        indent(&mut self.code, &encode);
        let _ = writeln!(
            self.code,
            "}}\n\n#[allow(dead_code)]\nfn {decode_name}(value: &{VALUE}) -> {OPTION}<{ty}> {{"
        );
        indent(&mut self.code, &decode);
        self.code.push_str("}\n");
        if matches!(self.get(id), Type::Nominal(_)) {
            let _ = writeln!(
                self.code,
                "\n#[allow(dead_code)]\nimpl {ty} {{
    pub fn from_ui_value(value: &{VALUE}) -> {OPTION}<Self> {{
        {decode_name}(value)
    }}

    pub fn into_ui_value(self) -> {OPTION}<{VALUE}> {{
        {encode_name}(self)
    }}
}}"
            );
        }
        self.codecs.insert(id, codec.clone());
        Ok(codec)
    }

    fn signature(&self, id: TypeId, rust: &str) -> String {
        match self.get(id) {
            Type::Scalar(name, _) => format!("{name} ({rust})"),
            Type::List(inner) => format!("List<{}>", self.codecs[inner].signature),
            Type::Map(inner) => format!("Map<{}>", self.codecs[inner].signature),
            Type::Nullable(inner) => format!("{}?", self.codecs[inner].signature),
            Type::Consensus(inner) => format!("Consensus<{}>", self.codecs[inner].signature),
            Type::Union(labels) => format!("{labels:?} ({rust})"),
            Type::Nominal(_) => rust.to_owned(),
            _ => rust.to_owned(),
        }
    }

    pub fn manifest_types(&mut self) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
        (
            std::mem::take(&mut self.manifest_types),
            std::mem::take(&mut self.type_signatures),
        )
    }

    pub fn finish(mut self) -> String {
        if self.dynamic {
            self.code.push_str(DYNAMIC);
        }
        if self.consensus {
            self.code.push_str(CONSENSUS);
        }
        self.code
    }

    fn scalar(&mut self, kind: ValueKind) -> (String, String, String) {
        if matches!(kind, ValueKind::List | ValueKind::Object) {
            self.dynamic = true;
            let (ty, encode, decode) = scalar(kind);
            return (
                ty,
                format!(
                    "let value = {encode}?;\nfret_valid_wire_value(&value, 0).then_some(value)"
                ),
                format!("if !fret_valid_wire_value(value, 0) {{ return None; }}\n{decode}"),
            );
        }
        scalar(kind)
    }

    fn nominal(&mut self, id: TypeId) -> Result<(String, String, String), Error> {
        let (name, members) = self
            .graph
            .nominal_type(id)
            .expect("nominal index from this graph");
        let (source, rust) = self
            .names
            .get(&id)
            .cloned()
            .unwrap_or_else(|| (name.to_owned(), pascal_case(name)));
        if rust == "Self" {
            return Err(Error::InvalidIdentifier {
                kind: "type",
                name: source,
                identifier: rust,
            });
        }
        unique(&mut self.used_names, "type", &source, &rust)?;
        self.manifest_types.insert(source.clone(), rust.clone());
        match members.clone() {
            Members::Enum(cases) => {
                let mut used = Default::default();
                let cases = cases
                    .into_iter()
                    .map(|(name, payload)| {
                        let variant = pascal_case(&name);
                        unique(&mut used, "enum variant", &name, &variant)?;
                        if variant == "Self" {
                            return Err(Error::InvalidIdentifier {
                                kind: "enum variant",
                                name: name.to_string(),
                                identifier: variant,
                            });
                        }
                        let payload = payload.map(|id| self.codec(id)).transpose()?;
                        Ok((name, variant, payload))
                    })
                    .collect::<Result<Vec<_>, Error>>()?;
                let mut encode = String::from("match value {\n");
                let mut strings = String::new();
                let mut objects = String::new();
                let mut signature = format!("enum {rust}");
                self.declare("enum", &rust);
                for (name, variant, payload) in cases {
                    let _ = write!(signature, " {name:?}={variant}");
                    if let Some(payload) = payload {
                        let _ = write!(signature, "({})", payload.signature);
                        let _ = writeln!(self.code, "    {variant}({}),", payload.rust);
                        let _ = writeln!(
                            encode,
                            "    {rust}::{variant}(value) => Some({VALUE}::Object(::std::collections::BTreeMap::from([({name:?}.into(), {}(value)?)]).into())),",
                            payload.encode()
                        );
                        let _ = writeln!(
                            objects,
                            "            {name:?} => {}(value).map({rust}::{variant}),",
                            payload.decode()
                        );
                    } else {
                        let _ = writeln!(self.code, "    {variant},");
                        let _ = writeln!(
                            encode,
                            "    {rust}::{variant} => Some({VALUE}::from({name:?})),"
                        );
                        let _ = writeln!(strings, "        {name:?} => Some({rust}::{variant}),");
                    }
                }
                let mut decode = String::from("match value {\n");
                if !strings.is_empty() {
                    let _ = write!(
                        decode,
                        "    {VALUE}::Str(name) => match name.as_ref() {{\n{strings}        _ => None,\n    }},\n"
                    );
                }
                if !objects.is_empty() {
                    let _ = write!(
                        decode,
                        "    {VALUE}::Object(fields) if fields.len() == 1 => {{\n        let (name, value) = fields.first_key_value()?;\n        match name.as_str() {{\n{objects}            _ => None,\n        }}\n    }},\n"
                    );
                }
                self.code.push_str("}\n");
                encode.push('}');
                decode.push_str("    _ => None,\n}");
                self.type_signatures.insert(source, signature);
                Ok((rust, encode, decode))
            }
            Members::Struct(fields) => {
                let mut used = Default::default();
                let fields = fields
                    .into_iter()
                    .map(|(name, id, required)| {
                        let field = default_identifier(&name, self.edition);
                        unique(&mut used, "record field", &name, &field)?;
                        Ok((name, field, self.codec(id)?, required))
                    })
                    .collect::<Result<Vec<_>, Error>>()?;
                let mut encode = format!(
                    "let {}fields = ::fret_data::value::UiObject::new();\n",
                    if fields.is_empty() { "" } else { "mut " }
                );
                let mut decode = String::from("let fields = value.as_object()?;\n");
                if fields.is_empty() {
                    decode.push_str("if !fields.is_empty() { return None; }\n");
                } else {
                    let names = fields
                        .iter()
                        .map(|(name, ..)| format!("{name:?}"))
                        .collect::<Vec<_>>()
                        .join(" | ");
                    let _ = writeln!(
                        decode,
                        "if fields.keys().any(|key| !matches!(key.as_str(), {names})) {{ return None; }}"
                    );
                }
                let _ = writeln!(decode, "Some({rust} {{");
                let mut signature = format!("struct {rust}");
                self.declare("struct", &rust);
                for (name, field, codec, required) in fields {
                    let _ = write!(
                        signature,
                        " {name:?}={field}:{} required={required}",
                        codec.signature
                    );
                    let Codec { rust: ty, .. } = &codec;
                    let (encoder, decoder) = (codec.encode(), codec.decode());
                    if required {
                        let _ = writeln!(self.code, "    pub {field}: {ty},");
                        let _ = writeln!(
                            encode,
                            "fields.insert({name:?}.into(), {encoder}(value.{field})?);"
                        );
                        let _ = writeln!(decode, "    {field}: {decoder}(fields.get({name:?})?)?,");
                    } else {
                        let _ = writeln!(self.code, "    pub {field}: {OPTION}<{ty}>,");
                        let _ = writeln!(
                            encode,
                            "if let Some(value) = value.{field} {{\n    fields.insert({name:?}.into(), {encoder}(value)?);\n}}"
                        );
                        let _ = writeln!(
                            decode,
                            "    {field}: match fields.get({name:?}) {{\n        Some(value) => Some({decoder}(value)?),\n        None => None,\n    }},"
                        );
                    }
                }
                self.code.push_str("}\n");
                let _ = write!(encode, "Some({VALUE}::Object(fields.into()))");
                decode.push_str("})");
                self.type_signatures.insert(source, signature);
                Ok((rust, encode, decode))
            }
        }
    }

    fn declare(&mut self, kind: &str, rust: &str) {
        let _ = writeln!(
            self.code,
            "\n#[derive(::core::fmt::Debug, ::core::clone::Clone, ::core::cmp::PartialEq)]\npub {kind} {rust} {{"
        );
    }

    fn consensus(&mut self, inner: TypeId) -> Result<(String, String, String), Error> {
        self.consensus = true;
        let inner = self.codec(inner)?;
        Ok((
            format!("Consensus<{}>", inner.rust),
            format!("match value {{
    Consensus::Same(value) => {{
        let value = {}(value)?;
        if value == {VALUE}::Null {{ return None; }}
        Some({VALUE}::Object(::std::collections::BTreeMap::from([(\"Same\".into(), value)]).into()))
    }}
    Consensus::SameNull => Some({VALUE}::from(\"SameNull\")),
    Consensus::Mixed => Some({VALUE}::from(\"Mixed\")),
    Consensus::Unavailable(reason) => Some({VALUE}::Object(::std::collections::BTreeMap::from([(\"Unavailable\".into(), {VALUE}::Str(reason))]).into())),
}}", inner.encode()),
            format!("match value {{
    {VALUE}::Str(name) => match name.as_ref() {{
        \"SameNull\" => Some(Consensus::SameNull),
        \"Mixed\" => Some(Consensus::Mixed),
        _ => None,
    }},
    {VALUE}::Object(fields) if fields.len() == 1 => {{
        let (name, value) = fields.first_key_value()?;
        match name.as_str() {{
            \"Same\" if value != &{VALUE}::Null => {}(value).map(Consensus::Same),
            \"Unavailable\" => Some(Consensus::Unavailable(value.as_str()?.into())),
            _ => None,
        }}
    }}
    _ => None,
}}", inner.decode()),
        ))
    }
}

pub(super) fn scalar_rust(kind: ValueKind) -> &'static str {
    match kind {
        ValueKind::Bool => "::core::primitive::bool",
        ValueKind::I64 => "::core::primitive::i64",
        ValueKind::U64 => "::core::primitive::u64",
        ValueKind::F64 => "::core::primitive::f64",
        ValueKind::Str => STRING,
        ValueKind::Vec2 => "[::core::primitive::f32; 2]",
        ValueKind::Vec3 => "[::core::primitive::f32; 3]",
        ValueKind::Vec4 => "[::core::primitive::f32; 4]",
        ValueKind::Color => "::fret_render::Color",
        ValueKind::Length => "::fret_core::layout::Length",
        ValueKind::Texture => "::fret_render::TextureId",
        ValueKind::Null => "()",
        ValueKind::List => "::std::sync::Arc<[::fret_data::UiValue]>",
        ValueKind::Object => "::std::sync::Arc<::fret_data::value::UiObject>",
    }
}

fn scalar(kind: ValueKind) -> (String, String, String) {
    let ty = scalar_rust(kind);
    let codec = format!("<{ty} as ::fret_data::UiValueCodec>");
    let (encode, decode) = match kind {
        ValueKind::F64 => (
            format!("value.is_finite().then_some({VALUE}::F64(value))"),
            format!(
                "match value {{\n    {VALUE}::F64(value) if value.is_finite() => Some(*value),\n    {VALUE}::I64(value) if value.unsigned_abs() <= 1 << 53 => Some(*value as f64),\n    _ => None,\n}}"
            ),
        ),
        ValueKind::Length => (
            format!("let value = {codec}::encode(value)?;\nvalue.length().map(|_| value)"),
            format!("if matches!(value, {VALUE}::Length(_)) {{ value.length() }} else {{ None }}"),
        ),
        ValueKind::Vec2 | ValueKind::Vec3 | ValueKind::Vec4 | ValueKind::Color => {
            let channels = if kind == ValueKind::Color {
                "value.to_array()"
            } else {
                "value"
            };
            let finite = format!("{channels}.iter().all(|channel| channel.is_finite())");
            (
                format!("if !{finite} {{ return None; }}\n{codec}::encode(value)"),
                format!("let value = {codec}::decode(value)?;\n{finite}.then_some(value)"),
            )
        }
        _ => (
            format!("{codec}::encode(value)"),
            format!("{codec}::decode(value)"),
        ),
    };
    (ty.to_owned(), encode, decode)
}

fn indent(out: &mut String, source: &str) {
    for line in source.lines() {
        let _ = writeln!(out, "    {}", line.trim_end());
    }
}

const DYNAMIC: &str = r#"
fn fret_valid_wire_value(value: &::fret_data::UiValue, depth: usize) -> bool {
    use ::fret_data::UiValue;
    depth < 126 && match value {
        UiValue::List(values) => values.iter().all(|value| fret_valid_wire_value(value, depth + 1)),
        UiValue::Object(fields) => fields.iter().all(|(key, value)| key != "$u64" && fret_valid_wire_value(value, depth + 1)),
        UiValue::Null | UiValue::Bool(_) | UiValue::I64(_) | UiValue::U64(_) | UiValue::Str(_) => true,
        UiValue::F64(value) => value.is_finite(),
        _ => false,
    }
}
"#;

const CONSENSUS: &str = r#"
#[derive(::core::fmt::Debug, ::core::clone::Clone, ::core::cmp::PartialEq)]
pub enum Consensus<T> {
    Same(T),
    SameNull,
    Mixed,
    Unavailable(::std::sync::Arc<::core::primitive::str>),
}
"#;
