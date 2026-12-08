use fret_syntax::{SyntaxElement, SyntaxKind as K, SyntaxNode, decode_string_literal};

use super::*;

pub(super) fn decorate(
    diagnostic: &mut Diagnostic,
    source: &str,
    subject: &str,
    suggestion: Option<&str>,
) {
    let message = diagnostic.message.as_str();
    if message.starts_with("unknown selector variant ") {
        diagnostic.code = "E032_SELECTOR_VARIANT";
        if let Some(replacement) = hint(message)
            && (bare_alias(subject) || decode_string_literal(subject).is_some())
        {
            mechanical(
                diagnostic,
                "E032_SELECTOR_VARIANT",
                0,
                subject.len(),
                replacement.to_owned(),
            );
        }
    } else if let Some(path) = decode_string_literal(subject)
        && let Some(replacement) = suggestion.or_else(|| hint(message))
        && let Some(edited) = corrected_import_path(&path, replacement)
    {
        let quoted = format!("\"{}\"", edited.replace('\\', "\\\\").replace('"', "\\\""));
        if !message.contains("Did you mean ") {
            diagnostic
                .message
                .push_str(&format!(". Did you mean {replacement}?"));
        }
        mechanical(diagnostic, "E041_IMPORT_PATH", 0, subject.len(), quoted);
    } else if message.starts_with("ambiguous import alias ") {
        diagnostic.code = "E042_IMPORT_ALIAS";
        diagnostic.fix = Some("Give each import a distinct alias, or select its exported names with `import { ... } from ...`".into());
        if let Some((new_alias, has_uses)) = split_alias(source, diagnostic.span, subject) {
            mechanical(diagnostic, "E042_IMPORT_ALIAS", 0, subject.len(), new_alias);
            if has_uses {
                diagnostic.applicability = Some(Applicability::MaybeIncorrect);
                diagnostic.fix =
                    Some("Rename this import alias and review qualified references".into());
            }
        }
    } else if message.starts_with("`class:` requires a finite set") {
        diagnostic.code = "E033_DYNAMIC_CLASS";
        if let Some(edit) = class_edit(source, diagnostic.span) {
            diagnostic.fix = Some("Use `@class` and choose the class name".into());
            diagnostic.applicability = Some(Applicability::HasPlaceholders);
            diagnostic.edits.push(edit);
        }
    } else if message.contains("style") || message.contains("cue-") || message.contains("`exit`") {
        authored_motion(diagnostic, source);
    }
}

pub(super) fn link_related(error: &BlueprintError, diagnostics: &mut [Diagnostic]) {
    if !error.message.starts_with("ambiguous companion palette")
        && !error.message.starts_with("ambiguous import alias")
    {
        return;
    }
    for (index, item) in diagnostics
        .iter_mut()
        .take(error.diagnostics.len())
        .enumerate()
    {
        for (_, related) in error
            .diagnostics
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != index)
        {
            let uri = related.uri.as_deref().unwrap_or(&item.uri).to_owned();
            item.related_source_versions
                .insert(uri.clone(), sha256(related.source().bytes()));
            item.related_spans.push(RelatedSpan {
                uri,
                span: related.span.into(),
                message: related.message.clone(),
            });
        }
    }
}

fn hint(message: &str) -> Option<&str> {
    Some(
        message
            .rsplit_once("Did you mean ")?
            .1
            .strip_suffix('?')?
            .trim_matches('`'),
    )
}

fn corrected_import_path(path: &str, replacement: &str) -> Option<String> {
    // The resolver may display the basename or the full authored path.
    let leaf = path.rsplit('/').next()?;
    let similar = |left: &str, right: &str| {
        left != right && left.replace('-', "_") == right.replace('-', "_")
    };
    if similar(path, replacement) {
        return Some(replacement.to_owned());
    }
    if !replacement.contains('/') && similar(leaf, replacement) {
        return Some(format!("{}{replacement}", &path[..path.len() - leaf.len()]));
    }
    None
}

