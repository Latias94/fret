use fret_data::{
    BlueprintEntry, BlueprintNode, PropExpr, UiBlueprint, UiValue, patch::CustomTagSpec,
};

use crate::Diagnostic;

pub(crate) fn skin_contracts(
    blueprint: &UiBlueprint,
    uri: &str,
    tags: &[CustomTagSpec],
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let styles: Vec<_> = std::iter::once(blueprint.declarations.as_slice())
        .chain(descendants(&blueprint.declarations).map(|node| node.children.as_slice()))
        .flat_map(|siblings| {
            siblings
                .iter()
                .filter(|node| node.tag == "style")
                .map(move |style| (style, siblings))
        })
        .collect();
    for control in descendants(&blueprint.declarations) {
        let Some(spec) = tags.iter().find(|spec| spec.tag == control.tag) else {
            continue;
        };
        let mut parts = Vec::new();
        let complete = collect_parts(blueprint, &control.children, tags, &mut parts, 0);
        let mut row_parts = Vec::new();
        let has_authored_row = text(control.prop("row-template"))
            .and_then(|name| template(blueprint, control, name))
            .is_some_and(|row| collect_parts(blueprint, &row.children, tags, &mut row_parts, 0));
        for (action, part, scope, complete) in [
            (
                "rename",
                "input",
                &row_parts,
                has_authored_row && control.tag == "tree_view",
            ),
            ("close", "close", &parts, complete && control.tag == "tabs"),
        ] {
            if !complete
                || !spec.ports().iter().any(|port| port.name == action)
                || !spec.parts().iter().any(|spec| spec.name == part)
            {
                continue;
            }
            let port = format!("on-{action}");
            if let Some(entry) = control.prop(&port)
                && !matches!(entry.value, PropExpr::Literal(UiValue::Null))
                && !scope.iter().any(|node| match text(node.prop("part")) {
                    Some("tab") if action == "close" => true,
                    name => name == Some(part),
                })
            {
                let example = if part == "input" {
                    "text_input part=input"
                } else {
                    "button part=close"
                };
                diagnostics.push(Diagnostic::warning(
                    blueprint,
                    entry.span,
                    uri,
                    "W102_ACTION_WITHOUT_PART",
                    format!("`{port}` on `{}` has no `part={part}`", control.tag),
                    format!("add `{example}` to the {} skin", control.tag),
                ));
            }
        }
        let control_parts = parts.into_iter().map(|part| (part, false));
        let row_parts = row_parts.into_iter().map(|part| (part, true));
        for (part, row) in control_parts.chain(row_parts) {
            let Some(name) = text(part.prop("part")) else {
                continue;
            };
            let Some(projection) = spec
                .projections()
                .iter()
                .find(|p| p.part.is_some_and(|id| id.0 == name))
            else {
                continue;
            };
            let editable = name == "input"
                && matches!(
                    control.tag.as_str(),
                    "drag_number" | "tree_view" | "combobox" | "autocomplete" | "command_palette"
                );
            if editable
                && control.tag != "drag_number"
                && !matches!(
                    part.tag.as_str(),
                    "text" | "text_input" | "text-input" | "text_area" | "text-area"
                )
            {
                diagnostics.push(Diagnostic::warning(
                    blueprint,
                    part.span,
                    uri,
                    "W103_CONTROL_PART_AFFORDANCE",
                    format!(
                        "`{}` supplies `{}`'s editable `part=input` with a non-text node",
                        part.tag, control.tag
                    ),
                    "use `text_input part=input`".to_owned(),
                ));
            }
            if row
                && control.tag == "tree_view"
                && name == "input"
                && let Some(binding) = part.prop("bind:value").or_else(|| {
                    part.children
                        .iter()
                        .rfind(|node| node.tag == "bind:value")?
                        .arg(0)
                })
            {
                diagnostics.push(Diagnostic::warning(
                    blueprint,
                    binding.span,
                    uri,
                    "W103_CONTROL_PART_AFFORDANCE",
                    "`tree_view` owns the rename editor's value".to_owned(),
                    "remove `bind:value` from the row's `part=input`".to_owned(),
                ));
            }
            for &(style, siblings) in &styles {
                let Some(selector) = text(style.arg(0)) else {
                    continue;
                };
                if !style_visible(style, part) || !matches_part(selector, part, name) {
                    continue;
                }
                if control.tag == "select"
                    && name == "option"
                    && projection.state_attrs.contains(&"data-active")
                    && let Some(replacement) = active_option_selector(selector)
                    && !has_projection_rule(siblings, style, part, &replacement)
                {
                    diagnostics.push(Diagnostic::warning(blueprint, style.span, uri, "W101_UNSTYLED_CONTROL_STATE",
                        "`select` keeps focus on `part=trigger` and projects active options with `data-active`".to_owned(),
                        format!("use `{replacement}`")));
                }
                if editable
                    && control.tag == "drag_number"
                    && positive_pseudo(selector, "indeterminate").next().is_some()
                    && part.prop("placeholder").is_none()
                    && !has_null_display(part)
                    && !descendants(&control.children).any(has_null_display)
                    && !styles.iter().any(|(style, _)| {
                        style_visible(style, part)
                            && text(style.arg(0))
                                .is_some_and(|selector| matches_part(selector, part, name))
                            && style.children.iter().any(|prop| prop.tag == "placeholder")
                    })
                {
                    diagnostics.push(Diagnostic::warning(
                        blueprint,
                        style.span,
                        uri,
                        "W103_CONTROL_PART_AFFORDANCE",
                        "the indeterminate editor has no placeholder or null display fallback"
                            .to_owned(),
                        "set `placeholder=\"—\"` on `part=input`".to_owned(),
                    ));
                }
            }
        }
    }
    diagnostics
}

