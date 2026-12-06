use fret_data::schema::{PropType, TagDescriptor, canonical_property, property_kind};
use fret_syntax::{ParseLimits, lexer::LexToken};

use super::*;
use crate::{
    catalog::canonical_descriptor_property,
    semantic::index::{child, name, trimmed},
};

const PROPERTY: &str = "machine.css-property";
const SELECTOR: &str = "machine.css-selector";
const HTML: &str = "machine.html-tag";

pub(super) fn proposals(analysis: &Analysis<'_>, root: &SyntaxNode, out: &mut Vec<Proposal>) {
    let mut styles = Vec::new();
    for node in root.descendants() {
        if under(&node, &[K::OpaqueTree, K::ErrorNode]).is_some() {
            continue;
        }
        let proposal = match node.kind() {
            K::Property | K::Actual => property(analysis, &node),
            K::Node => bare_html(analysis, &node),
            K::SharedStyle | K::InlineStyle => {
                if let Some(open) = tokens(&node).find(|token| token.kind() == K::LParen) {
                    styles.push(open.range().end);
                }
                None
            }
            K::PredRun
                if node
                    .parent()
                    .is_some_and(|parent| parent.kind() == K::NestedStyle) =>
            {
                styles.push(node.range().start);
                None
            }
            _ => None,
        };
        out.extend(proposal);
    }
    let index = analysis.index();
    if styles.is_empty() && index.parse().is_ok() {
        return;
    }
    let lexed = fret_syntax::lexer::lex(index.source(), ParseLimits::default());
    let tokens: Vec<_> = lexed
        .tokens
        .into_iter()
        .filter(|token| !token.kind.is_trivia() && token.kind != K::Eof)
        .collect();
    for offset in styles {
        let start = tokens.partition_point(|token| token.range.start < offset);
        if let Some((range, reason)) = css_selector(analysis, &tokens[start..]) {
            out.push(Proposal::new(
                SELECTOR,
                Severity::Error,
                range,
                reason,
                SELECTOR_FIX,
            ));
        }
    }
    if !index.parse().is_ok() {
        markup(index, &tokens, out);
    }
}

