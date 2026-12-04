use std::{collections::BTreeSet, rc::Rc};

use fret_syntax::{SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken, ast};

use super::{NativePatchError, PatchEditScope, PatchRole, PatchTarget, StyleAddress};

pub(super) fn conflict(message: impl Into<String>) -> NativePatchError {
    NativePatchError::Conflict(message.into())
}

pub(super) type Result<T> = std::result::Result<T, NativePatchError>;

pub(super) fn resolve(root: SyntaxNode, target: &PatchTarget) -> Result<SyntaxNode> {
    let role = target.kind.syntax();
    if target.owner.is_empty()
        || usize::from(!target.site.is_empty())
            + usize::from(target.path.is_some())
            + usize::from(target.style.is_some())
            > 1
    {
        return Err(conflict("invalid or competing physical locators"));
    }
    if let Some(path) = &target.path {
        let node = at_path(root, path).ok_or_else(|| conflict("missing baseline CST path"))?;
        return (node.kind() == role && has_owner(&node, &target.owner))
            .then_some(node)
            .ok_or_else(|| conflict("baseline CST path has a different owner or role"));
    }
    let eligible = root
        .descendants()
        .filter(|node| node.kind() == role && has_owner(node, &target.owner));
    if let Some(style) = &target.style {
        if !matches!(role, K::SharedStyle | K::InlineStyle) {
            return Err(conflict("style address requires a style rule role"));
        }
        return unique(
            eligible.filter(|node| style_matches(node, style)),
            "style anchor",
        );
    }
    if target.site.is_empty() {
        return unique(
            eligible.filter(|node| owner_name(node).as_deref() == Some(&target.owner)),
            &target.owner,
        );
    }
    if target
        .site
        .iter()
        .any(|segment| !matches!(segment.as_bytes(), [b'&' | b'@', _, ..]))
    {
        return Err(conflict(
            "lexical sites require &handle or @anchor segments",
        ));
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
    let projection = matching.next().ok_or(NativePatchError::Stale)?;
    if matching.next().is_some() {
        return Err(NativePatchError::Ambiguous(id.clone()));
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
        return Err(NativePatchError::Stale);
    }
    Ok(())
}

fn site_matches(node: &SyntaxNode, target: &PatchTarget) -> bool {
    let levels = site_labels(node, &target.owner);
    levels.is_some_and(|levels| {
        levels.len() == target.site.len()
            && levels
                .iter()
                .zip(target.site.iter().rev())
                .all(|(labels, segment)| labels.contains(segment.as_str()))
    })
}

fn site_labels(node: &SyntaxNode, owner: &str) -> Option<Vec<BTreeSet<Rc<str>>>> {
    let nonempty = |label: &String| label.len() > 1;
    let own: BTreeSet<_> = labels(node).filter(nonempty).map(Rc::from).collect();
    if own.is_empty() {
        return None;
    }
    let mut levels = vec![own];
    for parent in ancestors(node).skip(1) {
        if owner_name(parent).as_deref() == Some(owner) {
            return Some(levels);
        }
        let mut parent_labels = labels(parent).peekable();
        if parent_labels.peek().is_some() {
            levels.push(parent_labels.filter(nonempty).map(Rc::from).collect());
        }
    }
    None
}

fn style_matches(node: &SyntaxNode, style: &StyleAddress) -> bool {
    let (theme, layer) = style_context(node);
    theme == style.theme
        && layer == style.layer
        && labels(node).any(|label| label.strip_prefix('@') == Some(&style.rule_anchor))
}

fn style_context(node: &SyntaxNode) -> (Option<String>, String) {
    let theme = ancestors(node)
        .find(|parent| parent.kind() == K::Theme)
        .and_then(owner_name);
    let inline_layer = head_tokens(node)
        .skip_while(|token| token.text() != "layer")
        .nth(1);
    let block_layer = ancestors(node)
        .find(|parent| parent.kind() == K::LayerBlock)
        .and_then(|parent| head_tokens(parent).nth(1));
    let layer = inline_layer.or(block_layer);
    (
        theme,
        layer.as_ref().map_or("unlayered", SyntaxToken::text).into(),
    )
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum PhysicalAddress {
    Site(String, u16, Vec<Rc<str>>),
    Style(String, u16, Option<String>, String, String),
}

pub(super) fn ambiguities(root: SyntaxNode) -> Result<BTreeSet<PhysicalAddress>> {
    let mut seen = BTreeSet::new();
    let mut ambiguous = BTreeSet::new();
    let mut remaining = 262_144usize;
    let mut record = |address| -> Result<()> {
        let cost = match &address {
            PhysicalAddress::Site(_, _, path) => path.len() + 1,
            PhysicalAddress::Style(..) => 1,
        };
        remaining = remaining
            .checked_sub(cost)
            .ok_or_else(|| conflict("physical address index exceeds its limit"))?;
        if seen.contains(&address) {
            ambiguous.insert(address);
        } else {
            seen.insert(address);
        }
        Ok(())
    };
    for node in root
        .descendants()
        .filter(|node| PatchRole::supports(node.kind()))
    {
        let Some(owner) = ancestors(&node)
            .find_map(owner_name)
            .filter(|owner| !owner.is_empty())
        else {
            continue;
        };
        let role = node.kind() as u16;
        if owner_name(&node).is_some() {
            record(PhysicalAddress::Site(owner.clone(), role, Vec::new()))?;
        }
        if let Some(levels) = site_labels(&node, &owner)
            && !levels.iter().any(BTreeSet::is_empty)
        {
            each_site(&levels, &mut Vec::new(), &mut |path| {
                record(PhysicalAddress::Site(owner.clone(), role, path.to_vec()))
            })?;
        }
        if matches!(node.kind(), K::SharedStyle | K::InlineStyle) {
            let (theme, layer) = style_context(&node);
            for anchor in labels(&node)
                .filter_map(|label| label.strip_prefix('@').map(str::to_owned))
                .collect::<BTreeSet<_>>()
            {
                record(PhysicalAddress::Style(
                    owner.clone(),
                    role,
                    theme.clone(),
                    layer.clone(),
                    anchor,
                ))?;
            }
        }
    }
    Ok(ambiguous)
}

fn each_site(
    levels: &[BTreeSet<Rc<str>>],
    path: &mut Vec<Rc<str>>,
    visit: &mut impl FnMut(&[Rc<str>]) -> Result<()>,
) -> Result<()> {
    let Some((labels, remaining)) = levels.split_last() else {
        return visit(path);
    };
    for label in labels {
        path.push(label.clone());
        each_site(remaining, path, visit)?;
        path.pop();
    }
    Ok(())
}

fn labels(node: &SyntaxNode) -> impl Iterator<Item = String> + '_ {
    let handle = (node.kind() == K::Node)
        .then(|| child(node, K::Ref))
        .flatten()
        .and_then(|reference| ast::token(&reference, K::Ident))
        .map(|name| format!("&{}", name.text()));
    handle
        .into_iter()
        .chain(node.children().filter_map(|directive| {
            if !matches!(directive.kind(), K::DirectiveAttachment)
                || key(&directive).as_deref() != Some("anchor")
            {
                return None;
            }
            let payload = child(&directive, K::DirectivePayload)?;
            let literal =
                tokens(&payload).find(|token| matches!(token.kind(), K::String | K::Raw))?;
            decode_string(literal.text()).map(|name| format!("@{name}"))
        }))
}

fn decode_string(text: &str) -> Option<String> {
    if let Some(raw) = text.strip_prefix('r') {
        let (hashes, body) = raw.split_once('"')?;
        return Some(body.strip_suffix(hashes)?.strip_suffix('"')?.into());
    }
    let mut decoded = String::new();
    let mut chars = text.strip_prefix('"')?.strip_suffix('"')?.chars();
    while let Some(character) = chars.next() {
        let cooked = if character == '\\' {
            match chars.next()? {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                '"' => '"',
                '\\' => '\\',
                'u' => {
                    if chars.next()? != '{' {
                        return None;
                    }
                    let hex: String = chars.by_ref().take_while(|&digit| digit != '}').collect();
                    char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?
                }
                _ => return None,
            }
        } else {
            character
        };
        decoded.push(cooked);
    }
    Some(decoded)
}

pub(super) fn owner_name(node: &SyntaxNode) -> Option<String> {
    match node.kind() {
        K::Module => Some("$module".into()),
        K::Template => child(node, K::Name).map(|name| compact_name(&name)),
        K::Theme | K::Recipe | K::Keyframes | K::Keymap => head_tokens(node)
            .filter(|token| token.kind() == K::Ident && token.text() != "export")
            .nth(1)
            .map(|token| token.text().into()),
        K::State | K::Extern | K::Computed | K::Action
            if node
                .parent()
                .is_some_and(|parent| parent.kind() == K::Module) =>
        {
            head_tokens(node)
                .filter(|token| token.kind() == K::Ident)
                .nth(1)
                .map(|token| token.text().into())
        }
        _ => None,
    }
}

pub(super) fn has_owner(node: &SyntaxNode, owner: &str) -> bool {
    ancestors(node).find_map(owner_name).as_deref() == Some(owner)
}

pub(super) fn key(node: &SyntaxNode) -> Option<String> {
    child(node, K::SurfaceKey).map(|key| key.text().into())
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
        return Err(NativePatchError::Ambiguous(label.into()));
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
