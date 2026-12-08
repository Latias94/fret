use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

use fret_data::{BlueprintError, BlueprintNode, ValueKind};

use super::source::{Arguments, TypeRef};
use super::{
    Codecs, Field, KEY, NULLABLE, OPTION, Payload, STRING, VALUE, VIRTUAL_CELL, VIRTUAL_REGION,
    authored_type, scalar_rust,
};
use crate::{Attributes, BindingPayload, Error, default_identifier, type_identifier, unique};

pub(super) const DERIVES: &str =
    "#[derive(::core::fmt::Debug, ::core::clone::Clone, ::core::cmp::PartialEq)]\n";
pub(super) const MARKER_FIELD: &str = "__fret_type_parameters";
pub(super) const MARKER_VARIANT: &str = "__FretTypeParameters";

impl<'a> Codecs<'a> {
    pub fn source_types(&mut self) -> Result<(), Error> {
        for (index, definition) in self.definitions.items.iter().enumerate() {
            for name in &definition.names {
                unique(&mut self.used_names, "type", name, &type_identifier(name))?;
            }
            if !definition.names.is_empty() {
                self.pending.insert(index);
            }
        }
        self.finish_declarations()
    }

    pub(super) fn finish_declarations(&mut self) -> Result<(), Error> {
        while let Some(index) = self.pending.pop_first() {
            if self.emitted.contains(&index) {
                continue;
            }
            if let Some(id) = self.definitions.items[index].linked {
                self.codec(id)?;
            } else {
                self.generic_or_alias(index)?;
            }
        }
        Ok(())
    }

    fn generic_or_alias(&mut self, index: usize) -> Result<(), Error> {
        let definition = &self.definitions.items[index];
        let node = definition.node;
        let ident = definition.ident.clone();
        let parameters = definition.parameters.clone();
        let formals = parameters
            .iter()
            .map(|&parameter| (parameter, TypeRef::Parameter(parameter)))
            .collect();
        let generics = generics(parameters.iter().map(|param| type_identifier(param)));
        let declaration_params = if node.tag == "@alias" {
            generics.clone()
        } else {
            let nullable = self.definitions.nullable_parameters(index);
            generic_parameters(&parameters, &nullable)
        };
        let unused = self.unused_parameters(index);
        let marker = (!unused.is_empty()).then(|| format!("({},)", unused.join(", ")));
        let mut code = String::from("\n");
        Attributes::new(self.blueprint, node).render(&mut code, "");
        // Standalone generic declarations and aliases need no concrete codec.
        code.push_str("#[allow(dead_code)]\n");
        let declaration_offset;
        let mut signature = String::new();
        let mut cases = None;
        match node.tag.as_str() {
            "@alias" => {
                let ty = self.annotation_rust(node, &formals)?;
                let ty = if let Some(parameters) = marker {
                    self.erased_alias = true;
                    format!("<{ty} as __fret_types::AliasTarget<{parameters}>>::Target")
                } else {
                    ty
                };
                let _ = writeln!(signature, "type {ident}{generics} = {ty};");
                declaration_offset = code.len();
                let _ = write!(code, "pub {signature}");
            }
            "@struct" => {
                let _ = writeln!(signature, "struct {ident}{declaration_params}");
                code.push_str(DERIVES);
                declaration_offset = code.len();
                let _ = writeln!(code, "pub struct {ident}{declaration_params} {{");
                let mut used = BTreeMap::new();
                for field in &node.children {
                    let name = field
                        .arg(0)
                        .and_then(|entry| entry.as_str())
                        .unwrap_or_default();
                    let field_ident = default_identifier(name, self.edition);
                    unique(&mut used, "record field", name, &field_ident)?;
                    let ty = self.annotation_rust(field, &formals)?;
                    let required = field.prop("default").is_none();
                    let _ = writeln!(
                        signature,
                        "{name:?}={field_ident}:{} ({ty}) required={required}",
                        authored_type(Some(field)).unwrap_or_default()
                    );
                    Attributes::new(self.blueprint, field).render(&mut code, "    ");
                    let ty = if required {
                        ty
                    } else {
                        format!("{OPTION}<{ty}>")
                    };
                    let _ = writeln!(code, "    pub {field_ident}: {ty},");
                }
                if let Some(parameters) = marker {
                    let _ = writeln!(
                        code,
                        "    #[doc(hidden)]\n    pub {MARKER_FIELD}: ::core::marker::PhantomData<fn() -> {parameters}>,"
                    );
                }
                code.push_str("}\n");
            }
            "@enum" => {
                let _ = writeln!(signature, "enum {ident}{declaration_params}");
                code.push_str(DERIVES);
                declaration_offset = code.len();
                let _ = writeln!(code, "pub enum {ident}{declaration_params} {{");
                let mut used = BTreeMap::new();
                let mut variants = BTreeMap::new();
                for case in &node.children {
                    let name = case
                        .arg(0)
                        .and_then(|entry| entry.as_str())
                        .unwrap_or_default();
                    let variant = type_identifier(name);
                    unique(&mut used, "enum variant", name, &variant)?;
                    let payload = self.authored_payload(case, &formals)?;
                    let manifest = payload.manifest();
                    let _ = writeln!(signature, "{name:?}={variant} {manifest:?}");
                    variants.insert(name.to_owned(), manifest);
                    Attributes::new(self.blueprint, case).render(&mut code, "    ");
                    payload.render_variant(&mut code, &variant);
                }
                if let Some(parameters) = marker {
                    let _ = writeln!(
                        code,
                        "    #[doc(hidden)]\n    {MARKER_VARIANT}(::core::convert::Infallible, ::core::marker::PhantomData<fn() -> {parameters}>),"
                    );
                }
                code.push_str("}\n");
                cases = Some(variants);
            }
            _ => unreachable!("registered source type"),
        }
        if !parameters.is_empty() && node.tag != "@alias" {
            let rust = &self.definitions.items[index].rust;
            self.nullable_impls
                .insert((declaration_params, format!("{rust}{generics}")));
        }
        self.publish_definition(index, &code, declaration_offset, &signature, cases);
        Ok(())
    }