fn split_alias(source: &str, span: ByteSpan, alias: &str) -> Option<(String, bool)> {
    if !bare_alias(alias) {
        return None;
    }
    let parsed = fret_syntax::parse(source);
    let root = parsed.root();
    let mut occupied = BTreeSet::new();
    let mut previous = false;
    let mut selected = None;
    for import in root.children().filter(|node| node.kind() == K::Import) {
        let mut tokens = direct_tokens(&import);
        let path = tokens.find(|token| matches!(token.kind(), K::String | K::Raw));
        if tokens.find(|token| token.text() == "as").is_some()
            && let Some(name) = tokens.next()
        {
            occupied.insert(name.text().to_owned());
            if name.text() == alias {
                if byte_span(name.range()) == span {
                    selected = previous
                        .then_some(path?)
                        .and_then(|token| decode_string_literal(token.text()));
                }
                previous = true;
            }
        }
    }
    let path = selected?;
    let stem = path
        .strip_suffix("/index.fret")
        .unwrap_or(&path)
        .rsplit('/')
        .next()?;
    let mut base = stem
        .trim_end_matches(".fret")
        .trim_start_matches('_')
        .replace('-', "_");
    if base == alias
        || !bare_alias(&base)
        || matches!(
            base.as_str(),
            "true" | "false" | "null" | "auto" | "let" | "match"
        )
    {
        base = format!("{alias}_import");
    }
    // A fresh alias also avoids changing the resolution of existing qualified uses.
    let uses_qualifier = |name: &str| {
        root.descendants().any(|node| {
            let mut tokens = direct_tokens(&node);
            tokens
                .any(|token| token.text() == name && tokens_at_qualifier(&node, token.range().end))
        })
    };
    for suffix in 1..=occupied.len() + 2 {
        let candidate = if suffix == 1 {
            base.clone()
        } else {
            format!("{base}_{suffix}")
        };
        if !occupied.contains(&candidate) && !uses_qualifier(&candidate) {
            return Some((candidate, uses_qualifier(alias)));
        }
    }
    None
}

fn tokens_at_qualifier(node: &SyntaxNode, after: u32) -> bool {
    direct_tokens(node)
        .find(|token| token.range().start >= after)
        .is_some_and(|token| token.kind() == K::ColonColon)
}

fn bare_alias(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn direct_tokens(node: &SyntaxNode) -> impl Iterator<Item = fret_syntax::SyntaxToken> + '_ {
    node.children_with_tokens()
        .filter_map(|element| match element {
            SyntaxElement::Token(token) if !token.kind().is_trivia() => Some(token),
            _ => None,
        })
}

fn byte_span(range: fret_syntax::TextRange) -> ByteSpan {
    ByteSpan {
        start: range.start as usize,
        end: range.end as usize,
    }
}

fn class_edit(source: &str, span: ByteSpan) -> Option<TextEdit> {
    let parsed = fret_syntax::parse(source);
    let property = parsed.root().descendants().find(|node| {
        node.kind() == K::Property
            && node
                .children()
                .any(|key| key.kind() == K::SurfaceKey && key.text() == "class")
            && node.children().any(|bind| {
                bind.kind() == K::Binding
                    && bind.children().any(|expr| byte_span(expr.range()) == span)
            })
    })?;
    let expr = source.get(span.start..span.end)?;
    Some(TextEdit {
        start: property.range().start as usize,
        end: span.end,
        replacement: format!("@class(active, ({expr}) == \"active\")"),
    })
}

fn authored_motion(diagnostic: &mut Diagnostic, source: &str) {
    let parsed = fret_syntax::parse(source);
    let at = diagnostic.span.start as u32;
    let directive = parsed.root().descendants().find_map(|node| {
        let range = node.range();
        if !matches!(node.kind(), K::DirectiveAttachment | K::StandaloneLeaf)
            || !(range.start <= at && at < range.end)
        {
            return None;
        }
        let text = node.text();
        let directive = ["@cue", "@transition", "@animation"]
            .into_iter()
            .find(|key| {
                text.strip_prefix(key).is_some_and(|rest| {
                    rest.starts_with('(') || rest.starts_with(char::is_whitespace)
                })
            })?;
        Some((directive, node))
    });
    if let Some((directive, node)) = directive {
        let message = &mut diagnostic.message;
        for name in [
            "\"style\"",
            "`style`",
            "attached style",
            "style directive",
            "`exit`",
            "`transition`",
            "`animation`",
        ] {
            *message = message.replace(name, directive);
        }
        if directive == "@cue"
            && let Some(trigger) = node.descendants().find(|node| node.kind() == K::SurfaceKey)
        {
            let lowered = format!("cue-{}", trigger.text());
            for quote in ['`', '"'] {
                *message = message.replace(&format!("{quote}{lowered}{quote}"), directive);
            }
        }
    }
}
