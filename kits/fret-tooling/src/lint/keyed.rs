use std::collections::BTreeSet;

use fret_data::{
    BlueprintEntry, BlueprintNode, PropExpr, SourceSpan, UiBlueprint, UiValue, ValueKind,
    patch::CustomTagSpec,
    schema::{Members, PortKind, PortPhase, Type, TypeGraph, TypeId},
};

use super::{styles::identifier, text};

pub(super) struct NarrowedBinding<'a> {
    pub(super) declaration: &'a BlueprintNode,
    pub(super) control: &'a BlueprintNode,
    pub(super) binding: &'a BlueprintEntry,
    pub(super) kind: &'a str,
    pub(super) key: Option<SourceSpan>,
    pub(super) literal_keys: Vec<(SourceSpan, String)>,
}

pub(super) fn narrowed_bindings<'a>(
    blueprint: &'a UiBlueprint,
    tags: &[CustomTagSpec],
    types: Option<&TypeGraph>,
) -> Vec<NarrowedBinding<'a>> {
    let ports: Vec<_> = tags
        .iter()
        .filter_map(|spec| {
            let declared = spec
                .authoring_descriptor()
                .map(|descriptor| {
                    descriptor
                        .ports
                        .iter()
                        .filter(|port| port.phase == PortPhase::Value)
                        .filter_map(|port| {
                            let property = descriptor.effective_property(&port.property)?;
                            matches!(
                                property.kind.trim_end_matches('?'),
                                "RowKey" | "List<RowKey>"
                            )
                            .then(|| port.property.clone())
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let inferred = !spec.control_metadata().keyed_parts.is_empty()
                && matches!(
                    spec.tag,
                    "listbox"
                        | "select"
                        | "combobox"
                        | "autocomplete"
                        | "tabs"
                        | "radio_group"
                        | "checkbox_group"
                        | "toggle_group"
                )
                && spec.ports().iter().any(|port| {
                    port.name == "value" && matches!(port.kind, PortKind::String | PortKind::Value)
                });
            (inferred || !declared.is_empty()).then_some((spec, declared, inferred))
        })
        .collect();
    let mut hits = Vec::new();
    walk(
        &blueprint.declarations,
        &mut Vec::new(),
        &mut |control, owners| {
            let Some((spec, declared, inferred)) =
                ports.iter().find(|(spec, _, _)| spec.tag == control.tag)
            else {
                return;
            };
            for (port, needs_key) in declared.iter().map(|port| (port.as_str(), false)).chain(
                (*inferred && !declared.iter().any(|port| port == "value"))
                    .then_some(("value", true)),
            ) {
                let Some(binding) = control
                    .prop(&format!("bind:{port}"))
                    .or_else(|| control.prop(port))
                else {
                    continue;
                };
                let Some(path) = path(binding) else { continue };
                let [name] = path.as_slice() else { continue };
                let Some(declaration) = declared_value(owners, name)
                    .filter(|node| matches!(node.tag.as_str(), "param" | "state"))
                else {
                    continue;
                };
                let Some(kind) = text(declaration.prop("@type")).filter(|kind| {
                    matches!(
                        kind.trim_end_matches('?'),
                        "String" | "List<String>" | "List<String?>"
                    )
                }) else {
                    continue;
                };
                let mut keys = Vec::new();
                if needs_key {
                    let mut owners = owners.to_vec();
                    owners.push(control);
                    part_keys(&control.children, &mut owners, spec, tags, types, &mut keys);
                }
                let key = keys
                    .iter()
                    .filter(|key| key.numeric)
                    .find_map(|key| key.entry.map(|entry| entry.span));
                if !needs_key || key.is_some() {
                    hits.push(NarrowedBinding {
                        declaration,
                        control,
                        binding,
                        kind,
                        key,
                        literal_keys: literal_replacements(&keys).unwrap_or_default(),
                    });
                }
            }
        },
    );
    hits
}

fn walk<'a>(
    nodes: &'a [BlueprintNode],
    owners: &mut Vec<&'a BlueprintNode>,
    visit: &mut impl FnMut(&'a BlueprintNode, &[&'a BlueprintNode]),
) {
    for node in nodes {
        visit(node, owners);
        if !matches!(node.tag.as_str(), "style" | "on") {
            owners.push(node);
            walk(&node.children, owners, visit);
            owners.pop();
        }
    }
}

fn path(entry: &BlueprintEntry) -> Option<Vec<&str>> {
    let (PropExpr::WriteTarget(value) | PropExpr::Expression(value)) = &entry.value else {
        return None;
    };
    let mut value = value.trim();
    while let Some(inner) = value
        .strip_prefix('(')
        .and_then(|value| value.strip_suffix(')'))
    {
        value = inner.trim();
    }
    let names: Vec<_> = value.split('.').map(str::trim).collect();
    names.iter().all(|name| identifier(name)).then_some(names)
}

fn shadows(owner: &BlueprintNode, name: &str) -> bool {
    match owner.tag.as_str() {
        "slot" => owner.entries.iter().any(|entry| {
            entry.name.as_deref().is_some_and(|key| {
                key == name || key.starts_with("@slot-import:") && entry.as_str() == Some(name)
            })
        }),
        "match-arm" => text(owner.prop("@pattern")).is_some_and(|pattern| {
            pattern
                .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
                .any(|token| token == name)
        }),
        _ => false,
    }
}

fn local_declaration<'a>(owner: &'a BlueprintNode, name: &str) -> Option<&'a BlueprintNode> {
    owner
        .children
        .iter()
        .rev()
        .find(|child| match child.tag.as_str() {
            "param" | "state" | "let" | "computed" => text(child.arg(0)) == Some(name),
            "consume" => text(child.prop("as")) == Some(name),
            _ => false,
        })
}

