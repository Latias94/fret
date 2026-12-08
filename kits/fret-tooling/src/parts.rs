use std::collections::BTreeMap;

use fret_data::schema::{DescriptorCatalog, PartDescriptor, Placement, TagDescriptor};
use fret_syntax::{SyntaxKind as K, SyntaxNode};

use super::catalog::{TagScope, canonical_descriptor_property};
use super::semantic::index::{child, key, name, trimmed};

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
        .filter(|node| node.kind() == K::Node)
        .find_map(|candidate| {
            let tag = scope.resolve(catalog, &name(candidate)?).ok()??;
            let owns = if candidate.range() == node.range() {
                tag.parts.iter().any(|part| !is_implicit_root_part(part))
            } else {
                owns_descendant_parts(tag)
            };
            owns.then(|| (candidate.clone(), tag))
        })
}

pub(super) fn validate_control_parts(
    control: &SyntaxNode,
    tag: &TagDescriptor,
    catalog: &DescriptorCatalog,
    scope: &TagScope,
) -> Result<(), String> {
    let mut counts = BTreeMap::<String, usize>::new();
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
            .find(|part| part.id == part_id)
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
                || node_parts(node).flatten().any(|id| id == expected)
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
            let owner = name(&node).and_then(|name| scope.resolve(catalog, &name).ok().flatten());
            let key = owner.and_then(|owner| canonical_descriptor_property(owner, part_key));
            let has_key = key.is_some_and(|key| {
                node.children()
                    .filter(|item| item.kind() == K::Property)
                    .filter_map(|item| child(&item, K::SurfaceKey))
                    .any(|item| {
                        let spelling = trimmed(&item).0;
                        spelling == key.key || key.aliases.iter().any(|alias| alias == spelling)
                    })
            });
            if !has_key {
                return Err(format!(
                    "part `{part_id}` requires an expressible `{part_key}` property"
                ));
            }
        }
        *counts.entry(part_id).or_default() += 1;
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

fn node_parts(node: &SyntaxNode) -> impl Iterator<Item = Option<String>> + '_ {
    node.children()
        .filter(|child| child.kind() == K::DirectiveAttachment)
        .filter_map(|attachment| {
            (trimmed(&key(&attachment)?).0 == "part").then(|| {
                child(&attachment, K::DirectivePayload)
                    .and_then(|payload| key(&payload))
                    .map(|key| trimmed(&key).0.to_owned())
            })
        })
}
