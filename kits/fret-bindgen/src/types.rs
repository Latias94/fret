use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

use fret_data::{ValueKind, patch::CompiledModule, runtime::FretBundle};

use crate::{BindingManifest, Error, RustEdition, default_identifier, type_identifier, unique};

pub(crate) mod payload;

use payload::{Field, Payload, decode_fields, field_pattern};

const VALUE: &str = "::fret_data::UiValue";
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

impl AsRef<str> for Codec {
    fn as_ref(&self) -> &str {
        &self.rust
    }
}

pub(super) struct Codecs<'a> {
    compiled: &'a CompiledModule,
    bundle: &'a FretBundle,
    edition: RustEdition,
    names: BTreeSet<String>,
    types: BTreeMap<u16, Codec>,
    signatures: BTreeMap<String, String>,
    code: String,
}

impl<'a> Codecs<'a> {
    pub fn new(compiled: &'a CompiledModule, bundle: &'a FretBundle, edition: RustEdition) -> Self {
        Self {
            compiled,
            bundle,
            edition,
            names: [
                "Action",
                "Actions",
                "Bindings",
                "Entries",
                "EntryPort",
                "EntryPortKind",
                "HostSchemaHash",
                "Paths",
                "PathWriter",
                "ReadKey",
                "ReadSchemaPath",
                "SchemaMismatch",
                "SchemaPath",
                "ViewModel",
                "ViewModelState",
                "ViewModelSyncError",
                "VirtualSliceOracle",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            types: BTreeMap::new(),
            signatures: BTreeMap::new(),
            code: String::new(),
        }
    }

    pub fn finish(self, manifest: &mut BindingManifest) -> String {
        manifest.type_signatures = self.signatures;
        self.code
    }

    pub fn scalar_kind(&self, id: u16) -> Option<ValueKind> {
        let view = self.compiled.bundle_host_type(id)?;
        if view.nonnull.is_some() {
            return None;
        }
        view.scalar.or(match id {
            6 | 20 => Some(ValueKind::Length),
            9 => Some(ValueKind::Color),
            14 | 16..=19 => Some(ValueKind::U64),
            _ => None,
        })
    }

    pub fn payload(&mut self, ty: Option<u16>, hint: &str) -> Result<Payload<Codec>, Error> {
        let Some(id) = ty else {
            return Ok(Payload::Unit);
        };
        let view = self
            .compiled
            .bundle_host_type(id)
            .ok_or(Error::InvalidHostMetadata("payload type"))?;
        if let Some((fields, true)) = view.fields()
            && view.nonnull.is_none()
        {
            return self.fields(fields, hint).map(Payload::NamedFields);
        }
        let ty = self.codec(id, hint)?;
        let source_type = ty.signature.clone();
        Ok(Payload::Tuple { ty, source_type })
    }

    pub fn codec(&mut self, id: u16, hint: &str) -> Result<Codec, Error> {
        if let Some(codec) = self.types.get(&id) {
            return Ok(codec.clone());
        }
        let view = self
            .compiled
            .bundle_host_type(id)
            .ok_or(Error::InvalidHostMetadata("public type"))?;
        if let Some(base) = view.nonnull {
            let inner = self.codec(base, hint)?;
            let rust = format!("{OPTION}<{}>", inner.rust);
            let signature = format!("{}?", inner.signature);
            let encode = format!(
                "match value {{\n    Some(value) => {}(value),\n    None => Some({VALUE}::Null),\n}}",
                inner.encode(),
            );
            let decode = format!(
                "match value {{\n    {VALUE}::Null => Some(None),\n    value => {}(value).map(Some),\n}}",
                inner.decode(),
            );
            return Ok(self.emit(id, rust, signature, &encode, &decode));
        }
        if let Some(kind) = self.scalar_kind(id) {
            let rust = scalar_rust(kind);
            let signature = primitive_name(id);
            let codec = format!("<{rust} as ::fret_data::UiValueCodec>");
            let (encode, decode) = if id == 4 {
                (
                    format!(
                        "(value.is_finite() && (0.0..=1.0).contains(&value)).then_some({VALUE}::F64(value))"
                    ),
                    format!(
                        "match value {{\n    {VALUE}::F64(value) if value.is_finite() && (0.0..=1.0).contains(value) => Some(*value),\n    {VALUE}::I64(value @ 0..=1) => Some(*value as f64),\n    _ => None,\n}}"
                    ),
                )
            } else if id == 5 {
                (
                    format!("(value.is_finite() && value >= 0.0).then_some({VALUE}::F64(value))"),
                    format!(
                        "match value {{\n    {VALUE}::F64(value) if value.is_finite() && *value >= 0.0 => Some(*value),\n    {VALUE}::I64(value) if *value >= 0 && value.unsigned_abs() <= 1 << 53 => Some(*value as f64),\n    _ => None,\n}}"
                    ),
                )
            } else if kind == ValueKind::F64 {
                (
                    format!("value.is_finite().then_some({VALUE}::F64(value))"),
                    format!(
                        "match value {{\n    {VALUE}::F64(value) if value.is_finite() => Some(*value),\n    {VALUE}::I64(value) if value.unsigned_abs() <= 1 << 53 => Some(*value as f64),\n    _ => None,\n}}"
                    ),
                )
            } else {
                (
                    format!("{codec}::encode(value)"),
                    format!("{codec}::decode(value)"),
                )
            };
            return Ok(self.emit(id, rust.to_owned(), signature.to_owned(), &encode, &decode));
        }
        if let Some((authored, cases)) = view.cases() {
            let source = authored
                .rsplit("::")
                .next()
                .filter(|name| !name.is_empty())
                .unwrap_or(hint);
            let name = self.nominal_name(source);
            let codec = self.reserve(id, name.clone(), name.clone());
            self.render_enum(&codec, cases)?;
            return Ok(codec);
        }
        if let Some(list_id) = view.virtual_adapter_list() {
            let elem_id = self
                .compiled
                .bundle_host_type(list_id)
                .and_then(|list| list.element())
                .ok_or(Error::InvalidHostMetadata("virtual adapter element"))?;
            let elem_hint = self
                .compiled
                .bundle_host_type(elem_id)
                .and_then(|elem| {
                    elem.name()
                        .and_then(|name| name.rsplit("::").next())
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| hint.to_owned());
            let elem = self.codec(elem_id, &elem_hint)?;
            return Ok(self.emit(
                id,
                VALUE.to_owned(),
                format!("VirtualAdapter<{}>", elem.signature),
                "Some(value)",
                "Some(value.clone())",
            ));
        }
        if let Some((fields, _)) = view.fields() {
            let name = self.nominal_name(hint);
            let codec = self.reserve(id, name.clone(), name);
            self.render_record(&codec, fields)?;
            return Ok(codec);
        }
        if let Some(element) = view.element() {
            let elem = self.codec(element, hint)?;
            let rust = format!("::std::vec::Vec<{}>", elem.rust);
            let signature = format!("List<{}>", elem.signature);
            let encode = format!(
                "let values = value.into_iter().map({}).collect::<{OPTION}<::std::vec::Vec<_>>>()?;\nSome({VALUE}::List(values.into()))",
                elem.encode(),
            );
            let decode = format!(
                "let {VALUE}::List(values) = value else {{ return None }};\nvalues.iter().map({}).collect()",
                elem.decode()
            );
            return Ok(self.emit(id, rust, signature, &encode, &decode));
        }
        if let Some(count) = self.bundle.child_count(id) {
            let mut codecs = Vec::with_capacity(count.into());
            for slot in 0..count {
                let child = self
                    .bundle
                    .child_type(id, slot)
                    .ok_or(Error::InvalidHostMetadata("tuple"))?;
                codecs.push(self.codec(child, &format!("{hint}_{slot}"))?);
            }
            let mut rust = String::from("(");
            let mut signature = String::from("(");
            let mut encode = String::from("Some(");
            let _ = write!(encode, "{VALUE}::List([");
            let mut decode = format!(
                "let {VALUE}::List(fields) = value else {{ return None }};\nif fields.len() != {count} {{ return None; }}\nSome(("
            );
            for (index, child) in codecs.iter().enumerate() {
                let _ = write!(rust, "{}, ", child.rust);
                let _ = write!(signature, "{}, ", child.signature);
                let _ = write!(encode, "{}(value.{index})?, ", child.encode());
                let _ = write!(decode, "{}(&fields[{index}])?, ", child.decode());
            }
            rust.push(')');
            signature.push(')');
            encode.push_str("].into()))");
            decode.push_str("))");
            return Ok(self.emit(id, rust, signature, &encode, &decode));
        }
        Ok(self.emit(
            id,
            VALUE.to_owned(),
            primitive_name(id).to_owned(),
            "Some(value)",
            "Some(value.clone())",
        ))
    }

    fn nominal_name(&mut self, hint: &str) -> String {
        let base = type_identifier(hint);
        if self.names.insert(base.clone()) {
            return base;
        }
        (2..)
            .map(|suffix| format!("{base}{suffix}"))
            .find(|name| self.names.insert(name.clone()))
            .expect("finite set of Rust names")
    }

    fn reserve(&mut self, id: u16, rust: String, signature: String) -> Codec {
        let codec = Codec {
            rust,
            signature,
            index: self.types.len(),
        };
        self.types.insert(id, codec.clone());
        codec
    }

    fn emit(
        &mut self,
        id: u16,
        rust: String,
        signature: String,
        encode: &str,
        decode: &str,
    ) -> Codec {
        if let Some(codec) = self.types.get(&id) {
            return codec.clone();
        }
        let codec = self.reserve(id, rust, signature);
        self.render_codec(&codec, encode, decode);
        codec
    }

    fn render_codec(&mut self, codec: &Codec, encode: &str, decode: &str) {
        let Codec { rust, .. } = codec;
        for (name, input, output, body) in [
            (codec.encode(), rust.clone(), VALUE, encode),
            (codec.decode(), format!("&{VALUE}"), rust.as_str(), decode),
        ] {
            let _ = writeln!(
                self.code,
                "\n#[allow(dead_code)]\nfn {name}(value: {input}) -> {OPTION}<{output}> {{"
            );
            for line in body.lines() {
                let _ = writeln!(self.code, "    {line}");
            }
            self.code.push_str("}\n");
        }
    }

    fn fields(
        &mut self,
        fields: &[(String, Option<u16>)],
        hint: &str,
    ) -> Result<Vec<Field<Codec>>, Error> {
        let mut names = BTreeMap::new();
        fields
            .iter()
            .map(|(source, ty)| {
                let ident = default_identifier(source, self.edition);
                unique(&mut names, "field", source, &ident)?;
                let id = ty.ok_or(Error::InvalidHostMetadata("record field"))?;
                let ty = self.codec(id, &format!("{hint}_{source}"))?;
                let source_type = ty.signature.clone();
                Ok(Field {
                    source: source.clone(),
                    ident,
                    source_type,
                    ty,
                })
            })
            .collect()
    }

    fn render_record(
        &mut self,
        codec: &Codec,
        members: &[(String, Option<u16>)],
    ) -> Result<(), Error> {
        let rust = &codec.rust;
        let fields = self.fields(members, rust)?;
        let mut signature = String::new();
        let _ = writeln!(
            self.code,
            "\n#[derive(Debug, Clone, PartialEq)]\npub struct {rust} {{"
        );
        let mut encode = format!("Some({VALUE}::List([");
        for field in &fields {
            let _ = writeln!(self.code, "    pub {}: {},", field.ident, field.ty.rust);
            let _ = writeln!(
                signature,
                "{}:{}={}",
                field.source, field.ident, field.ty.signature
            );
            let _ = write!(encode, "{}(value.{})?, ", field.ty.encode(), field.ident);
        }
        encode.push_str("].into()))");
        self.code.push_str("}\n");
        let mut decode = String::new();
        decode_fields(&mut decode, &fields, rust, "");
        self.signatures.insert(rust.clone(), signature);
        self.render_codec(codec, &encode, &decode);
        self.render_conversions(codec);
        Ok(())
    }

    fn render_enum(&mut self, codec: &Codec, cases: &[(String, Option<u16>)]) -> Result<(), Error> {
        let rust = &codec.rust;
        let mut variants = BTreeMap::new();
        let cases = cases
            .iter()
            .map(|(label, ty)| {
                let variant = type_identifier(label);
                unique(&mut variants, "enum variant", label, &variant)?;
                let payload = self.payload(*ty, &format!("{rust}_{variant}"))?;
                Ok((label, variant, payload))
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let mut signature = String::new();
        let mut encode = String::from("match value {\n");
        let mut decode = String::new();
        let _ = writeln!(
            decode,
            "let (tag, payload) = match value {{\n    {VALUE}::U64(tag) => (*tag, None),\n    {VALUE}::List(values) => {{\n        let [{VALUE}::U64(tag), payload] = values.as_ref() else {{ return None }};\n        (*tag, Some(payload))\n    }}\n    _ => return None,\n}};\nmatch (tag, payload) {{"
        );
        let _ = writeln!(
            self.code,
            "\n#[derive(Debug, Clone, PartialEq)]\npub enum {rust} {{"
        );
        for (tag, (label, variant, payload)) in cases.iter().enumerate() {
            payload.render_variant(&mut self.code, variant);
            let constructor = format!("{rust}::{variant}");
            let _ = writeln!(signature, "{label}={variant}:{:?}", payload.signature());
            match payload {
                Payload::Unit => {
                    let _ = writeln!(encode, "    {constructor} => Some({VALUE}::U64({tag})),");
                    let _ = writeln!(decode, "    ({tag}, None) => Some({constructor}),");
                }
                Payload::Tuple { ty, .. } => {
                    let _ = writeln!(
                        encode,
                        "    {constructor}(value) => Some({VALUE}::List([{VALUE}::U64({tag}), {}(value)?].into())),",
                        ty.encode(),
                    );
                    let _ = writeln!(
                        decode,
                        "    ({tag}, Some(value)) => {}(value).map({constructor}),",
                        ty.decode(),
                    );
                }
                Payload::NamedFields(fields) => {
                    let pattern = field_pattern(fields);
                    let _ = write!(
                        encode,
                        "    {constructor} {pattern} => Some({VALUE}::List([{VALUE}::U64({tag}), {VALUE}::List([",
                    );
                    for (index, field) in fields.iter().enumerate() {
                        let _ = write!(encode, "{}(field_{index})?, ", field.ty.encode());
                    }
                    encode.push_str("].into())].into())),\n");
                    let _ = writeln!(decode, "    ({tag}, Some(value)) => {{");
                    decode_fields(&mut decode, fields, &constructor, "        ");
                    decode.push_str("    }\n");
                }
            }
        }
        self.code.push_str("}\n");
        encode.push('}');
        decode.push_str("    _ => None,\n}");
        self.signatures.insert(rust.clone(), signature);
        self.render_codec(codec, &encode, &decode);
        self.render_conversions(codec);
        Ok(())
    }

    fn render_conversions(&mut self, codec: &Codec) {
        let rust = &codec.rust;
        let decode = codec.decode();
        let encode = codec.encode();
        let _ = writeln!(
            self.code,
            "\n#[allow(dead_code)]\nimpl {rust} {{\n    pub fn from_ui_value(value: &{VALUE}) -> {OPTION}<Self> {{ {decode}(value) }}\n    pub fn into_ui_value(self) -> {OPTION}<{VALUE}> {{ {encode}(self) }}\n}}"
        );
    }
}

fn primitive_name(id: u16) -> &'static str {
    [
        "Bool",
        "Int",
        "u64",
        "Number",
        "Ratio",
        "RatioScale",
        "Length",
        "Angle",
        "Duration",
        "Color",
        "Gradient",
        "String",
        "RichSpan",
        "RichText",
        "AssetRef<Icon>",
        "Null",
        "AssetRef<Image>",
        "AssetRef<Cue>",
        "AssetRef<Font>",
        "AssetRef<Cursor>",
        "Size",
        "TrackSize",
    ]
    .get(usize::from(id))
    .copied()
    .unwrap_or("UiValue")
}

pub(super) fn scalar_rust(kind: ValueKind) -> &'static str {
    match kind {
        ValueKind::Bool => "::core::primitive::bool",
        ValueKind::I64 => "::core::primitive::i64",
        ValueKind::U64 => "::core::primitive::u64",
        ValueKind::F64 => "::core::primitive::f64",
        ValueKind::Str => "::std::sync::Arc<::core::primitive::str>",
        ValueKind::Color => "::fret_render::Color",
        ValueKind::Length => "::fret_core::layout::Length",
        _ => unreachable!("not a public v1 scalar"),
    }
}
