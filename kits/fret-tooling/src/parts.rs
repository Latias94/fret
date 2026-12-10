use std::collections::BTreeMap;

use fret_data::schema::{DescriptorCatalog, PartDescriptor, Placement, TagDescriptor};
use fret_syntax::{
    SyntaxKind as K, SyntaxNode,
    ast::{self, AstNode},
};

use super::catalog::{TagScope, canonical_descriptor_property};
use super::docs::source_key;
use super::project_docs::{key_text, name};

pub(crate) fn is_implicit_root_part(part: &PartDescriptor) -> bool {
    part.placement == Placement::Root && part.id == "root" && part.key.is_none()
}

pub(crate) fn owns_descendant_parts(tag: &TagDescriptor) -> bool {
    tag.parts
        .iter()
        .any(|part| part.placement != Placement::Root)
}

pub(super) fn part_control<'a>(
    node: &SyntaxNode,
    catalog: &'a DescriptorCatalog,
    scope: &TagScope,
) -> Option<(SyntaxNode, &'a TagDescriptor)> {
    std::iter::successors(Some(node), |node| node.parent())
        // The recipient owns parts projected through its slots. An enclosing
        // controller in the caller cannot validate their names or cardinality.
        .take_while(|node| node.kind() != K::FillSlot)
        .filter(|node| node.kind() == K::Node)
        .find_map(|candidate| {
            let tag = scope.resolve(catalog, &control_name(candidate)?).ok()??;
            let owns = if candidate.range() == node.range() {
                tag.parts.iter().any(|part| !is_implicit_root_part(part))
            } else {
                owns_descendant_parts(tag)
            };
            owns.then(|| (candidate.clone(), tag))
        })
}

pub(super) fn control_name(node: &SyntaxNode) -> Option<String> {
    if let Some(component) = node
        .parent()
        .filter(|parent| parent.kind() == K::ComponentBody)
        && let Some(component) = component.parent().cloned().and_then(ast::Component::cast)
        && let Some(controller) = component.wraps().and_then(|wraps| wraps.controller())
    {
        return Some(name(controller));
    }
    node_name(node)
}

pub(super) fn missing_part_key(
    part: &ast::PartSpec,
    catalog: &DescriptorCatalog,
    scope: &TagScope,
) -> Option<(String, String)> {
    if part.is_exported() || part.inner_part().is_some() {
        return None;
    }
    let node = part.syntax().parent()?;
    let surface = scope.resolve(catalog, &node_name(node)?).ok()??;
    if surface.package != "fret-data" {
        return None;
    }
    let (owner, control) = part_control(node, catalog, scope)?;
    if std::iter::successors(node.parent(), |ancestor| ancestor.parent())
        .take_while(|ancestor| ancestor.range() != owner.range())
        .any(|ancestor| {
            ancestor.kind() == K::Slot
                || ast::ForNode::cast(ancestor.clone())
                    .and_then(|loop_node| loop_node.source()?.virtualization())
                    .is_some()
        })
    {
        return None;
    }
    let part = part.name().map(key_text)?;
    let key = control
        .parts
        .iter()
        .find(|descriptor| source_key(&descriptor.id) == part)?
        .key
        .as_deref()?;
    let supplied = ast::child::<ast::Actuals>(node).is_some_and(|actuals| {
        actuals
            .syntax()
            .children()
            .any(|child| child.kind() == K::RootSpread)
            || actuals
                .arguments()
                .filter_map(|argument| argument.key())
                .any(|name| {
                    let name = key_text(name);
                    name == "key" || source_key(key) == name
                })
    });
    (!supplied).then(|| (part, source_key(key)))
}

pub(super) fn validate_control_parts(
    control: &SyntaxNode,
    tag: &TagDescriptor,
    catalog: &DescriptorCatalog,
    scope: &TagScope,
) -> Result<(), String> {
    let mut counts = BTreeMap::<&str, usize>::new();
    for node in control.descendants().filter(|node| node.kind() == K::Node) {
        if node.range() != control.range()
            && part_control(&node, catalog, scope)
                .is_some_and(|(owner, _)| owner.range() != control.range())
        {
            continue;
        }
        let mut parts = node_parts(&node);
        let Some(part_id) = parts.next() else {
            continue;
        };
        let part_id = part_id.ok_or_else(|| "unresolved dynamic part".to_owned())?;
        if parts.next().is_some() {
            return Err(format!("multiple part attachments on `{part_id}`"));
        }
        let part = tag
            .parts
            .iter()
            .find(|part| source_key(&part.id) == part_id)
            .ok_or_else(|| format!("unknown part `{part_id}`"))?;
        let is_root = node.range() == control.range();
        let mut ancestors = std::iter::successors(node.parent(), |parent| parent.parent())
            .filter(|node| node.kind() == K::Node)
            .take_while(|node| {
                control.range().start <= node.range().start
                    && control.range().end >= node.range().end
            });
        let is_parent = |node: &SyntaxNode| {
            let expected = part.parent.as_deref().unwrap_or("root");
            (expected == "root" && node.range() == control.range())
                || node_parts(node)
                    .flatten()
                    .any(|id| id == source_key(expected))
        };
        let placed = match part.placement {
            Placement::Root => is_root,
            Placement::Descendant => !is_root,
            Placement::Child => ancestors
                .next()
                .is_some_and(|parent| parent.range() == control.range()),
            Placement::DescendantOf => ancestors.any(is_parent),
            Placement::ChildOrChildOf => ancestors
                .next()
                .is_some_and(|parent| parent.range() == control.range() || is_parent(parent)),
        };
        if !placed {
            return Err(format!("invalid placement for part `{part_id}`"));
        }
        if let Some(part_key) = &part.key {
            let owner =
                node_name(&node).and_then(|name| scope.resolve(catalog, &name).ok().flatten());
            let key = owner.and_then(|owner| {
                canonical_descriptor_property(owner, part_key)
                    .or_else(|| canonical_descriptor_property(owner, &source_key(part_key)))
            });
            let has_key = key.is_some_and(|key| {
                ast::child::<ast::Actuals>(&node)
                    .iter()
                    .flat_map(|actuals| actuals.arguments())
                    .filter_map(|actual| actual.key().map(key_text))
                    .any(|item| {
                        item == source_key(&key.key)
                            || key.aliases.iter().any(|alias| source_key(alias) == item)
                    })
            });
            if !has_key {
                return Err(format!(
                    "part `{part_id}` requires an expressible `{part_key}` property"
                ));
            }
        }
        *counts.entry(&part.id).or_default() += 1;
    }
    let count = |id: &str| counts.get(id).copied().unwrap_or(0);
    for part in &tag.parts {
        let actual = if is_implicit_root_part(part) {
            count(&part.id).max(1)
        } else {
            count(&part.id)
        };
        let required = part
            .required_when
            .as_deref()
            .is_none_or(|id| id == "root" || count(id) != 0);
        if (required && actual < part.min as usize)
            || part.max.is_some_and(|max| actual > max as usize)
            || part
                .pair
                .as_deref()
                .is_some_and(|pair| count(pair) != actual)
        {
            return Err(format!("invalid cardinality for part `{}`", part.id));
        }
    }
    Ok(())
}

fn node_name(node: &SyntaxNode) -> Option<String> {
    Some(name(ast::child(node)?))
}

fn node_parts(node: &SyntaxNode) -> impl Iterator<Item = Option<String>> + '_ {
    ast::children::<ast::PartSpec>(node).map(|part| part.name().map(key_text))
}