fn style_visible(style: &BlueprintNode, part: &BlueprintNode) -> bool {
    style.exported || style.span.file_id == part.span.file_id
}

fn has_projection_rule(
    siblings: &[BlueprintNode],
    style: &BlueprintNode,
    part: &BlueprintNode,
    replacement: &str,
) -> bool {
    siblings.iter().any(|candidate| {
        candidate.tag == "style"
            && style_visible(candidate, part)
            && (candidate.span.file_id == style.span.file_id
                || candidate.span.file_id == part.span.file_id)
            && text(candidate.arg(0)).is_some_and(|selector| {
                selector == replacement
                    || selector.replace("[data-active='true']", "[data-active=\"true\"]")
                        == replacement
            })
            && same_recipe(&style.children, &candidate.children)
    })
}

fn same_recipe(left: &[BlueprintNode], right: &[BlueprintNode]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(a, b)| {
            a.tag == b.tag
                && a.exported == b.exported
                && a.entries.len() == b.entries.len()
                && a.entries.iter().zip(b.entries.iter()).all(|(a, b)| {
                    a.name == b.name && a.value == b.value && a.annotation == b.annotation
                })
                && same_recipe(&a.children, &b.children)
        })
}

fn has_null_display(node: &BlueprintNode) -> bool {
    ["value", "text", "when"].into_iter().any(|name| {
        match node.prop(name).map(|entry| &entry.value) {
            Some(PropExpr::Binding(expr) | PropExpr::Expression(expr)) => {
                expr.contains("null") && (expr.contains('?') || name == "when")
            }
            _ => false,
        }
    })
}

fn matches_part(selector: &str, part: &BlueprintNode, name: &str) -> bool {
    let Some(attrs) = fret_data::schema::selector_variants(selector) else {
        return false;
    };
    let prefix = selector.split([':', '[']).next().unwrap_or_default();
    let class = text(part.prop("class"));
    let id = text(part.prop("id"));
    let mut pieces = prefix.split_inclusive(['.', '#']).peekable();
    let mut marker = None;
    while let Some(piece) = pieces.next() {
        let value = piece.trim_end_matches(['.', '#']);
        let matches = match marker {
            Some(b'.') => {
                class.is_some_and(|class| class.split_whitespace().any(|item| item == value))
            }
            Some(b'#') => id == Some(value),
            _ => value.is_empty() || value == "*" || value == part.tag,
        };
        if !matches {
            return false;
        }
        marker = piece.as_bytes().last().copied();
        if pieces.peek().is_none() && matches!(marker, Some(b'.' | b'#')) {
            return false;
        }
    }
    let selector_part = top_level_colons(selector).find_map(|start| {
        selector[start..]
            .strip_prefix("::part(")?
            .split_once(')')
            .map(|(part, _)| part)
    });
    if selector_part.is_some_and(|part| part != name)
        || attrs.iter().any(|(attr, expected)| {
            attr == "part" && expected.as_deref().is_some_and(|part| part != name)
        })
    {
        return false;
    }
    selector_part.is_some()
        || attrs.iter().any(|(attr, _)| attr == "part")
        || prefix.contains(['.', '#'])
}

fn active_option_selector(selector: &str) -> Option<String> {
    let positions: Vec<_> = positive_pseudo(selector, "focus-visible").collect();
    if positions.is_empty() {
        return None;
    }
    let mut replacement = selector.to_owned();
    for start in positions.into_iter().rev() {
        replacement.replace_range(
            start..start + ":focus-visible".len(),
            "[data-active=\"true\"]",
        );
    }
    Some(replacement)
}

fn positive_pseudo<'a>(selector: &'a str, name: &'a str) -> impl Iterator<Item = usize> + 'a {
    top_level_colons(selector).filter(move |&start| {
        selector[start + 1..]
            .strip_prefix(name)
            .is_some_and(|tail| {
                !tail.starts_with(|ch: char| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
            })
    })
}

fn top_level_colons(selector: &str) -> impl Iterator<Item = usize> + '_ {
    let mut depth = 0;
    let mut quote = None;
    selector.char_indices().filter_map(move |(start, ch)| {
        if let Some(delimiter) = quote {
            if delimiter == ch {
                quote = None;
            }
        } else {
            match ch {
                '\'' | '"' => quote = Some(ch),
                '[' | '(' => depth += 1,
                ']' | ')' => depth -= 1,
                ':' if depth == 0 => return Some(start),
                _ => {}
            }
        }
        None
    })
}

fn collect_parts<'a>(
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
        if node.tag == "use" {
            complete &= text(node.arg(0))
                .and_then(|name| template(blueprint, node, name))
                .is_some_and(|template| {
                    collect_parts(blueprint, &template.children, tags, parts, depth + 1)
                });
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

fn template<'a>(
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

fn descendants(nodes: &[BlueprintNode]) -> Box<dyn Iterator<Item = &BlueprintNode> + '_> {
    Box::new(
        nodes
            .iter()
            .flat_map(|node| std::iter::once(node).chain(descendants(&node.children))),
    )
}

fn text(entry: Option<&BlueprintEntry>) -> Option<&str> {
    entry?.as_str()
}