    pub(super) fn publish_definition(
        &mut self,
        index: usize,
        code: &str,
        declaration_offset: usize,
        signature: &str,
        cases: Option<BTreeMap<String, BindingPayload>>,
    ) {
        let definition = &self.definitions.items[index];
        self.emitted.insert(index);
        if definition.parameters.is_empty() && definition.node.tag != "@alias" {
            self.nullable_impls
                .insert((String::new(), definition.rust.clone()));
        }
        let origin = super::Origin::new(definition.node);
        if definition.names.is_empty() {
            if let Some(origin) = origin {
                self.hidden_offsets.push((
                    self.hidden.len() + declaration_offset,
                    origin,
                    definition.ident.clone(),
                ));
            }
            self.hidden.push_str(code);
            return;
        }
        if let Some(origin) = origin {
            self.offsets.push((
                self.code.len() + declaration_offset,
                origin,
                definition.ident.clone(),
            ));
        }
        self.code.push_str(code);
        for &name in &definition.names {
            let ident = type_identifier(name);
            if ident != definition.ident {
                let _ = writeln!(
                    self.code,
                    "#[allow(unused_imports)]\npub use self::{} as {ident};",
                    definition.ident
                );
            }
            self.manifest_types.insert(name.to_owned(), ident);
            self.type_signatures
                .insert(name.to_owned(), signature.to_owned());
            if let Some(cases) = &cases {
                self.enum_payloads.insert(name.to_owned(), cases.clone());
            }
        }
    }

    fn authored_payload(
        &mut self,
        node: &'a BlueprintNode,
        formals: &Arguments<'a>,
    ) -> Result<Payload<String>, Error> {
        if let Some(spelling) = authored_type(Some(node)) {
            return Ok(Payload::Tuple {
                ty: self.annotation_rust(node, formals)?,
                source_type: spelling.to_owned(),
            });
        }
        if node.children.is_empty() {
            return Ok(Payload::Unit);
        }
        let mut used = BTreeMap::new();
        node.children
            .iter()
            .map(|field| {
                let name = field
                    .arg(0)
                    .and_then(|entry| entry.as_str())
                    .unwrap_or_default();
                let ident = default_identifier(name, self.edition);
                unique(&mut used, "payload field", name, &ident)?;
                let ty = self.annotation_rust(field, formals)?;
                Ok(Field::new(
                    name.to_owned(),
                    ident,
                    ty,
                    "",
                    self.blueprint,
                    Some(field),
                ))
            })
            .collect::<Result<_, _>>()
            .map(Payload::NamedFields)
    }

    fn annotation_rust(
        &mut self,
        node: &'a BlueprintNode,
        formals: &Arguments<'a>,
    ) -> Result<String, Error> {
        let reference = self
            .definitions
            .member_reference(node, formals)
            .ok_or_else(|| BlueprintError::new(node.span, "missing authored type annotation"))?;
        self.reference_rust(&reference, formals)
    }

