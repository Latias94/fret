use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt::Write,
};

use fret_data::{
    BlueprintNode, UiBlueprint, ValueKind, VisibleBinding,
    schema::{Members, Type, TypeGraph, TypeId},
};

use crate::{
    Attributes, BindingManifest, BindingPayload, Error, RustEdition, default_identifier,
    symbol_index::{Offsets, Origin},
    type_identifier, unique,
};

mod declarations;
pub(crate) mod payload;
mod source;

use declarations::{DERIVES, MARKER_FIELD, MARKER_VARIANT};
use payload::{
    Field, Payload, authored_type, decode_fields, encode_fields, enum_object, field_pattern,
};
use source::{Arguments, Definitions, TypeRef, virtual_cell_value};

const VALUE: &str = "::fret_data::UiValue";
const STRING: &str = "::std::sync::Arc<::core::primitive::str>";
const KEY: &str = "::fret_data::reflect::SmolStr";
const OPTION: &str = "::core::option::Option";
const NULLABLE: &str = "__fret_types::__FretNullable";
const VIRTUAL_CELL: &str = "::fret_data::patch::VirtualCell";
const VIRTUAL_REGION: &str = "::fret_data::patch::VirtualRegion";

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
    blueprint: &'a UiBlueprint,
    graph: &'a TypeGraph,
    edition: RustEdition,
    definitions: Definitions<'a>,
    pending: BTreeSet<usize>,
    emitted: BTreeSet<usize>,
    used_names: BTreeMap<String, String>,
    manifest_types: BTreeMap<String, String>,
    type_signatures: BTreeMap<String, String>,
    enum_payloads: BTreeMap<String, BTreeMap<String, BindingPayload>>,
    codecs: HashMap<TypeId, Codec>,
    code: String,
    offsets: Offsets,
    hidden: String,
    hidden_offsets: Offsets,
    nullable_impls: BTreeSet<(String, String)>,
    nullable_parameter: bool,
    erased_alias: bool,
    action_ref: bool,
    dynamic: bool,
    consensus: bool,
    size: bool,
}

impl<'a> Codecs<'a> {
    pub fn new(
        blueprint: &'a UiBlueprint,
        graph: &'a TypeGraph,
        edition: RustEdition,
        bindings: &[(VisibleBinding<'a>, &'a BlueprintNode)],
        helper_groups: impl Iterator<Item = &'static str>,
    ) -> Self {
        let used_names = [
            "Action",
            "ActionRef",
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
            "SchemaHash",
            "SchemaLocalPath",
            "SchemaMismatch",
            "SchemaPath",
            "Size",
            "Slots",
            "Templates",
            "Themes",
            "ViewModel",
            "ViewModelState",
            "ViewModelSyncError",
            "VirtualSliceOracle",
        ]
        .into_iter()
        .chain(helper_groups)
        .map(|name| (name.to_owned(), format!("generated {name}")))
        .collect();
        Self {
            blueprint,
            graph,
            edition,
            definitions: Definitions::new(blueprint, graph, bindings),
            pending: BTreeSet::new(),
            emitted: BTreeSet::new(),
            used_names,
            manifest_types: BTreeMap::new(),
            type_signatures: BTreeMap::new(),
            enum_payloads: BTreeMap::new(),
            codecs: HashMap::new(),
            code: String::new(),
            offsets: Vec::new(),
            hidden: String::new(),
            hidden_offsets: Vec::new(),
            nullable_impls: BTreeSet::new(),
            nullable_parameter: false,
            erased_alias: false,
            action_ref: false,
            dynamic: false,
            consensus: false,
            size: false,
        }
    }

    pub fn get(&self, id: TypeId) -> &Type {
        self.graph.get_type(id).expect("type ID from this graph")
    }

