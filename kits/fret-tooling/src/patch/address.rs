use std::collections::BTreeSet;

use fret_syntax::{SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken, ast};

use crate::semantic::index::name;

use super::{PatchEditScope, PatchError, PatchRole, PatchTarget};

pub(super) fn conflict(message: impl Into<String>) -> PatchError {
    PatchError::Conflict(message.into())
}

pub(super) type Result<T> = std::result::Result<T, PatchError>;

pub(super) fn resolve(root: SyntaxNode, target: &PatchTarget) -> Result<SyntaxNode> {
    let role = target.kind;
    if target.owner.is_empty() || !target.site.is_empty() && target.path.is_some() {
        return Err(conflict("invalid or competing physical locators"));
    }
    if let Some(path) = &target.path {
        let node = at_path(root, path).ok_or_else(|| conflict("missing baseline CST path"))?;
        return (role.matches(&node) && has_owner(&node, &target.owner))
            .then_some(node)
            .ok_or_else(|| conflict("baseline CST path has a different owner or role"));
    }
    let eligible = root
        .descendants()
        .filter(|node| role.matches(node) && has_owner(node, &target.owner));
    if target.site.is_empty() {
        return unique(
            eligible.filter(|node| owner_name(node).as_deref() == Some(&target.owner)),
            &target.owner,
        );
    }
    if target.site.iter().any(|segment| {
        !segment
            .strip_prefix('&')
            .is_some_and(fret_syntax::is_value_name)
    }) {
        return Err(conflict("lexical sites require &handle segments"));
    }
    unique(
        eligible.filter(|node| site_matches(node, target)),
        "lexical site",
    )
}

pub(super) fn verify_projection(
    node: &SyntaxNode,
    target: &PatchTarget,
    projections: &[super::PatchProjection],
) -> Result<()> {
    let (id, scope) = match (&target.projection, target.edit_scope) {
        (None, None) => return Ok(()),
        (Some(id), Some(scope)) => (id, scope),
        _ => return Err(conflict("projection and edit_scope are required together")),
    };
    let mut matching = projections.iter().filter(|projection| &projection.id == id);
    let projection = matching.next().ok_or(PatchError::Stale)?;
    if matching.next().is_some() {
        return Err(PatchError::Ambiguous(id.clone()));
    }
    let site = match scope {
        PatchEditScope::Definition => &projection.definition,
        PatchEditScope::CallSite => &projection.call_site,
    };
    let root = ancestors(node).last().unwrap_or(node);
    if site.document != target.document
        || !at_path(root.clone(), &site.path).is_some_and(|candidate| {
            has_owner(&candidate, &site.owner)
                && ancestors(node).any(|parent| same(parent, &candidate))
        })
    {
        return Err(PatchError::Stale);
    }
    Ok(())
}

fn site_matches(node: &SyntaxNode, target: &PatchTarget) -> bool {
    site_labels(node, &target.owner).is_some_and(|labels| labels == target.site)
}

fn site_labels(node: &SyntaxNode, owner: &str) -> Option<Vec<String>> {
    // Child list wrappers are physically addressable through their node's handle.
    let mut current = match node.kind() {
        K::NodeBody | K::Actuals => node.parent()?,
        _ => node,
    };
    handle(current)?;
    let mut labels = Vec::new();
    loop {
        if owner_name(current).as_deref() == Some(owner) {
            labels.reverse();
            return Some(labels);
        }
        labels.extend(handle(current));
        current = current.parent()?;
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct PhysicalAddress(String, u16, Vec<String>);

pub(super) fn ambiguities(root: SyntaxNode) -> Result<BTreeSet<PhysicalAddress>> {
    let mut seen = BTreeSet::new();
    let mut ambiguous = BTreeSet::new();
    let mut remaining = 262_144usize;
    for node in root
        .descendants()
        .filter(|node| PatchRole::supports(node.kind()))
    {
        let owner = ancestors(&node).find_map(owner_name);
        let Some(owner) = owner else { continue };
        let path = if owner_name(&node).is_some() {
            Vec::new()
        } else if let Some(path) = site_labels(&node, &owner) {
            path
        } else {
            continue;
        };
        remaining = remaining
            .checked_sub(path.len() + 1)
            .ok_or_else(|| conflict("physical address index exceeds its limit"))?;
        let address = PhysicalAddress(owner, node.kind() as u16, path);
        if seen.contains(&address) {
            ambiguous.insert(address);
        } else {
            seen.insert(address);
        }
    }
    Ok(ambiguous)
}

fn handle(node: &SyntaxNode) -> Option<String> {
    if node.kind() != K::Node {
        return None;
    }
    let reference = child(node, K::Ref)?;
    let name = ast::token(&reference, K::Ident)?;
    Some(format!("&{}", name.text()))
}

pub(super) fn owner_name(node: &SyntaxNode) -> Option<String> {
    match node.kind() {
        K::Module => Some("$module".into()),
        K::Component
        | K::Enum
        | K::Struct
        | K::Theme
        | K::Tokens
        | K::Skin
        | K::Keyframes
        | K::Keymap => name(node),
        K::State | K::Extern | K::Computed | K::Action
            if node
                .parent()
                .is_some_and(|parent| parent.kind() == K::Module) =>
        {
            name(node)
        }
        _ => None,
    }
}

pub(super) fn has_owner(node: &SyntaxNode, owner: &str) -> bool {
    ancestors(node).find_map(owner_name).as_deref() == Some(owner)
}

pub(super) fn key(node: &SyntaxNode) -> Option<String> {
    child(node, K::SurfaceKey)
        .and_then(|key| ast::token(&key, K::Ident))
        .map(|token| token.text().to_owned())
}

pub(super) fn compact_name(node: &SyntaxNode) -> String {
    tokens(node)
        .filter(|token| !token.kind().is_trivia())
        .map(|token| token.text().to_owned())
        .collect()
}

pub(super) fn unique(
    mut items: impl Iterator<Item = SyntaxNode>,
    label: &str,
) -> Result<SyntaxNode> {
    let found = items
        .next()
        .ok_or_else(|| conflict(format!("missing {label}")))?;
    if items.next().is_some() {
        return Err(PatchError::Ambiguous(label.into()));
    }
    Ok(found)
}

pub(super) fn same(left: &SyntaxNode, right: &SyntaxNode) -> bool {
    left.kind() == right.kind() && left.range() == right.range()
}

pub(super) fn ancestors(node: &SyntaxNode) -> impl Iterator<Item = &SyntaxNode> {
    std::iter::successors(Some(node), |item| item.parent())
}

pub(super) fn at_path(mut node: SyntaxNode, path: &[usize]) -> Option<SyntaxNode> {
    for &index in path {
        let child = node.children().nth(index)?;
        node = child;
    }
    Some(node)
}

pub(super) fn child(node: &SyntaxNode, kind: K) -> Option<SyntaxNode> {
    node.children().find(|child| child.kind() == kind)
}

pub(super) fn tokens(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    node.children_with_tokens()
        .filter_map(|element| match element {
            SyntaxElement::Token(token) => Some(token),
            _ => None,
        })
}

pub(super) fn head_tokens(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    tokens(node)
        .take_while(|token| token.kind() != K::LBrace)
        .filter(|token| !token.kind().is_trivia())
}