fn property(analysis: &Analysis<'_>, site: &SyntaxNode) -> Option<Proposal> {
    let (key, key_range) = bindings::binding_key(site)?;
    let owner = under(site, &[K::Node, K::SharedStyle]);
    let resolved = owner
        .filter(|node| node.kind() == K::Node)
        .map(|node| analysis.tag(&name(node)?, node.range().start as usize));
    let descriptor = match resolved {
        Some(Some(Some(ProjectedTag::Descriptor(tag)))) => Some(tag),
        Some(None | Some(Some(ProjectedTag::Template { .. }))) if site.kind() == K::Actual => {
            return None;
        }
        _ => None,
    };
    let owner = descriptor.map_or("", |tag| tag.key.as_str());
    let native_kind = |key| property_kind(owner, key, &[]);
    let known = |key| {
        descriptor
            .and_then(|tag| canonical_descriptor_property(tag, key))
            .is_some()
            || native_kind(key).is_some()
    };
    let (_, value) = bindings::read_binding(site)?;
    let (value_text, value_range) = trimmed(&value);
    let keyword = css_keyword(&value);

    if key.starts_with("on-")
        || !known(&key) && matches!(key.as_str(), "onClick" | "onclick" | "onChange")
    {
        return Some(Proposal::new(
            PROPERTY,
            Severity::Error,
            key_range,
            format!("`{key}` is an event property in a Fret body."),
            "Use the descriptor's event with `on event(payload) => emit action(payload)`.",
        ));
    }
    if !known(&key) {
        let rename = match key.as_str() {
            "background-color" => Some("bg"),
            "border-radius" => Some("radius"),
            "border-top-left-radius" => Some("radius-top-left"),
            "border-top-right-radius" => Some("radius-top-right"),
            "border-bottom-left-radius" => Some("radius-bottom-left"),
            "border-bottom-right-radius" => Some("radius-bottom-right"),
            "font-color" => Some("color"),
            "className" => Some("class"),
            "object-fit" => Some("fit"),
            _ => None,
        };
        if let Some(target) = rename {
            let mut proposal = Proposal::new(
                PROPERTY,
                Severity::Error,
                key_range,
                format!("`{key}` is not a Fret property here."),
                format!("Use `{target}` with a value accepted by its descriptor."),
            );
            if known(target) && !has_property(site, descriptor, target) {
                let mut edits = vec![edit(key_range, target)];
                if let (Some(PropType::Enum(values)), Some(word)) = (native_kind(target), &keyword)
                    && value.kind() != K::LiteralExpr
                    && values.contains(&word.as_str())
                    && !reads_value(analysis, &value)
                {
                    edits.push(edit(value_range, quote(word)?));
                }
                proposal = proposal.with_edits(FixConfidence::High, edits);
            }
            return Some(proposal);
        }
        let (replacement, hint) = match key.as_str() {
            "overflow" => (
                (matches!(keyword.as_deref(), Some("hidden" | "clip"))
                    && !reads_value(analysis, &value))
                .then_some(("clip-children", "true")),
                "Use `clip-children: true` for clipping or a `scroll_view` with `scroll-axis` for scrolling. These differ in layout and input behavior.",
            ),
            "overflow-x" | "overflow-y" => (
                None,
                "Use an axis-specific `scroll_view` for scrolling. `clip-children` clips both axes.",
            ),
            "pointer-events" => (
                (keyword.as_deref() == Some("none") && !reads_value(analysis, &value))
                    .then_some(("pointer-filter", "\"ignore-tree\"")),
                "Use `pointer-filter`. Review `ignore-self` versus `ignore-tree` according to whether descendants should receive pointer input.",
            ),
            "flex" => (
                None,
                "Choose explicit `flex-grow`, `flex-shrink` and `flex-basis` values.",
            ),
            "style" => (
                None,
                "Use a Fret `style { ... }` block instead of a CSS string.",
            ),
            _ => return None,
        };
        let mut proposal = Proposal::new(
            PROPERTY,
            Severity::Error,
            key_range,
            format!("`{key}` uses a web property rather than a Fret property."),
            hint,
        );
        if let Some((target, replacement)) = replacement
            && known(target)
            && !has_property(site, descriptor, target)
        {
            proposal = proposal.with_edits(
                FixConfidence::NeedsReview,
                vec![edit(key_range, target), edit(value_range, replacement)],
            );
        }
        return Some(proposal);
    }

    let word = keyword?;
    let Some(PropType::Enum(values)) = native_kind(&key) else {
        return None;
    };
    const ALIGN_HINT: &str = "Verify alignment for reversed axes and writing directions.";
    let (replacement, hint) = match (canonical_property(owner, &key), word.as_str()) {
        (
            "align-items" | "align-self" | "align-content" | "justify-content" | "justify-items"
            | "justify-self",
            "flex-start",
        ) => (Some("start"), ALIGN_HINT),
        (
            "align-items" | "align-self" | "align-content" | "justify-content" | "justify-items"
            | "justify-self",
            "flex-end",
        ) => (Some("end"), ALIGN_HINT),
        ("flex-wrap" | "white-space", "no-wrap") => (Some("nowrap"), ""),
        ("align-items" | "align-self", "bottom-left") => (
            None,
            "Choose `end` for end alignment or `baseline` for baseline alignment, and set horizontal alignment independently.",
        ),
        ("display", "block" | "inline" | "inline-block" | "inline-flex" | "inline-grid") => (
            None,
            "Choose `row`, `col`, `grid`, or `box` by layout intent. Fret does not implement CSS inline or block formatting contexts.",
        ),
        _ => return None,
    };
    if values.contains(&word.as_str())
        || (value.kind() != K::LiteralExpr && value_text.contains(char::is_whitespace))
        || reads_value(analysis, &value)
    {
        return None;
    }
    let mut proposal = Proposal::new(
        PROPERTY,
        Severity::Error,
        value_range,
        format!("`{word}` is not an enum value for Fret `{key}`."),
        hint,
    );
    if let Some(replacement) = replacement.filter(|replacement| values.contains(replacement)) {
        let quoted = quote(replacement)?;
        let confidence = if hint.is_empty() {
            proposal.fix = format!("Use `{quoted}`.");
            FixConfidence::High
        } else {
            proposal.fix = format!("Use `{quoted}`. {hint}");
            FixConfidence::NeedsReview
        };
        proposal = proposal.with_edits(confidence, vec![edit(value_range, quoted)]);
    }
    (!proposal.fix.is_empty()).then_some(proposal)
}

fn reads_value(analysis: &Analysis<'_>, expression: &SyntaxNode) -> bool {
    expression.descendants().any(|part| {
        bindings::bare_value(&part).is_some_and(|value| {
            analysis
                .value(value.text(), value.range().start as usize)
                .is_some()
                || bindings::has_pattern_shadow(&part, value.text())
        })
    })
}

fn css_keyword(value: &SyntaxNode) -> Option<String> {
    let text = value.text().trim();
    let word = fret_syntax::decode_string_literal(text).unwrap_or_else(|| text.to_owned());
    (!word.is_empty()
        && word
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'-'))
    .then_some(word)
}

fn quote(value: &str) -> Option<String> {
    serde_json::to_string(value).ok()
}

