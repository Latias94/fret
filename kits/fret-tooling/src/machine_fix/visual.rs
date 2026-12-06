use fret_data::schema::{PropertyEffect, canonical_property};

use super::*;
use crate::{
    catalog::{canonical_descriptor_property, general_descriptor_properties},
    semantic::{
        ReferenceKind,
        index::{child, key, name, trimmed},
    },
};

const CODE: &str = "machine.datastore-visual-noise";

#[derive(Clone, Copy)]
enum Visual {
    Pseudo(&'static str),
    Motion,
}

struct External<'a> {
    symbol: &'a Symbol,
    syntax: SyntaxNode,
    visual: Visual,
    reads: Vec<(TextRange, Option<TextEdit>)>,
}

pub(super) fn proposals(analysis: &Analysis<'_>, root: &SyntaxNode, out: &mut Vec<Proposal>) {
    let index = analysis.index();
    let mut paths = BTreeMap::new();
    for symbol in index
        .symbols()
        .iter()
        .filter(|symbol| symbol.kind == SymbolKind::Extern)
    {
        let Some(external) = bindings::declaration(index, symbol, K::Extern) else {
            continue;
        };
        if tokens(&external).any(|token| token.text() == "secret") {
            continue;
        }
        let Some(ty) = child(&external, K::TypeExpr) else {
            continue;
        };
        let host_path = tokens(&external)
            .find(|token| matches!(token.kind(), K::String | K::Raw))
            .and_then(|token| fret_syntax::decode_string_literal(token.text()));
        let visual = signal(&symbol.name, ty.text().trim()).or_else(|| {
            signal(
                host_path.as_deref()?.rsplit(['.', '/']).next()?,
                ty.text().trim(),
            )
        });
        if let Some(visual) = visual {
            paths.insert(
                symbol.span.bytes.start,
                External {
                    symbol,
                    syntax: external,
                    visual,
                    reads: Vec::new(),
                },
            );
        }
    }
    if paths.is_empty() {
        return;
    }
    for expression in root.descendants().filter(|node| node.kind() == K::NameExpr) {
        let Some(value) = bindings::bare_value(&expression) else {
            continue;
        };
        let Some(symbol) = analysis.value(value.text(), value.range().start as usize) else {
            continue;
        };
        let Some(path) = paths.get_mut(&symbol.span.bytes.start) else {
            continue;
        };
        if bindings::has_pattern_shadow(&expression, value.text()) {
            continue;
        }
        let Some(site) = under(
            &expression,
            &[K::Property, K::DirectiveAttachment, K::Actual],
        ) else {
            continue;
        };
        let replacement = if site.kind() == K::DirectiveAttachment {
            if !key(site).is_some_and(|key| matches!(trimmed(&key).0, "class" | "fact")) {
                continue;
            }
            None
        } else {
            let Some((property, key_range)) = bindings::binding_key(site) else {
                continue;
            };
            let (visual, paint_only, retained_owner) = visual_property(analysis, site, &property);
            if !visual {
                continue;
            }
            if paint_only && retained_owner {
                local_paint_edit(site, &property, key_range, &value, path.visual)
            } else {
                None
            }
        };
        path.reads.push((value.range(), replacement));
    }
    let mut references = BTreeMap::<&str, usize>::new();
    for reference in index.references().iter().filter(|reference| {
        reference.qualifier.is_none()
            && matches!(reference.kind, ReferenceKind::Value | ReferenceKind::Write)
    }) {
        *references.entry(&reference.name).or_default() += 1;
    }
    for path in paths.into_values().filter(|path| !path.reads.is_empty()) {
        let name = &path.symbol.name;
        let mut proposal = Proposal::new(
            CODE,
            Severity::Warning,
            path.reads[0].0,
            format!("Visual state `{name}` is read from a host `extern` path."),
            match path.visual {
                Visual::Pseudo(pseudo) => format!(
                    "Use `:{pseudo}` for the same node or a supported `@visual-from` projection on another node. Review which node owns the signal and whether the host still needs to publish it."
                ),
                Visual::Motion => String::from(
                    "Sample paint-only motion with keyframes or transitions instead of publishing each frame through the DataStore. Keep a host path if it represents domain progress.",
                ),
            },
        );
        if references.get(name.as_str()) == Some(&path.reads.len())
            && let Some(mut edits) = path
                .reads
                .into_iter()
                .map(|(_, edit)| edit)
                .collect::<Option<Vec<_>>>()
            && let Some(declaration) = remove_extern(&path.syntax)
        {
            edits.push(declaration);
            proposal.fix.push_str(" The candidate removes the extern and moves paint into a local style; review host integration and cascade precedence.");
            proposal = proposal.with_edits(FixConfidence::NeedsReview, edits);
        }
        out.push(proposal);
    }
}