    pub(super) fn reference_rust(
        &mut self,
        reference: &TypeRef<'a>,
        formals: &Arguments<'a>,
    ) -> Result<String, Error> {
        let (mut base, arguments) = match reference {
            TypeRef::Parameter(name) => return Ok(type_identifier(name)),
            TypeRef::Nullable(inner) => {
                if let TypeRef::Parameter(name) = inner.as_ref() {
                    self.nullable_parameter = true;
                    let parameter = type_identifier(name);
                    return Ok(format!("<{parameter} as {NULLABLE}>::Repr"));
                }
                return Ok(format!(
                    "{OPTION}<{}>",
                    self.reference_rust(inner, formals)?
                ));
            }
            TypeRef::Definition(index, arguments) => {
                self.pending.insert(*index);
                (self.definitions.items[*index].rust.clone(), arguments)
            }
            TypeRef::Builtin(name, arguments) => {
                let builtin = match *name {
                    "List" => "::std::vec::Vec",
                    "Map" => {
                        let item = self.reference_rust(&arguments[0], formals)?;
                        return Ok(format!("::std::collections::BTreeMap<{KEY}, {item}>"));
                    }
                    "Consensus" => {
                        self.consensus = true;
                        "Consensus"
                    }
                    "Action" => {
                        self.action_ref = true;
                        "ActionRef"
                    }
                    "VirtualCell" => VIRTUAL_CELL,
                    "VirtualRegion" => VIRTUAL_REGION,
                    "Size" => {
                        self.size = true;
                        "Size"
                    }
                    _ => {
                        if let Some(rust) = builtin_rust(name) {
                            self.register_nullable_builtin(rust);
                            return Ok(rust.to_owned());
                        }
                        return Ok(type_identifier(name));
                    }
                };
                (builtin.to_owned(), arguments)
            }
        };
        if formals.contains_key(base.as_str()) {
            base.insert_str(0, "self::");
        }
        if matches!(reference, TypeRef::Builtin("Action", args) if args.is_empty()) {
            return Ok(format!("{base}<()>"));
        }
        if arguments.is_empty() {
            Ok(base)
        } else {
            let arguments = arguments
                .iter()
                .map(|argument| self.reference_rust(argument, formals))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(format!("{base}<{}>", arguments.join(", ")))
        }
    }

    pub(super) fn unused_parameters(&self, index: usize) -> Vec<String> {
        let definition = &self.definitions.items[index];
        let formals = definition
            .parameters
            .iter()
            .map(|&parameter| (parameter, TypeRef::Parameter(parameter)))
            .collect();
        let mut used = BTreeSet::new();
        for reference in self.definitions.declaration_references(index, &formals) {
            reference.collect_parameters(&mut used);
        }
        definition
            .parameters
            .iter()
            .filter(|param| !used.contains(*param))
            .map(|param| type_identifier(param))
            .collect()
    }
}

fn generics(parameters: impl Iterator<Item = String>) -> String {
    let parameters = parameters.collect::<Vec<_>>().join(", ");
    if parameters.is_empty() {
        String::new()
    } else {
        format!("<{parameters}>")
    }
}

fn generic_parameters(parameters: &[&str], nullable: &BTreeSet<&str>) -> String {
    generics(parameters.iter().map(|parameter| {
        let rust = type_identifier(parameter);
        if nullable.contains(parameter) {
            format!("{rust}: {NULLABLE}")
        } else {
            rust
        }
    }))
}

fn builtin_rust(name: &str) -> Option<&'static str> {
    let kind = match name {
        "Bool" => ValueKind::Bool,
        "Int" | "I64" | "Material" => ValueKind::I64,
        "u64" | "U64" | "UInt" => ValueKind::U64,
        "Number" | "Duration" | "Angle" | "Float" | "F64" => ValueKind::F64,
        "String" | "Filter" | "Role" | "PartName" | "RichText" | "Asset" => return Some(STRING),
        "Length" => ValueKind::Length,
        "Color" => ValueKind::Color,
        "Texture" => ValueKind::Texture,
        "Vec2" => ValueKind::Vec2,
        "Vec3" => ValueKind::Vec3,
        "Vec4" => ValueKind::Vec4,
        "Null" => ValueKind::Null,
        "Object" => ValueKind::Object,
        "Value" | "Any" => return Some(VALUE),
        "RowKey" => return Some("::fret_data::ValueKey"),
        "TrackSize" => return Some("::fret_core::layout::TrackSize"),
        "NodeRef" => return Some("::fret_core::NodeId"),
        _ => return None,
    };
    Some(scalar_rust(kind))
}