fn has_property(site: &SyntaxNode, tag: Option<&TagDescriptor>, target: &str) -> bool {
    let canonical = |key: &str| {
        tag.and_then(|tag| canonical_descriptor_property(tag, key))
            .map_or_else(
                || canonical_property("", key).to_owned(),
                |prop| prop.key.clone(),
            )
    };
    let target = canonical(target);
    let Some(parent) = site.parent() else {
        return true;
    };
    let parent = if parent.kind() == K::Actuals {
        parent.parent().unwrap_or(parent)
    } else {
        parent
    };
    let siblings: Vec<_> = if parent.kind() == K::Node {
        bindings::bindings(parent).collect()
    } else {
        parent
            .children()
            .filter(|node| node.kind() == K::Property)
            .collect()
    };
    siblings.iter().any(|sibling| {
        sibling.range() != site.range()
            && bindings::binding_key(sibling).is_some_and(|(key, _)| canonical(&key) == target)
    })
}

const SELECTOR_FIX: &str = "Match a single node. Project state with `@visual-from` or `@fact`, use a public `::part(name)`, or author a real node instead of a pseudo-element.";

fn css_selector(
    analysis: &Analysis<'_>,
    selector: &[LexToken],
) -> Option<(TextRange, &'static str)> {
    let source = analysis.index().source();
    let mut depth = 0u32;
    let mut attribute = 0u32;
    let mut previous: Option<LexToken> = None;
    for (index, &token) in selector.iter().enumerate() {
        match token.kind {
            K::LBrace | K::RBrace | K::Semicolon => break,
            K::RParen if depth == 0 => break,
            K::LParen => depth += 1,
            K::RParen => depth -= 1,
            K::LBracket => attribute += 1,
            K::RBracket => attribute = attribute.saturating_sub(1),
            _ => {}
        }
        if let Some(left) = previous
            && (attribute == 0 || token.kind == K::LBracket && attribute == 1)
        {
            if matches!(token.kind, K::Gt | K::Plus) || lex_text(source, token) == "~" {
                return Some((
                    token.range,
                    "CSS combinators are not part of Fret selectors.",
                ));
            }
            if left.range.end < token.range.start
                && matches!(
                    left.kind,
                    K::Ident | K::NumCandidate | K::RBracket | K::RParen
                )
                && matches!(
                    token.kind,
                    K::Dot | K::Colon | K::LBracket | K::Ident | K::Amp
                )
            {
                return Some((
                    TextRange::new(left.range.end, token.range.end),
                    "A CSS descendant selector would match more than one node.",
                ));
            }
        }
        if attribute == 0
            && matches!(token.kind, K::Colon | K::ColonColon)
            && let Some(&right) = selector.get(index + 1)
            && token.range.end == right.range.start
        {
            let suffix = lex_text(source, right);
            let unsupported = match (token.kind, suffix) {
                (K::Colon, "has") => selector
                    .get(index + 2)
                    .is_some_and(|open| open.kind == K::LParen),
                (K::ColonColon, "before" | "after") => {
                    let qualified = selector.get(index.wrapping_sub(1)).filter(|left| {
                        left.kind == K::Ident
                            && left.range.end == token.range.start
                            && (index < 2 || selector[index - 2].kind == K::Comma)
                    });
                    qualified.is_none_or(|left| {
                        let name = format!("{}::{suffix}", lex_text(source, *left));
                        matches!(analysis.tag(&name, left.range.start as usize), Some(None))
                    })
                }
                _ => false,
            };
            if unsupported {
                return Some((
                    TextRange::new(token.range.start, right.range.end),
                    "Fret selectors do not support this CSS pseudo-element or relational predicate.",
                ));
            }
        }
        previous = Some(token);
    }
    None
}

fn html_tag(tag: &str) -> Option<(&'static str, &'static str)> {
    match tag {
        "div" | "section" | "article" | "main" | "header" | "footer" => Some((
            "col",
            "Use a Fret layout node such as `col` or `box`. Review layout and semantic roles.",
        )),
        "span" | "p" => Some((
            "text",
            "Use `text(\"…\")` for static text or `rich_text` for mixed content.",
        )),
        "img" => Some((
            "sprite",
            "Use `sprite` with a registered `texture` asset and author its accessible description.",
        )),
        "textarea" => Some((
            "text_area",
            "Use `text_area` with typed state and the appropriate edit route.",
        )),
        "input" | "label" | "form" | "button" | "a" | "select" | "option" | "ul" | "ol" | "li"
        | "h1" | "h2" | "h3" | "br" => Some((
            "",
            "Choose a Fret descriptor or template with the required interaction and semantics; HTML tags and attributes are not supported.",
        )),
        _ => None,
    }
}