fn signal(name: &str, ty: &str) -> Option<Visual> {
    let normalized = name.replace('-', "_");
    let name = normalized.strip_prefix("is_").unwrap_or(&normalized);
    match (name, ty) {
        ("hover" | "hovered", "Bool") => Some(Visual::Pseudo("hover")),
        ("focus" | "focused", "Bool") => Some(Visual::Pseudo("focus")),
        ("focus_visible", "Bool") => Some(Visual::Pseudo("focus-visible")),
        ("focus_within", "Bool") => Some(Visual::Pseudo("focus-within")),
        ("focus_visible_within", "Bool") => Some(Visual::Pseudo("focus-visible-within")),
        (
            "animation_progress" | "transition_progress" | "hover_progress" | "focus_progress",
            "Number" | "Int",
        ) => Some(Visual::Motion),
        _ => None,
    }
}

fn visual_property(
    analysis: &Analysis<'_>,
    site: &SyntaxNode,
    property: &str,
) -> (bool, bool, bool) {
    let owner = under(site, &[K::Node, K::SharedStyle]);
    let descriptor = owner
        .filter(|node| node.kind() == K::Node)
        .and_then(|node| analysis.tag(&name(node)?, node.range().start as usize))
        .flatten()
        .and_then(|tag| match tag {
            ProjectedTag::Descriptor(tag) => Some(tag),
            ProjectedTag::Template { .. } => None,
        });
    if site.kind() == K::Actual && descriptor.is_none() {
        return (false, false, false);
    }
    let prop = descriptor
        .and_then(|tag| canonical_descriptor_property(tag, property))
        .or_else(|| {
            general_descriptor_properties()
                .iter()
                .find(|prop| prop.key == canonical_property("", property))
        });
    let Some(prop) = prop else {
        return (false, false, false);
    };
    let paint = prop.effects.contains(&PropertyEffect::Paint);
    (
        paint || prop.key == "class",
        paint && prop.effects.len() == 1,
        descriptor.is_some(),
    )
}

fn local_paint_edit(
    site: &SyntaxNode,
    property: &str,
    key: TextRange,
    reading: &SyntaxToken,
    visual: Visual,
) -> Option<TextEdit> {
    let Visual::Pseudo(pseudo) = visual else {
        return None;
    };
    let parent = site.parent()?;
    if site.kind() != K::Property {
        return None;
    }
    let fixed = match parent.kind() {
        K::Node => true,
        K::InlineStyle
            if parent.parent().is_some_and(|node| node.kind() == K::Node)
                && child(parent, K::Selector).is_none() =>
        {
            false
        }
        _ => return None,
    };
    let (_, value) = bindings::read_binding(site)?;
    if value.kind() != K::TernaryExpr {
        return None;
    }
    let mut parts = value.children();
    let condition = parts.next()?;
    if bindings::bare_value(&condition)?.range() != reading.range() {
        return None;
    }
    let active = parts.next()?;
    let rest = parts.next()?;
    if parts.next().is_some()
        || [active.kind(), rest.kind()]
            .iter()
            .any(|kind| !matches!(kind, K::LiteralExpr | K::Query))
    {
        return None;
    }
    let (_, end) = trimmed(&rest);
    let range = TextRange::new(key.start, end.end);
    if comments(site, range) {
        return None;
    }
    let body = format!(
        "{property}: {}; :{pseudo} {{ {property}: {} }}",
        rest.text().trim(),
        active.text().trim()
    );
    let replacement = if fixed {
        format!("style {{ {body} }}")
    } else {
        body
    };
    Some(edit(range, replacement))
}

fn remove_extern(node: &SyntaxNode) -> Option<TextEdit> {
    if child(node, K::DirectiveAttachment).is_some() {
        return None;
    }
    let start = tokens(node)
        .find(|token| token.text() == "extern")?
        .range()
        .start;
    let end = node
        .descendants()
        .flat_map(|node| {
            tokens(&node)
                .map(|token| token.range().end)
                .collect::<Vec<_>>()
        })
        .max()?;
    let range = TextRange::new(start, end);
    (!comments(node, range)).then(|| edit(range, ""))
}