enum Binding<'a> {
    Declaration(&'a BlueprintNode),
    LoopItem(usize, &'a BlueprintNode),
    LoopIndex,
}

fn binding<'a>(owners: &[&'a BlueprintNode], name: &str) -> Option<Binding<'a>> {
    for (index, owner) in owners.iter().enumerate().rev() {
        if matches!(owner.tag.as_str(), "for" | "virtual-for") {
            if text(owner.prop("@index")) == Some(name) {
                return Some(Binding::LoopIndex);
            }
            if text(owner.prop("item")) == Some(name) {
                return Some(Binding::LoopItem(index, owner));
            }
        }
        if shadows(owner, name) {
            return None;
        }
        if let Some(node) = local_declaration(owner, name) {
            return Some(Binding::Declaration(node));
        }
    }
    None
}

fn declared_value<'a>(owners: &[&'a BlueprintNode], name: &str) -> Option<&'a BlueprintNode> {
    match binding(owners, name)? {
        Binding::Declaration(node) => Some(node),
        _ => None,
    }
}

#[derive(Default)]
struct ItemKey<'a> {
    entry: Option<&'a BlueprintEntry>,
    numeric: bool,
}

fn part_keys<'a>(
    nodes: &'a [BlueprintNode],
    owners: &mut Vec<&'a BlueprintNode>,
    spec: &CustomTagSpec,
    tags: &[CustomTagSpec],
    types: Option<&TypeGraph>,
    keys: &mut Vec<ItemKey<'a>>,
) {
    for node in nodes {
        if matches!(node.tag.as_str(), "style" | "on")
            || tags
                .iter()
                .any(|spec| spec.tag == node.tag && !spec.parts().is_empty())
        {
            continue;
        }
        let part = node.prop("part");
        if matches!(node.tag.as_str(), "use" | "slot" | "for" | "virtual-for")
            || part.is_some_and(|part| part.as_str().is_none())
        {
            // These can supply additional items or instantiate a key more than once.
            keys.push(ItemKey::default());
        }
        if node.tag == "use" {
            continue;
        }
        if spec
            .control_metadata()
            .keyed_parts
            .iter()
            .any(|keyed_part| text(part) == Some(keyed_part.0))
        {
            let item_key = node.prop("item-key").filter(|key| {
                !matches!(key.value, PropExpr::Literal(ref value) if !matches!(value, UiValue::Str(_) | UiValue::I64(_) | UiValue::U64(_)))
            });
            keys.push(ItemKey {
                entry: item_key.or_else(|| node.prop("key")),
                numeric: item_key.is_some_and(|key| key_can_be_numeric(key, owners, types)),
            });
        }
        owners.push(node);
        part_keys(&node.children, owners, spec, tags, types, keys);
        owners.pop();
    }
}