fn bare_html(analysis: &Analysis<'_>, node: &SyntaxNode) -> Option<Proposal> {
    let head = child(node, K::Name)?;
    let (tag, range) = trimmed(&head);
    let (target, hint) = html_tag(tag)?;
    if !matches!(analysis.tag(tag, range.start as usize), Some(None)) {
        return None;
    }
    let mut proposal = Proposal::new(
        HTML,
        Severity::Error,
        range,
        format!("`{tag}` is an HTML tag, not a declared Fret node."),
        hint,
    );
    if !target.is_empty()
        && matches!(
            analysis.tag(target, range.start as usize),
            Some(Some(ProjectedTag::Descriptor(tag))) if tag.package == "fret-data"
        )
        && !node
            .children()
            .any(|child| matches!(child.kind(), K::Property | K::Actuals) && target == "sprite")
    {
        proposal = proposal.with_edits(FixConfidence::NeedsReview, vec![edit(range, target)]);
    }
    Some(proposal)
}

fn markup(index: &DocumentIndex, tokens: &[LexToken], out: &mut Vec<Proposal>) {
    let source = index.source();
    for diagnostic in index.parse().diagnostics().iter().filter(|item| {
        item.code == fret_syntax::DiagnosticCode::UnexpectedToken
            && item.message == "expected body item"
    }) {
        let start = tokens.partition_point(|token| token.range.start < diagnostic.range.start);
        let Some([open, tag, rest @ ..]) = tokens.get(start..) else {
            continue;
        };
        if open.kind != K::Lt || tag.kind != K::Ident || open.range.end != tag.range.start {
            continue;
        }
        let spelling = lex_text(source, *tag);
        let Some((target, hint)) = html_tag(spelling) else {
            continue;
        };
        let mut proposal = Proposal::new(
            HTML,
            Severity::Error,
            TextRange::new(open.range.start, tag.range.end),
            format!("`<{spelling}>` is HTML markup, not Fret syntax."),
            hint,
        );
        if let Some(edits) = simple_markup(source, tag, rest, open.range.start, target) {
            proposal = proposal.with_edits(FixConfidence::NeedsReview, edits);
        }
        out.push(proposal);
    }
}

fn simple_markup(
    source: &str,
    tag: &LexToken,
    rest: &[LexToken],
    start: u32,
    target: &str,
) -> Option<Vec<TextEdit>> {
    if !matches!(target, "col" | "text") {
        return None;
    }
    let (index, close_head) = rest
        .iter()
        .take_while(|token| !matches!(token.kind, K::Lt | K::LBrace | K::RBrace))
        .enumerate()
        .find(|(_, token)| token.kind == K::Gt)?;
    let (attributes, remainder) = rest[..index].as_chunks::<3>();
    if !remainder.is_empty() {
        return None;
    }
    let mut attrs = BTreeMap::new();
    for [key, equal, value] in attributes {
        let key = lex_text(source, *key);
        let value_text = lex_text(source, *value);
        if !matches!(key, "id" | "class")
            || equal.kind != K::Eq
            || value.kind != K::String
            || value_text.contains(['&', '\\', '\n', '\r'])
            || attrs.insert(key, value_text).is_some()
        {
            return None;
        }
    }
    let opening = TextRange::new(start, close_head.range.end);
    let opening_text = source.get(opening.start as usize..opening.end as usize)?;
    if opening_text.contains("//") || opening_text.contains("/*") {
        return None;
    }
    let tail = &rest[index + 1..];
    let close_index = tail.iter().position(|token| token.kind == K::Lt)?;
    let [less, slash, name, more, ..] = &tail[close_index..] else {
        return None;
    };
    if slash.kind != K::Slash
        || name.kind != K::Ident
        || more.kind != K::Gt
        || lex_text(source, *name) != lex_text(source, *tag)
    {
        return None;
    }
    let content = source.get(close_head.range.end as usize..less.range.start as usize)?;
    let plain = !content.contains(['<', '>', '&', '{', '}', '\r', '\n', '"']);
    let attrs = attrs
        .into_iter()
        .map(|(key, value)| format!("{key}: {value}; "))
        .collect::<String>();
    let range = TextRange::new(start, more.range.end);
    if target == "text" {
        if !plain {
            return None;
        }
        let text = quote(content)?;
        let text = if attrs.is_empty() {
            format!("text({text})")
        } else {
            format!("text({text}) {{ {attrs}}}")
        };
        return Some(vec![edit(range, text)]);
    }
    if plain && !content.trim().is_empty() {
        return Some(vec![edit(
            range,
            format!("col {{ {attrs}text({}) }}", quote(content)?),
        )]);
    }
    Some(vec![
        edit(opening, format!("col {{ {attrs}")),
        edit(TextRange::new(less.range.start, more.range.end), "}"),
    ])
}

fn lex_text(source: &str, token: LexToken) -> &str {
    source
        .get(token.range.start as usize..token.range.end as usize)
        .unwrap_or_default()
}
