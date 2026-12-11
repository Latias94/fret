use fret_data::schema::PropertyEffect;

use super::*;
use crate::{
    catalog::{canonical_descriptor_property, general_descriptor_properties},
    semantic::{
        ReferenceKind,
        index::{child, name, trimmed},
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
    reads: Vec<(TextRange, Option<Vec<TextEdit>>)>,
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
        let Some(site) = under(&expression, &[K::Property, K::Actual]) else {
            continue;
        };
        let Some((property, key_range)) = bindings::binding_key(site) else {
            continue;
        };
        let (visual, paint_only) = visual_property(analysis, site, &property);
        if !visual {
            continue;
        }
        let replacement = if paint_only {
            local_paint_edit(site, &property, key_range, &value, path.visual)
        } else {
            None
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
                    "Use `when .{pseudo}` on the originating node or route a supported projection with `@visual_from`. Review which node owns the signal and whether the host still needs to publish it."
                ),
                Visual::Motion => String::from(
                    "Sample paint-only motion with keyframes or transitions instead of publishing each frame through the DataStore. Keep a host path if it represents domain progress.",
                ),
            },
        );
        if references.get(name.as_str()) == Some(&path.reads.len())
            && let Some(edits) = path
                .reads
                .into_iter()
                .map(|(_, edit)| edit)
                .collect::<Option<Vec<_>>>()
            && let Some(declaration) = remove_extern(&path.syntax)
        {
            let mut edits: Vec<_> = edits.into_iter().flatten().collect();
            edits.push(declaration);
            proposal.fix.push_str(" The candidate removes the extern and moves its paint response into a node-local `when` block. Review the host binding.");
            proposal = proposal.with_edits(FixConfidence::NeedsReview, edits);
        }
        out.push(proposal);
    }
}

fn signal(name: &str, ty: &str) -> Option<Visual> {
    let name = name.strip_prefix("is_").unwrap_or(name);
    match (name, ty) {
        ("hover" | "hovered", "Bool") => Some(Visual::Pseudo("hover")),
        ("focus" | "focused", "Bool") => Some(Visual::Pseudo("focused")),
        ("focus_visible", "Bool") => Some(Visual::Pseudo("focus_visible")),
        (
            "animation_progress" | "transition_progress" | "hover_progress" | "focus_progress",
            "Number" | "Int",
        ) => Some(Visual::Motion),
        _ => None,
    }
}

fn visual_property(analysis: &Analysis<'_>, site: &SyntaxNode, property: &str) -> (bool, bool) {
    let descriptor = under(site, &[K::Node])
        .and_then(|node| analysis.tag(&name(node)?, node.range().start as usize))
        .flatten()
        .and_then(|tag| match tag {
            ProjectedTag::Descriptor(tag) => Some(tag),
            _ => None,
        });
    let prop = descriptor
        .and_then(|tag| canonical_descriptor_property(tag, property))
        .or_else(|| {
            (site.kind() == K::Property)
                .then(|| {
                    general_descriptor_properties()
                        .iter()
                        .find(|prop| prop.key == property)
                })
                .flatten()
        });
    if let Some(prop) = prop {
        let paint = prop.effects.contains(&PropertyEffect::Paint);
        return (paint, paint && prop.effects.len() == 1);
    }
    // `bg` is the v1 paint property. The runtime descriptor may expose the
    // decoded paint slot under its full name.
    let paint = descriptor.is_some() && property == "bg";
    (paint, paint)
}

fn local_paint_edit(
    site: &SyntaxNode,
    property: &str,
    key: TextRange,
    reading: &SyntaxToken,
    visual: Visual,
) -> Option<Vec<TextEdit>> {
    let Visual::Pseudo(pseudo) = visual else {
        return None;
    };
    if site.kind() != K::Actual {
        return None;
    }
    let node = under(site, &[K::Node])?;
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
        || [&active, &rest]
            .iter()
            .any(|node| !matches!(node.kind(), K::LiteralExpr | K::Query | K::DotEnum))
    {
        return None;
    }
    let (_, expr) = trimmed(&value);
    if comments(site, TextRange::new(key.start, expr.end)) {
        return None;
    }
    let when = format!("when .{pseudo} {{ {property}: {} }}", active.text().trim());
    let (at, addition) = if let Some(body) = child(node, K::NodeBody) {
        if body.children().any(|node| node.kind() == K::WhenBlock) {
            return None;
        }
        let open = tokens(&body).find(|token| token.kind() == K::LBrace)?;
        (open.range().end, format!(" {when} "))
    } else {
        let end = node
            .children_with_tokens()
            .filter(|item| !item.kind().is_trivia() && item.kind() != K::Semicolon)
            .last()?
            .range()
            .end;
        (end, format!(" {{ {when} }}"))
    };
    Some(vec![
        edit(expr, rest.text().trim()),
        edit(TextRange::new(at, at), addition),
    ])
}

fn remove_extern(node: &SyntaxNode) -> Option<TextEdit> {
    if child(node, K::DeclSuffix).is_some()
        || child(node, K::PackageVisibility).is_some()
        || !node.leading_doc_comments().is_empty()
    {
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