fn literal_replacements(keys: &[ItemKey<'_>]) -> Option<Vec<(SourceSpan, String)>> {
    let mut unique = BTreeSet::new();
    let mut replacements = Vec::new();
    for &ItemKey { entry, numeric } in keys {
        let key = entry?;
        let value = match key.value {
            PropExpr::Literal(UiValue::I64(value)) => value.to_string(),
            PropExpr::Literal(UiValue::U64(value)) => value.to_string(),
            _ => key.as_str()?.to_owned(),
        };
        if !unique.insert(value.clone()) {
            return None;
        }
        if numeric {
            replacements.push((key.span, value));
        }
    }
    Some(replacements)
}

fn key_can_be_numeric(
    key: &BlueprintEntry,
    owners: &[&BlueprintNode],
    types: Option<&TypeGraph>,
) -> bool {
    if matches!(
        key.value,
        PropExpr::Literal(UiValue::I64(_) | UiValue::U64(_))
    ) {
        return true;
    }
    let Some(path) = path(key) else { return false };
    if let [name] = path.as_slice()
        && matches!(binding(owners, name), Some(Binding::LoopIndex))
    {
        return true;
    }
    if let Some(types) = types {
        return value_type(types, owners, &path).is_some_and(|ty| {
            matches!(
                non_nullable(types, ty),
                Some(Type::RowKey | Type::Scalar(_, ValueKind::I64 | ValueKind::U64))
            )
        });
    }
    matches!(path.as_slice(), [name] if declared_value(owners, name)
        .and_then(|node| text(node.prop("@type")))
        .is_some_and(|kind| matches!(kind.trim_end_matches('?'), "RowKey" | "Int" | "u64")))
}

fn value_type(graph: &TypeGraph, owners: &[&BlueprintNode], path: &[&str]) -> Option<TypeId> {
    let (name, fields) = path.split_first()?;
    let mut ty = match binding(owners, name)? {
        Binding::Declaration(node) => graph.declaration_type(node.span)?,
        Binding::LoopItem(_, owner) if owner.tag == "virtual-for" => {
            graph.declaration_type(owner.span)?
        }
        Binding::LoopItem(index, owner) => {
            let list = value_type(graph, &owners[..index], &self::path(owner.prop("in")?)?)?;
            let Type::List(item) = non_nullable(graph, list)? else {
                return None;
            };
            *item
        }
        Binding::LoopIndex => return None,
    };
    for &field in fields {
        ty = match non_nullable(graph, ty)? {
            Type::Map(value) => *value,
            Type::Nominal(_) => {
                let (_, Members::Struct(fields)) =
                    graph.nominal_type(unwrap_nullable(graph, ty)?)?
                else {
                    return None;
                };
                fields.iter().find(|(name, _, _)| name == field)?.1
            }
            _ => return None,
        };
    }
    Some(ty)
}

fn unwrap_nullable(graph: &TypeGraph, ty: TypeId) -> Option<TypeId> {
    match graph.get_type(ty)? {
        Type::Nullable(inner) => Some(*inner),
        _ => Some(ty),
    }
}

fn non_nullable(graph: &TypeGraph, ty: TypeId) -> Option<&Type> {
    graph.get_type(unwrap_nullable(graph, ty)?)
}
