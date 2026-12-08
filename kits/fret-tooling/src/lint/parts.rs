use fret_data::{BlueprintError, BlueprintNode, SourceSpan, UiBlueprint, patch::CustomTagSpec};
use fret_syntax::SyntaxKind as K;

use crate::{
    Diagnostic, RelatedSpan,
    semantic::index::{key, trimmed},
};

use super::text;

const DUPLICATE_PART: &str = "W110_DUPLICATE_PART_ANNOTATION";
const REMOVE_DUPLICATE_PART: &str = "remove the duplicate @part annotation";

pub(super) fn collect_parts<'a>(
    blueprint: &'a UiBlueprint,
    nodes: &'a [BlueprintNode],
    tags: &[CustomTagSpec],
    parts: &mut Vec<&'a BlueprintNode>,
    depth: usize,
) -> bool {
    if depth == 32 {
        return false;
    }
    let mut complete = true;
    for node in nodes {
        if let Some(target) = template_call(blueprint, node) {
            complete &= collect_parts(blueprint, &target.children, tags, parts, depth + 1);
        } else if node.tag == "use" {
            complete = false;
        }
        if node.tag == "slot" {
            complete = false;
        }
        // Nested controllers own their own part scopes.
        if tags
            .iter()
            .any(|tag| tag.tag == node.tag && !tag.parts().is_empty())
        {
            continue;
        }
        if node.prop("part").is_some() {
            parts.push(node);
        }
        complete &= collect_parts(blueprint, &node.children, tags, parts, depth + 1);
    }
    complete
}

pub(super) fn scoped_descendants<'a, 'walk>(
    nodes: &'a [BlueprintNode],
    tags: &'walk [CustomTagSpec],
) -> Box<dyn Iterator<Item = &'a BlueprintNode> + 'walk>
where
    'a: 'walk,
{
    Box::new(
        nodes
            .iter()
            .filter(move |node| {
                node.tag != "use"
                    && !tags
                        .iter()
                        .any(|tag| tag.tag == node.tag && !tag.parts().is_empty())
            })
            .flat_map(move |node| {
                std::iter::once(node).chain(scoped_descendants(&node.children, tags))
            }),
    )
}

pub(crate) fn rejected_duplicate_parts(error: &BlueprintError, uri: &str) -> Vec<Diagnostic> {
    let mut warnings = Vec::new();
    for item in &error.diagnostics {
        if item.message != "duplicate canonical binding" {
            continue;
        }
        let snapshot = item.source();
        let Ok(source) = std::str::from_utf8(snapshot.bytes()) else {
            continue;
        };
        let parse = fret_syntax::parse(source);
        for node in parse
            .root()
            .descendants()
            .filter(|node| node.kind() == K::Node)
        {
            let parts: Vec<_> = node
                .children()
                .filter(|node| {
                    node.kind() == K::DirectiveAttachment
                        && key(node).is_some_and(|key| trimmed(&key).0 == "part")
                })
                .collect();
            if parts.len() < 2
                || !parts
                    .iter()
                    .any(|node| node.range().start as usize == item.span.start)
            {
                continue;
            }
            for part in &parts[1..] {
                let span = |node: &fret_syntax::SyntaxNode| {
                    let range = node.range();
                    SourceSpan {
                        file_id: item.span.file_id,
                        start: range.start as usize,
                        len: range.len() as usize,
                    }
                };
                let mut warning = Diagnostic::warning_at(
                    Some(snapshot),
                    span(part),
                    uri,
                    DUPLICATE_PART,
                    "this element has multiple private `@part` annotations".into(),
                    REMOVE_DUPLICATE_PART.into(),
                );
                warning.related_spans.push(RelatedSpan::at(
                    Some(snapshot),
                    span(&parts[0]),
                    uri,
                    "The first private @part annotation is here",
                ));
                warnings.push(warning);
            }
        }
    }
    warnings
}

pub(super) fn template_call<'a>(
    blueprint: &'a UiBlueprint,
    node: &'a BlueprintNode,
) -> Option<&'a BlueprintNode> {
    let name = if node.tag == "use" {
        text(node.arg(0))?
    } else {
        node.tag.as_str()
    };
    template(blueprint, node, name)
}

pub(super) fn template<'a>(
    blueprint: &'a UiBlueprint,
    caller: &BlueprintNode,
    name: &str,
) -> Option<&'a BlueprintNode> {
    let canonical = blueprint.canonical_name(caller.span.file_id, name);
    let mut candidates = blueprint.declarations("template").filter(|node| {
        text(node.arg(0)).is_some_and(|candidate| {
            blueprint.canonical_name(node.span.file_id, candidate) == canonical
        }) && (node.exported || node.span.file_id == caller.span.file_id)
    });
    let first = candidates.next()?;
    candidates.next().is_none().then_some(first)
}