    pub fn codec(&mut self, id: TypeId) -> Result<Codec, Error> {
        if let Some(codec) = self.codecs.get(&id) {
            return Ok(codec.clone());
        }
        let (rust, encode, decode) = self.codec_body(id)?;
        let signature = self.signature(id, &rust);
        let codec = self.emit_codec(rust, signature, &encode, &decode);
        if matches!(self.get(id), Type::Nominal(_))
            && !codec.rust.starts_with("::")
            && !codec.rust.contains('<')
        {
            let ty = &codec.rust;
            let encode_name = codec.encode();
            let decode_name = codec.decode();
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

    fn codec_body(&mut self, id: TypeId) -> Result<(String, String, String), Error> {
        let ty = self.get(id).clone();
        Ok(match ty {
            Type::Scalar(_, kind) => self.scalar(kind),
            Type::Auto => self.scalar(ValueKind::Length),
            Type::Size => self.size(),
            Type::TrackSize | Type::Record(_) | Type::PayloadFields(_) => {
                return Err(fret_data::BlueprintError::new(
                    Default::default(), "linked type has no Rust wire codec"
                ).into());
            }
            Type::NodeRef => {
                return Err(fret_data::BlueprintError::new(
                    Default::default(), "NodeRef has no generic Rust wire codec"
                ).into());
            }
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
                    ::fret_data::ValueKey::Str(value) => ::core::option::Option::Some({VALUE}::Str(value)),
                    ::fret_data::ValueKey::I64(value) => ::core::option::Option::Some({VALUE}::I64(value)),
                    ::fret_data::ValueKey::U64(value) => ::core::option::Option::Some({VALUE}::U64(value)),
                    _ => ::core::option::Option::None,
                }}"
                ),
                format!(
                    "match value {{
                    {VALUE}::Str(value) => ::core::option::Option::Some(::fret_data::ValueKey::Str(value.clone())),
                    {VALUE}::I64(value) => ::core::option::Option::Some(::fret_data::ValueKey::I64(*value)),
                    {VALUE}::U64(value) => ::core::option::Option::Some(::fret_data::ValueKey::U64(*value)),
                    _ => ::core::option::Option::None,
                }}"
                ),
            ),
            Type::List(item) => {
                let item = self.codec(item)?;
                (
                    format!("::std::vec::Vec<{}>", item.rust),
                    format!(
                        "let items: ::std::vec::Vec<_> = value.into_iter().map({}).collect::<{OPTION}<_>>()?;\n{OPTION}::Some({VALUE}::List(items.into()))",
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
                        "let fields: ::fret_data::value::UiObject = value.into_iter().map(|(key, value)| {OPTION}::Some((key, {}(value)?))).collect::<{OPTION}<_>>()?;\n{OPTION}::Some({VALUE}::Object(fields.into()))",
                        item.encode()
                    ),
                    format!(
                        "value.as_object()?.iter().map(|(key, value)| {OPTION}::Some((key.clone(), {}(value)?))).collect()",
                        item.decode()
                    ),
                )
            }
            Type::Nullable(inner) => nullable_codec(&self.codec(inner)?),
            Type::Action(payload) => {
                self.action_ref = true;
                let ty = payload.map(|id| self.codec(id)).transpose()?;
                (
                    format!("ActionRef<{}>", ty.as_ref().map_or("()", |ty| ty.rust.as_str())),
                    format!("{OPTION}::Some({VALUE}::Str(value.name))"),
                    format!("{OPTION}::Some(ActionRef::new(value.as_str()?.into()))"),
                )
            }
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
        })
    }

    fn emit_codec(&mut self, rust: String, signature: String, encode: &str, decode: &str) -> Codec {
        let codec = Codec {
            signature,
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
        indent(&mut self.code, encode, &mut self.offsets, Vec::new());
        let _ = writeln!(
            self.code,
            "}}\n\n#[allow(dead_code)]\nfn {decode_name}(value: &{VALUE}) -> {OPTION}<{ty}> {{"
        );
        indent(&mut self.code, decode, &mut self.offsets, Vec::new());
        self.code.push_str("}\n");
        codec
    }

    fn signature(&self, id: TypeId, rust: &str) -> String {
        match self.get(id) {
            Type::Scalar(name, _) => format!("{name} ({rust})"),
            Type::Size => format!("Size ({rust})"),
            Type::List(inner) => format!("List<{}>", self.codecs[inner].signature),
            Type::Map(inner) => format!("Map<{}>", self.codecs[inner].signature),
            Type::Nullable(inner) => format!("{}?", self.codecs[inner].signature),
            Type::Consensus(inner) => format!("Consensus<{}>", self.codecs[inner].signature),
            Type::Action(Some(inner)) => format!("Action<{}>", self.codecs[inner].signature),
            Type::Action(None) => "Action".to_owned(),
            Type::Union(labels) => format!("{labels:?} ({rust})"),
            Type::Nominal(_) if self.definitions.instances.contains_key(&id) => {
                let (name, _) = self
                    .graph
                    .nominal_type(id)
                    .expect("linked generic instance");
                format!("{name} ({rust})")
            }
            _ => rust.to_owned(),
        }
    }

    pub fn manifest_types(&mut self, manifest: &mut BindingManifest) -> Result<(), Error> {
        self.finish_declarations()?;
        manifest.types = std::mem::take(&mut self.manifest_types);
        manifest.type_signatures = std::mem::take(&mut self.type_signatures);
        manifest.enum_payloads = std::mem::take(&mut self.enum_payloads);
        Ok(())
    }

    pub fn finish(mut self) -> (String, Offsets) {
        if self.action_ref {
            self.code.push_str(ACTION_REF);
        }
        if self.dynamic {
            self.code.push_str(DYNAMIC);
        }
        if self.consensus {
            self.code.push_str(CONSENSUS);
        }
        if self.size {
            self.code.push_str(SIZE);
        }
        if self.nullable_parameter {
            self.finish_nullable_impls();
        }
        if self.erased_alias {
            self.hidden.push_str(
                "\npub trait AliasTarget<Parameters> { type Target; }\nimpl<T, Parameters> AliasTarget<Parameters> for T { type Target = T; }\n",
            );
        }
        if !self.hidden.is_empty() {
            self.code.push_str("\n#[doc(hidden)]\npub mod __fret_types {\n    #[allow(unused_imports)]\n    use super::*;\n");
            indent(
                &mut self.code,
                &self.hidden,
                &mut self.offsets,
                self.hidden_offsets,
            );
            self.code.push_str("}\n");
        }
        (self.code, self.offsets)
    }

    fn scalar(&mut self, kind: ValueKind) -> (String, String, String) {
        self.register_nullable_builtin(scalar_rust(kind));
        if matches!(kind, ValueKind::List | ValueKind::Object) {
            self.dynamic = true;
            let (ty, encode, decode) = scalar(kind);
            return (
                ty,
                format!(
                    "let value = {encode}?;\nfret_valid_wire_value(&value, 0).then_some(value)"
                ),
                format!(
                    "if !fret_valid_wire_value(value, 0) {{ return ::core::option::Option::None; }}\n{decode}"
                ),
            );
        }
        scalar(kind)
    }

    fn size(&mut self) -> (String, String, String) {
        self.size = true;
        (
            "Size".to_owned(),
            format!(
                "match value {{
    Size::Length(length) if !matches!(length, ::fret_core::layout::Length::Calc(_)) => {{
        let value = {VALUE}::Length(length);
        value.length().map(|_| value)
    }}
    Size::Calc(text) => ::fret_data::ActionWireEnvelope::encode_payload_with_codec(\"length-text\", {VALUE}::Str(text)),
    Size::Length(_) => {OPTION}::None,
}}"
            ),
            format!(
                "match ::fret_data::ActionWireEnvelope::decode_payload_with_codec(\"length-text\", value)? {{
    {VALUE}::Length(length) => {OPTION}::Some(Size::Length(length)),
    {VALUE}::Str(text) => {OPTION}::Some(Size::Calc(text)),
    _ => {OPTION}::None,
}}"
            ),
        )
    }

    fn register_nullable_builtin(&mut self, rust: &str) {
        if rust.starts_with("::fret_core::") || rust.starts_with("::fret_render::") {
            self.nullable_impls.insert((String::new(), rust.to_owned()));
        }
    }

    fn finish_nullable_impls(&mut self) {
        const BOUNDS: &str = "::core::fmt::Debug + ::core::clone::Clone + ::core::cmp::PartialEq";
        let _ = writeln!(
            self.hidden,
            "\n#[allow(dead_code)]\npub trait __FretNullable: {BOUNDS} {{
    type Repr: __FretNullable<Repr = Self::Repr>;
}}

