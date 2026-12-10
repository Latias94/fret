//! Descriptor documentation and minimal Fret skin examples.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
};

use fret_data::schema::{
    BindingMode, DescriptorCatalog, PartDescriptor, PayloadDescriptor, Placement,
    PropertyDescriptor, TagDescriptor,
};
use fret_syntax::ast::{self, AstNode};

use super::catalog::{
    TagScope, canonical_descriptor_property, presence_port, standard_catalog, validate_descriptor,
};

/// Render Markdown for an already resolved tag from any descriptor catalog.
pub fn symbol_docs(tag: &TagDescriptor) -> String {
    let mut output = format!(
        "# `{}::{}`\n\nContract {} - `{}`\n\nSHA-256 `{}`\n",
        tag.package,
        tag.key,
        tag.contract,
        tag.behavior,
        tag.digest()
    );
    section(
        &mut output,
        "Capabilities",
        tag.capabilities.iter().map(|item| format!("`{item}`")),
    );
    section(
        &mut output,
        "Properties",
        tag.properties.iter().map(|property| {
            let mut text = format!(
                "`{}` - `{}` - {:?}",
                property.key,
                source_type(property),
                property.modes
            );
            if property.required {
                text.push_str(" - required");
            }
            if property.forward {
                text.push_str(" - forwardable");
            }
            if !property.aliases.is_empty() {
                let _ = write!(text, " - aliases {:?}", property.aliases);
            }
            if let Some(codec) = &property.codec {
                let _ = write!(text, " - codec `{codec}`");
            }
            if let Some(default) = &property.default {
                let _ = write!(
                    text,
                    " - default `{}`",
                    serde_json::to_string(default).expect("wire value serializes")
                );
            }
            text
        }),
    );
    section(
        &mut output,
        "Ports",
        tag.ports.iter().map(|port| {
            let mut text = format!(
                "`{}` - {:?} - property `{}`",
                port.id, port.phase, port.property
            );
            if let Some(default) = &port.default {
                let _ = write!(text, " - default `{default}`");
            }
            if let Some(request) = &port.request {
                let _ = write!(text, " - request `{request}` - commit {:?}", port.commit);
            }
            text
        }),
    );
    section(
        &mut output,
        "Parts",
        tag.parts.iter().map(|part| {
            let max = part
                .max
                .map_or_else(|| "profile limit".into(), |max| max.to_string());
            let mut text = format!(
                "`{}` - {:?} - {} to {max}",
                part.id, part.placement, part.min
            );
            for (label, target) in [
                ("parent", &part.parent),
                ("required with", &part.required_when),
                ("key", &part.key),
                ("paired with", &part.pair),
            ] {
                if let Some(target) = target {
                    let _ = write!(text, " - {label} `{target}`");
                }
            }
            text
        }),
    );
    section(
        &mut output,
        "Events",
        tag.events.iter().map(|event| {
            let payload = match &event.payload {
                PayloadDescriptor::None {} => "no payload".into(),
                PayloadDescriptor::Value {
                    kind,
                    nullable,
                    codec,
                } => {
                    let suffix = if *nullable { "?" } else { "" };
                    let codec = codec
                        .as_ref()
                        .map_or_else(String::new, |codec| format!(" - codec `{codec}`"));
                    format!("`{kind}{suffix}`{codec}")
                }
                PayloadDescriptor::Fields { fields } => fields
                    .iter()
                    .map(|field| {
                        let nullable = if field.nullable { "?" } else { "" };
                        format!("`{}: {}{nullable}`", field.name, field.kind)
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
            };
            format!("`{}` - owner `{}` - {payload}", event.key, event.owner)
        }),
    );
    section(
        &mut output,
        "Outputs",
        tag.outputs.iter().map(|item| {
            format!(
                "`{}` - `{}` from `{}` - {:?} - {:?} - {:?}",
                item.key, item.kind, item.source, item.owner, item.visibility, item.usage
            )
        }),
    );
    let _ = writeln!(
        output,
        "\n## Focus\n\nOwner `{}` - parked input `{}`",
        tag.focus.owner, tag.focus.parked_input
    );
    if let Some(part) = &tag.active_descendant {
        let _ = writeln!(output, "\nActive descendant `{part}`");
    }
    section(
        &mut output,
        "Public Parts",
        tag.public_parts.iter().map(|item| {
            format!(
                "`{}` - `{}` - {:?} - style groups {:?}",
                item.key, item.part, item.cardinality, item.style_groups
            )
        }),
    );
    section(
        &mut output,
        "Directives",
        tag.directives.iter().map(|item| {
            format!(
                "`@{}` - `{}` - owners {:?} - capabilities {:?} - dependencies {:?}",
                item.key, item.payload, item.owners, item.capabilities, item.dependencies
            )
        }),
    );
    if let Ok(skin) = minimal_skin(tag) {
        let _ = writeln!(output, "\n## Minimal Skin\n\n```fret\n{skin}```");
    }
    output
}

fn section(output: &mut String, title: &str, entries: impl Iterator<Item = String>) {
    let mut entries = entries.peekable();
    if entries.peek().is_some() {
        let _ = writeln!(output, "\n## {title}\n");
        for entry in entries {
            let _ = writeln!(output, "- {entry}");
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SkinError {
    #[error("invalid skin descriptor: {0}")]
    InvalidDescriptor(#[from] fret_data::schema::DescriptorError),
    #[error("cannot satisfy the part placement or cardinality for `{0}`")]
    UnsatisfiablePart(String),
    #[error("generated skin fails Fret validation: {0}")]
    InvalidSource(String),
}

/// Generate a syntax- and descriptor-validated skin for the descriptor's package.
/// Required inputs use typed parameters with sample defaults where available.
pub fn minimal_skin(tag: &TagDescriptor) -> Result<String, SkinError> {
    fret_data::schema::validate_descriptor(tag)?;
    let counts = validate_descriptor(tag)?;
    let catalog = skin_catalog(tag)?;
    let scope = TagScope {
        package: tag.package.clone(),
        ..Default::default()
    };
    let child_tag = catalog
        .get("fret-data", "col")
        .ok_or_else(|| SkinError::InvalidSource("missing descriptor for col".into()))?;
    let mut children: BTreeMap<&str, Vec<(&PartDescriptor, u32)>> = BTreeMap::new();
    let mut root = None;
    for (part, count) in tag
        .parts
        .iter()
        .zip(counts)
        .filter(|(part, count)| *count != 0 && !super::parts::is_implicit_root_part(part))
    {
        match part.placement {
            Placement::Root if count == 1 && root.is_none() => root = Some(part),
            Placement::Root => return Err(SkinError::UnsatisfiablePart(part.id.clone())),
            Placement::DescendantOf => children
                .entry(part.parent.as_deref().unwrap_or("root"))
                .or_default()
                .push((part, count)),
            _ => children.entry("root").or_default().push((part, count)),
        }
    }

    let component = if tag.key == "MinimalSkin" {
        "ControlSkin"
    } else {
        "MinimalSkin"
    };
    let mut parameters = Vec::new();
    let mut properties = Vec::new();
    let mut input_types = BTreeSet::new();
    let mut output = String::from("@fret(1)\n\n");
    for (index, property) in tag
        .properties
        .iter()
        .enumerate()
        .filter(|(_, property)| property.required)
    {
        let key = source_key(&property.key);
        if tag.key == "host_slot" && key == "key" {
            properties.push("key: \"control\"".into());
            continue;
        }
        let input = format!("skin_input_{index}");
        let fixed = property.modes.contains(&BindingMode::Fixed);
        let (mode, operator) = if property.modes.contains(&BindingMode::Read) || fixed {
            ("", ": ")
        } else if property.modes.contains(&BindingMode::Write) {
            ("inout! ", " <=> ")
        } else {
            return Err(SkinError::InvalidSource(format!(
                "no binding mode for `{key}`"
            )));
        };
        if fixed && property.kind == "Object" {
            properties.push(format!("{key}: {{}}"));
            continue;
        }
        let ty = input_type(&property.kind, property.nullable);
        input_types.extend(type_names(&property.kind));
        let default = if mode.is_empty() {
            sample_input(&property.kind, property.nullable, tag)
                .map_or_else(String::new, |value| format!(" = {value}"))
        } else {
            String::new()
        };
        parameters.push(format!("{mode}{input}: {ty}{default}"));
        properties.push(format!("{key}{operator}{input}"));
    }
    if let Some(port) = presence_port(tag)
        && !canonical_descriptor_property(tag, &port.property)
            .is_some_and(|property| property.required)
        && let Some(property) =
            canonical_descriptor_property(tag, port.default.as_deref().unwrap_or(&port.property))
        && !property.required
        && property.modes.contains(&BindingMode::Fixed)
    {
        properties.push(format!("{}: true", source_key(&property.key)));
    }
    if let Some(key) = root.and_then(|part| part.key.as_deref())
        && !canonical_descriptor_property(tag, key).is_some_and(|property| property.required)
    {
        properties.push(part_key(tag, tag, key, 0)?);
    }
    write_input_types(&mut output, tag, input_types);
    let _ = write!(
        output,
        "export component {component}({}) {{\n    {} &control",
        parameters.join(", "),
        tag.key
    );
    if !properties.is_empty() {
        let _ = write!(output, "({})", properties.join(", "));
    }
    if let Some(part) = root {
        let _ = write!(output, " as part {}", source_key(&part.id));
    }
    if children.is_empty() {
        output.push_str("\n}\n");
    } else {
        output.push_str(" {\n");
        write_parts(&mut output, tag, child_tag, &children, "root", 2)?;
        if let Some(part) = root.filter(|part| part.id != "root") {
            write_parts(&mut output, tag, child_tag, &children, &part.id, 2)?;
        }
        output.push_str("    }\n}\n");
    }
    let parsed = fret_syntax::parse(&output);
    if let Some(diagnostic) = parsed.diagnostics().first() {
        return Err(SkinError::InvalidSource(diagnostic.message.clone()));
    }
    let control = parsed
        .root()
        .descendants()
        .find_map(ast::Node::cast)
        .ok_or_else(|| SkinError::InvalidSource("missing control root".into()))?;
    super::parts::validate_control_parts(control.syntax(), tag, &catalog, &scope)
        .map_err(SkinError::InvalidSource)?;
    Ok(output)
}

fn skin_catalog(tag: &TagDescriptor) -> Result<Cow<'static, DescriptorCatalog>, SkinError> {
    let standard = standard_catalog();
    if standard.get(&tag.package, &tag.key) == Some(tag) {
        return Ok(Cow::Borrowed(standard));
    }
    let mut catalog = DescriptorCatalog::default();
    for builtin in standard
        .iter()
        .filter(|other| other.package != tag.package || other.key != tag.key)
    {
        catalog.register(builtin.clone())?;
    }
    catalog.register(tag.clone())?;
    Ok(Cow::Owned(catalog))
}

pub(crate) fn source_type(property: &PropertyDescriptor) -> String {
    format!(
        "{}{}",
        property.kind,
        if property.nullable { "?" } else { "" }
    )
}

fn input_type(kind: &str, nullable: bool) -> String {
    let kind = match kind {
        "I64" => "Int",
        "U64" => "u64",
        "Scalar" | "F64" => "Number",
        "Object" => "SkinRecord",
        kind => kind,
    };
    format!("{kind}{}", if nullable { "?" } else { "" })
}

fn sample_input(kind: &str, nullable: bool, tag: &TagDescriptor) -> Option<&'static str> {
    Some(match kind {
        _ if nullable => "null",
        "Bool" => "false",
        "Color" => "#0000",
        "Int" | "I64" => "0",
        "u64" | "U64" | "RowKey" => "0u64",
        "Number" | "Scalar" | "F64" => "0.0",
        "Length" | "Size" => "0dp",
        "String" => r#""""#,
        _ if kind.starts_with("List<") => "[]",
        _ if kind.starts_with("Consensus<") => ".SameNull",
        "Object" => "{}",
        _ if tag
            .types
            .iter()
            .any(|record| record.id == kind && record.codec == "record") =>
        {
            "{}"
        }
        _ => return None,
    })
}

fn type_names(kind: &str) -> impl Iterator<Item = &str> {
    kind.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .filter(|name| !name.is_empty())
}

fn write_input_types<'a>(
    output: &mut String,
    tag: &'a TagDescriptor,
    mut names: BTreeSet<&'a str>,
) {
    let mut records = BTreeSet::new();
    while let Some(record) = tag.types.iter().find(|record| {
        record.codec == "record"
            && names.contains(record.id.as_str())
            && !records.contains(record.id.as_str())
    }) {
        records.insert(record.id.as_str());
        for field in &record.fields {
            names.extend(type_names(&field.kind));
        }
    }
    if names.contains("Object") {
        output.push_str("struct SkinRecord {}\n\n");
    }
    if names.contains("Consensus") && !records.contains("Consensus") {
        output.push_str("enum Consensus<T> { Same(T), SameNull, Mixed, Unavailable(String) }\n\n");
    }
    for record in tag
        .types
        .iter()
        .filter(|record| records.contains(record.id.as_str()))
    {
        let _ = writeln!(output, "struct {} {{", record.id);
        for field in &record.fields {
            let nullable = field.nullable || !field.required;
            let name = source_key(&field.key);
            let ty = input_type(&field.kind, nullable);
            let _ = write!(output, "    {name}: {ty}");
            if let Some(default) = sample_input(&field.kind, nullable, tag) {
                let _ = write!(output, " = {default}");
            }
            output.push('\n');
        }
        output.push_str("}\n\n");
    }
}

pub(super) fn source_key(key: &str) -> String {
    key.replace('-', "_")
}

fn write_parts(
    output: &mut String,
    tag: &TagDescriptor,
    child_tag: &TagDescriptor,
    children: &BTreeMap<&str, Vec<(&PartDescriptor, u32)>>,
    parent: &str,
    depth: usize,
) -> Result<(), SkinError> {
    let Some(parts) = children.get(parent) else {
        return Ok(());
    };
    if depth >= 128 {
        return Err(SkinError::UnsatisfiablePart(parent.into()));
    }
    let indent = "    ".repeat(depth);
    for &(part, count) in parts {
        for occurrence in 0..count {
            if output.len() >= fret_syntax::ParseLimits::default().max_bytes as usize {
                return Err(SkinError::InvalidSource(
                    "source byte limit exceeded".into(),
                ));
            }
            let _ = write!(output, "{indent}{}", child_tag.key);
            if let Some(key) = &part.key {
                let _ = write!(output, "({})", part_key(tag, child_tag, key, occurrence)?);
            }
            let _ = write!(output, " as part {}", source_key(&part.id));
            let has_children = occurrence == 0 && children.contains_key(part.id.as_str());
            if has_children {
                output.push_str(" {\n");
                write_parts(output, tag, child_tag, children, &part.id, depth + 1)?;
                let _ = writeln!(output, "{indent}}}");
            } else {
                output.push('\n');
            }
        }
    }
    Ok(())
}

fn part_key(
    tag: &TagDescriptor,
    owner: &TagDescriptor,
    key: &str,
    occurrence: u32,
) -> Result<String, SkinError> {
    let error = || {
        SkinError::InvalidSource(format!(
            "part key `{key}` cannot be expressed on `{}`",
            owner.key
        ))
    };
    let expected = canonical_descriptor_property(tag, key).ok_or_else(error)?;
    let property = canonical_descriptor_property(owner, key)
        .or_else(|| canonical_descriptor_property(owner, &source_key(key)))
        .filter(|property| property.modes.contains(&BindingMode::Fixed))
        .ok_or_else(error)?;
    let supports = |kind: &str, literal: &str| match kind {
        "RowKey" | "Any" | "Value" => true,
        "Int" | "I64" => literal == "Int",
        "u64" | "U64" => literal == "u64",
        _ => kind == literal,
    };
    let literal = ["String", "u64", "Int"]
        .into_iter()
        .find(|literal| supports(&expected.kind, literal) && supports(&property.kind, literal))
        .ok_or_else(error)?;
    let value = match literal {
        "String" => format!("\"part-{occurrence}\""),
        "u64" => format!("{occurrence}u64"),
        _ => occurrence.to_string(),
    };
    Ok(format!("{}: {value}", source_key(key)))
}
