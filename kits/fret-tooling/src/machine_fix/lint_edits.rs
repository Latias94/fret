use fret_data::SourceSpan;

use super::*;
use crate::semantic::index::enclosing_node;

pub(crate) fn mark_unused(
    index: &DocumentIndex,
    root: &SyntaxNode,
    range: TextRange,
    local: &str,
    shorthand: bool,
) -> Option<crate::diagnostics::QuickFix> {
    let replacement = format!("_{local}");
    let at = SourceSpan {
        file_id: 0,
        start: range.start as usize,
        len: (range.end - range.start) as usize,
    };
    if shorthand
        && let Some(field) = enclosing_node(root, at.into(), |node| node.kind() == K::BindField)
        && field
            .parent()?
            .children()
            .filter(|node| node.kind() == K::BindField)
            .count()
            == 1
    {
        // A lone shorthand event binder may be positional or name a payload field.
        return None;
    }
    let arm = [K::NodeArm, K::ValueArm, K::HandlerArm]
        .into_iter()
        .find_map(|kind| enclosing_node(root, at.into(), |node| node.kind() == kind));
    if let Some(arm) = arm {
        let repeated = arm
            .children()
            .filter(|node| matches!(node.kind(), K::Pattern | K::TuplePattern))
            .any(|node| {
                node.descendants().any(|node| {
                    tokens(&node).any(|token| {
                        token.range() != range && token.kind() == K::Ident && token.text() == local
                    })
                })
            });
        if repeated {
            return None;
        }
    }
    let scope = [K::Component, K::FnDecl, K::Computed, K::Module]
        .into_iter()
        .find_map(|kind| enclosing_node(root, at.into(), |node| node.kind() == kind))?;
    if scope.descendants().any(|node| {
        tokens(&node).any(|token| token.kind() == K::Ident && token.text() == replacement)
    }) {
        return None;
    }
    Some(crate::diagnostics::QuickFix {
        title: format!("Prefix `{local}` with `_`"),
        revision: index.revision().to_owned(),
        edits: vec![edit(
            range,
            if shorthand {
                format!("{local}: {replacement}")
            } else {
                replacement
            },
        )],
    })
}