impl __FretNullable for () {{ type Repr = Self; }}
impl<T> __FretNullable for {OPTION}<T> where Self: {BOUNDS} {{ type Repr = Self; }}"
        );
        for ty in [
            "::core::primitive::bool",
            "::core::primitive::i64",
            "::core::primitive::u64",
            "::core::primitive::f64",
            "[::core::primitive::f32; 2]",
            "[::core::primitive::f32; 3]",
            "[::core::primitive::f32; 4]",
            VALUE,
            "::fret_data::ValueKey",
            VIRTUAL_REGION,
        ]
        .into_iter()
        .chain(self.size.then_some("Size"))
        {
            self.nullable_impls.insert((String::new(), ty.to_owned()));
        }
        for (params, ty) in [
            ("<T: ?Sized>", "::std::sync::Arc<T>".to_owned()),
            ("<T>", "::std::vec::Vec<T>".to_owned()),
            ("<T>", format!("::std::collections::BTreeMap<{KEY}, T>")),
            ("<T>", format!("{VIRTUAL_CELL}<T>")),
        ]
        .into_iter()
        .chain(self.consensus.then(|| ("<T>", "Consensus<T>".to_owned())))
        .chain(self.action_ref.then(|| ("<T>", "ActionRef<T>".to_owned())))
        {
            self.nullable_impls.insert((params.to_owned(), ty));
        }
        for (params, ty) in &self.nullable_impls {
            let _ = writeln!(
                self.code,
                "\nimpl{params} {NULLABLE} for {ty} where Self: {BOUNDS} {{
    type Repr = {OPTION}<Self>;
}}"
            );
        }
    }

    fn nominal(&mut self, id: TypeId) -> Result<(String, String, String), Error> {
        let (name, members) = self
            .graph
            .nominal_type(id)
            .expect("nominal index from this graph");
        let instance = self.definitions.instances.get(&id).cloned();
        let definition = match &instance {
            Some(TypeRef::Definition(index, _)) => Some(*index),
            _ => self.definitions.nominals.get(&id).copied(),
        };
        let runtime = match name {
            "VirtualCell" => Some(VIRTUAL_CELL),
            "VirtualRegion" => Some(VIRTUAL_REGION),
            _ => None,
        };
        let (node, base, ident) = if let Some(index) = definition {
            let item = &self.definitions.items[index];
            (Some(item.node), item.rust.clone(), item.ident.clone())
        } else if let Some(runtime) = runtime {
            (None, runtime.to_owned(), name.to_owned())
        } else {
            let rust = type_identifier(name);
            unique(&mut self.used_names, "type", name, &rust)?;
            (None, rust.clone(), rust)
        };
        let rust = if let Some(reference) = &instance {
            self.reference_rust(reference, &Arguments::new())?
        } else if let Some(value) = virtual_cell_value(self.graph, id) {
            format!("{base}<{}>", self.codec(value)?.rust)
        } else {
            base.clone()
        };
        let marker = definition.is_some_and(|index| !self.unused_parameters(index).is_empty());
        let mut declaration = String::new();
        let declaration_offset;
        let mut manifests = None;
        let (encode, decode, signature) = match members.clone() {
            Members::Enum(cases) => {
                let mut used = Default::default();
                let cases = cases
                    .into_iter()
                    .map(|(name, payload)| {
                        let variant = type_identifier(&name);
                        unique(&mut used, "enum variant", &name, &variant)?;
                        let member = child_named(node, &name);
                        let payload = self.payload(payload, member)?;
                        Ok((name, variant, payload, member))
                    })
                    .collect::<Result<Vec<_>, Error>>()?;
                let mut encode = String::from("match value {\n");
                let mut strings = String::new();
                let mut objects = String::new();
                let mut signature = format!("enum {ident}");
                declaration_offset =
                    declare(&mut declaration, "enum", &ident, self.blueprint, node);
                let mut variants = BTreeMap::new();
                for (name, variant, payload, member) in cases {
                    attributes(&mut declaration, self.blueprint, member, "    ");
                    payload.render_variant(&mut declaration, &variant);
                    variants.insert(name.to_string(), payload.manifest());
                    let _ = write!(signature, " {name:?}={variant}");
                    if let Some(payload) = payload.signature() {
                        let _ = write!(signature, "({payload})");
                    }
                    match payload {
                        Payload::Tuple { ty: payload, .. } => {
                            let _ = writeln!(
                                encode,
                                "    {base}::{variant}(value) => ::core::option::Option::Some({VALUE}::Object(::std::collections::BTreeMap::from([({name:?}.into(), {}(value)?)]).into())),",
                                payload.encode()
                            );
                            let _ = writeln!(
                                objects,
                                "            {name:?} => {}(value).map({base}::{variant}),",
                                payload.decode()
                            );
                        }
                        Payload::Unit => {
                            let _ = writeln!(
                                encode,
                                "    {base}::{variant} => ::core::option::Option::Some({VALUE}::from({name:?})),"
                            );
                            let _ = writeln!(
                                strings,
                                "        {name:?} => ::core::option::Option::Some({base}::{variant}),"
                            );
                        }
                        Payload::NamedFields(fields) => {
                            let case = format!("{base}::{variant}");
                            let pattern = field_pattern(&fields);
                            let _ = writeln!(encode, "    {case} {pattern} => {{");
                            encode_fields(&mut encode, &fields, "        ", "?");
                            let wrapped = format!(
                                "{VALUE}::Object(::std::collections::BTreeMap::from([(\"fields\".into(), {VALUE}::Object(fields.into()))]).into())"
                            );
                            let _ = writeln!(
                                encode,
                                "        {}\n    }},",
                                enum_object(&name, &wrapped)
                            );
                            let _ = writeln!(
                                objects,
                                "            {name:?} => {{\n                let value = value.as_object().filter(|wrapper| wrapper.len() == 1)?.get(\"fields\")?;"
                            );
                            decode_fields(&mut objects, &fields, &case, "                ");
                            objects.push_str("            },\n");
                        }
                    }
                }
                let mut decode = String::from("match value {\n");
                if !strings.is_empty() {
                    let _ = write!(
                        decode,
                        "    {VALUE}::Str(name) => match name.as_ref() {{\n{strings}        _ => ::core::option::Option::None,\n    }},\n"
                    );
                }
                if !objects.is_empty() {
                    let _ = write!(
                        decode,
                        "    {VALUE}::Object(fields) if fields.len() == 1 => {{\n        let (name, value) = fields.first_key_value()?;\n        match name.as_str() {{\n{objects}            _ => ::core::option::Option::None,\n        }}\n    }},\n"
                    );
                }
                if marker {
                    let _ = writeln!(
                        encode,
                        "    {base}::{MARKER_VARIANT}(never, _) => match never {{}},"
                    );
                }
                declaration.push_str("}\n");
                encode.push('}');
                decode.push_str("    _ => ::core::option::Option::None,\n}");
                manifests = Some(variants);
                (encode, decode, signature)
            }
            Members::Struct(fields) => {
                let mut used = Default::default();
                let fields = fields
                    .into_iter()
                    .map(|(name, id, required)| {
                        let field = default_identifier(&name, self.edition);
                        unique(&mut used, "record field", &name, &field)?;
                        let codec = self.codec(id)?;
                        Ok((name, field, codec, required))
                    })
                    .collect::<Result<Vec<_>, Error>>()?;
                let mut encode = format!(
                    "let {}fields = ::fret_data::value::UiObject::new();\n",
                    if fields.is_empty() { "" } else { "mut " }
                );
                let mut decode = String::from("let fields = value.as_object()?;\n");
                if fields.is_empty() {
                    decode.push_str(
                        "if !fields.is_empty() { return ::core::option::Option::None; }\n",
                    );
                } else {
                    let names = fields
                        .iter()
                        .map(|(name, ..)| format!("{name:?}"))
                        .collect::<Vec<_>>()
                        .join(" | ");
                    let _ = writeln!(
                        decode,
                        "if fields.keys().any(|key| !matches!(key.as_str(), {names})) {{ return ::core::option::Option::None; }}"
                    );
                }
                let _ = writeln!(decode, "::core::option::Option::Some({base} {{");
                let mut signature = format!("struct {ident}");
                declaration_offset =
                    declare(&mut declaration, "struct", &ident, self.blueprint, node);
                for (name, field, codec, required) in fields {
                    attributes(
                        &mut declaration,
                        self.blueprint,
                        child_named(node, &name),
                        "    ",
                    );
                    let _ = write!(
                        signature,
                        " {name:?}={field}:{} required={required}",
                        codec.signature
                    );
                    let Codec { rust: ty, .. } = &codec;
                    let (encoder, decoder) = (codec.encode(), codec.decode());
                    if required {
                        let _ = writeln!(declaration, "    pub {field}: {ty},");
                        let _ = writeln!(
                            encode,
                            "fields.insert({name:?}.into(), {encoder}(value.{field})?);"
                        );
                        let _ = writeln!(decode, "    {field}: {decoder}(fields.get({name:?})?)?,");
                    } else {
                        let _ = writeln!(declaration, "    pub {field}: {OPTION}<{ty}>,");
                        let _ = writeln!(
                            encode,
                            "if let ::core::option::Option::Some(value) = value.{field} {{\n    fields.insert({name:?}.into(), {encoder}(value)?);\n}}"
                        );
                        let _ = writeln!(
                            decode,
                            "    {field}: match fields.get({name:?}) {{\n        ::core::option::Option::Some(value) => ::core::option::Option::Some({decoder}(value)?),\n        ::core::option::Option::None => ::core::option::Option::None,\n    }},"
                        );
                    }
                }
                if marker {
                    let _ = writeln!(decode, "    {MARKER_FIELD}: ::core::marker::PhantomData,");
                }
                declaration.push_str("}\n");
                let _ = write!(
                    encode,
                    "::core::option::Option::Some({VALUE}::Object(fields.into()))"
                );
                decode.push_str("})");
                (encode, decode, signature)
            }
            Members::Tagged(tag, cases) => {
                let mut used = Default::default();
                let mut encode = String::from("match value {\n");
                let mut decode = format!("match value.as_object()?.get({tag:?})?.as_str()? {{\n");
                let mut signature = format!("tagged {ident} {tag:?}");
                let cases = cases
                    .into_iter()
                    .map(|(name, id)| {
                        let variant = type_identifier(&name);
                        unique(&mut used, "enum variant", &name, &variant)?;
                        Ok((name, variant, self.codec(id)?))
                    })
                    .collect::<Result<Vec<_>, Error>>()?;
                declaration_offset =
                    declare(&mut declaration, "enum", &ident, self.blueprint, node);
                for (name, variant, payload) in cases {
                    let _ = writeln!(declaration, "    {variant}({}),", payload.rust);
                    let _ = write!(signature, " {name:?}={variant}({})", payload.signature);
                    let _ = writeln!(
                        encode,
                        "    {base}::{variant}(record) => {}(record).filter(|value| value.as_object().and_then(|fields| fields.get({tag:?})).and_then({VALUE}::as_str) == {OPTION}::Some({name:?})),",
                        payload.encode()
                    );
                    let _ = writeln!(
                        decode,
                        "    {name:?} => {}(value).map({base}::{variant}),",
                        payload.decode()
                    );
                }
                declaration.push_str("}\n");
                encode.push('}');
                let _ = write!(decode, "    _ => {OPTION}::None,\n}}");
                (encode, decode, signature)
            }
        };
        if instance.is_none() && runtime.is_none() {
            if let Some(index) = definition {
                self.publish_definition(
                    index,
                    &declaration,
                    declaration_offset,
                    &signature,
                    manifests,
                );
            } else {
                self.code.push_str(&declaration);
                self.nullable_impls.insert((String::new(), rust.clone()));
                self.manifest_types.insert(name.to_owned(), rust.clone());
                self.type_signatures.insert(name.to_owned(), signature);
                if let Some(manifests) = manifests {
                    self.enum_payloads.insert(name.to_owned(), manifests);
                }
            }
        }
        Ok((rust, encode, decode))
    }

    pub fn payload(
        &mut self,
        id: Option<TypeId>,
        node: Option<&'a BlueprintNode>,
    ) -> Result<Payload<Codec>, Error> {
        let Some(id) = id else {
            return Ok(Payload::Unit);
        };
        if let Type::PayloadFields(fields) = self.get(id) {
            let mut used = BTreeMap::new();
            let fields = fields
                .clone()
                .into_iter()
                .map(|(name, id)| {
                    let ident = default_identifier(&name, self.edition);
                    unique(&mut used, "payload field", &name, &ident)?;
                    let member = child_named(node, &name);
                    let codec = self.codec(id)?;
                    let signature = codec.signature.clone();
                    Ok(Field::new(
                        name.to_string(),
                        ident,
                        codec,
                        &signature,
                        self.blueprint,
                        member,
                    ))
                })
                .collect::<Result<_, Error>>()?;
            Ok(Payload::NamedFields(fields))
        } else {
            let ty = self.codec(id)?;
            let source_type = authored_type(node).unwrap_or(&ty.signature).to_owned();
            Ok(Payload::Tuple { ty, source_type })
        }
    }

    fn consensus(&mut self, inner: TypeId) -> Result<(String, String, String), Error> {
        self.consensus = true;
        let inner = self.codec(inner)?;
        Ok((
            format!("Consensus<{}>", inner.rust),
            format!("match value {{
    Consensus::Same(value) => {{
        let value = {}(value)?;
        if value == {VALUE}::Null {{ return ::core::option::Option::None; }}
        ::core::option::Option::Some({VALUE}::Object(::std::collections::BTreeMap::from([(\"Same\".into(), value)]).into()))
    }}
    Consensus::SameNull => ::core::option::Option::Some({VALUE}::from(\"SameNull\")),
    Consensus::Mixed => ::core::option::Option::Some({VALUE}::from(\"Mixed\")),
    Consensus::Unavailable(reason) => ::core::option::Option::Some({VALUE}::Object(::std::collections::BTreeMap::from([(\"Unavailable\".into(), {VALUE}::Str(reason))]).into())),
}}", inner.encode()),
            format!("match value {{
    {VALUE}::Str(name) => match name.as_ref() {{
        \"SameNull\" => ::core::option::Option::Some(Consensus::SameNull),
        \"Mixed\" => ::core::option::Option::Some(Consensus::Mixed),
        _ => ::core::option::Option::None,
    }},
    {VALUE}::Object(fields) if fields.len() == 1 => {{
        let (name, value) = fields.first_key_value()?;
        match name.as_str() {{
            \"Same\" if value != &{VALUE}::Null => {}(value).map(Consensus::Same),
            \"Unavailable\" => ::core::option::Option::Some(Consensus::Unavailable(value.as_str()?.into())),
            _ => ::core::option::Option::None,
        }}
    }}
    _ => ::core::option::Option::None,
}}", inner.decode()),
        ))
    }
}

fn nullable_codec(inner: &Codec) -> (String, String, String) {
    (
        format!("{OPTION}<{}>", inner.rust),
        format!(
            "match value {{\n    ::core::option::Option::Some(value) => {}(value).filter(|value| value != &{VALUE}::Null),\n    ::core::option::Option::None => ::core::option::Option::Some({VALUE}::Null),\n}}",
            inner.encode()
        ),
        format!(
            "match value {{\n    {VALUE}::Null => ::core::option::Option::Some(::core::option::Option::None),\n    value => {}(value).map(::core::option::Option::Some),\n}}",
            inner.decode()
        ),
    )
}

fn attributes(
    out: &mut String,
    blueprint: &UiBlueprint,
    node: Option<&BlueprintNode>,
    indent: &str,
) {
    if let Some(node) = node {
        Attributes::new(blueprint, node).render(out, indent);
    }
}

fn declare(
    out: &mut String,
    kind: &str,
    rust: &str,
    blueprint: &UiBlueprint,
    node: Option<&BlueprintNode>,
) -> usize {
    out.push('\n');
    attributes(out, blueprint, node, "");
    out.push_str(DERIVES);
    let offset = out.len();
    let _ = writeln!(out, "pub {kind} {rust} {{");
    offset
}

fn child_named<'a>(node: Option<&'a BlueprintNode>, name: &str) -> Option<&'a BlueprintNode> {
    node?
        .children
        .iter()
        .find(|child| child.arg(0).and_then(|entry| entry.as_str()) == Some(name))
}

const ACTION_REF: &str = r#"
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionRef<T> {
    pub name: ::std::sync::Arc<::core::primitive::str>,
    payload: ::core::marker::PhantomData<fn(T)>,
}

impl<T> ActionRef<T> {
    pub fn new(name: ::std::sync::Arc<::core::primitive::str>) -> Self {
        Self { name, payload: ::core::marker::PhantomData }
    }
}
"#;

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
                "match value {{\n    {VALUE}::F64(value) if value.is_finite() => ::core::option::Option::Some(*value),\n    {VALUE}::I64(value) if value.unsigned_abs() <= 1 << 53 => ::core::option::Option::Some(*value as f64),\n    _ => ::core::option::Option::None,\n}}"
            ),
        ),
        ValueKind::Length => (
            format!("let value = {codec}::encode(value)?;\nvalue.length().map(|_| value)"),
            format!(
                "if matches!(value, {VALUE}::Length(_)) {{ value.length() }} else {{ ::core::option::Option::None }}"
            ),
        ),
        ValueKind::Vec2 | ValueKind::Vec3 | ValueKind::Vec4 | ValueKind::Color => {
            let channels = if kind == ValueKind::Color {
                "value.to_array()"
            } else {
                "value"
            };
            let finite = format!("{channels}.iter().all(|channel| channel.is_finite())");
            (
                format!(
                    "if !{finite} {{ return ::core::option::Option::None; }}\n{codec}::encode(value)"
                ),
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

fn indent(out: &mut String, source: &str, offsets: &mut Offsets, hidden_offsets: Offsets) {
    let mut hidden = hidden_offsets.into_iter().peekable();
    let mut start = 0;
    for raw_line in source.split_inclusive('\n') {
        while let Some((_, origin, symbol)) = hidden.next_if(|(offset, ..)| *offset == start) {
            offsets.push((out.len(), origin, symbol));
        }
        start += raw_line.len();
        let line = raw_line.lines().next().unwrap_or_default();
        if line.is_empty() {
            out.push('\n');
        } else {
            let _ = writeln!(out, "    {}", line.trim_end());
        }
    }
    debug_assert!(hidden.next().is_none());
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

const SIZE: &str = r#"
/// A layout size carried by the runtime wire codec.
#[allow(dead_code)]
#[derive(::core::fmt::Debug, ::core::clone::Clone, ::core::cmp::PartialEq)]
pub enum Size {
    Length(::fret_core::layout::Length),
    /// The original text of a checked `calc(...)` expression.
    Calc(::std::sync::Arc<::core::primitive::str>),
}

impl ::core::convert::From<::fret_core::layout::Length> for Size {
    fn from(length: ::fret_core::layout::Length) -> Self {
        Self::Length(length)
    }
}
"#;
