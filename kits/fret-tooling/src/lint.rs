use fret_core::{FocusMode, NodeStyle, layout::Length};
use fret_data::{
    BlueprintEntry, BlueprintError, BlueprintNode, PropExpr, SourceSpan, UiBlueprint, UiValue,
    patch::CustomTagSpec,
};
use fret_syntax::{
    SyntaxKind as K,
    ast::{AstNode, Expr},
};

use crate::{
    Diagnostic,
    compiler_diagnostics::{Palettes, palette_package},
    semantic::index::{child, key, trimmed},
};

const POPUP_COLLECTIONS: &[&str] = &[
    "select",
    "combobox",
    "autocomplete",
    "command_palette",
    "menu",
    "context_menu",
];
const MODALS: &[&str] = &["dialog", "alert_dialog", "sheet", "drawer"];
const ANCHORED_OVERLAYS: &[&str] = &["popover", "hover_card", "tooltip", "menu", "context_menu"];
const SCROLL_PROPS: &[&str] = &["overscroll-behavior", "scroll-axis"];
const ORIGIN_PROPS: &[&str] = &["origin-x", "origin-y"];
const DUPLICATE_PART: &str = "W110_DUPLICATE_PART_ANNOTATION";
const REMOVE_DUPLICATE_PART: &str = "remove the duplicate @part annotation";

pub(crate) fn skin_contracts(
    blueprint: &UiBlueprint,
    uri: &str,
    tags: &[CustomTagSpec],
    palettes: &Palettes,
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
    let mut lint = SkinLint {
        blueprint,
        uri,
        diagnostics: Vec::new(),
    };
    lint.shared_styles(palettes);
    for control in descendants(&blueprint.declarations) {
        lint.node(control);
        let Some(spec) = tags.iter().find(|spec| spec.tag == control.tag) else {
            continue;
        };
        let mut parts = Vec::new();
        let complete = collect_parts(blueprint, &control.children, tags, &mut parts, 0);
        lint.control(control, &parts, tags, complete);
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
                    "text_input @part(input)"
                } else {
                    "button @part(close)"
                };
                diagnostics.push(Diagnostic::warning(
                    blueprint,
                    entry.span,
                    uri,
                    "W102_ACTION_WITHOUT_PART",
                    format!("`{port}` on `{}` has no `@part({part})`", control.tag),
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
                        "`{}` supplies `{}`'s editable `@part(input)` with a non-text node",
                        part.tag, control.tag
                    ),
                    "use `text_input @part(input)`".to_owned(),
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
                    "remove `bind:value` from the row's `@part(input)`".to_owned(),
                ));
            }
            for &(style, siblings) in &styles {
                let Some(selector) = text(style.arg(0)) else {
                    continue;
                };
                if !style_visible(style, part) || !matches_part(selector, part, name) {
                    continue;
                }
                if POPUP_COLLECTIONS[..4].contains(&control.tag.as_str())
                    && name == "option"
                    && projection.state_attrs.contains(&"data-active")
                    && let Some(replacement) = active_option_selector(selector)
                    && !has_projection_rule(siblings, style, part, &replacement)
                {
                    diagnostics.push(Diagnostic::warning(
                        blueprint,
                        style.span,
                        uri,
                        "W101_UNSTYLED_CONTROL_STATE",
                        format!(
                            "`{}` projects active `@part(option)` nodes with `data-active`",
                            control.tag
                        ),
                        format!("use `{replacement}`"),
                    ));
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
                        "set `placeholder=\"—\"` on `@part(input)`".to_owned(),
                    ));
                }
            }
        }
    }
    diagnostics.extend(lint.diagnostics);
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
            Some(PropExpr::Expression(expr)) => {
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
    if !matches_prefix(prefix, part) {
        return false;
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

fn matches_prefix(prefix: &str, part: &BlueprintNode) -> bool {
    let id = text(part.prop("id"));
    let mut pieces = prefix.split_inclusive(['.', '#']).peekable();
    let mut marker = None;
    while let Some(piece) = pieces.next() {
        let value = piece.trim_end_matches(['.', '#']);
        let matches = match marker {
            Some(b'.') => has_class(part, value),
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
    true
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

fn template_call<'a>(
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

struct SkinLint<'a> {
    blueprint: &'a UiBlueprint,
    uri: &'a str,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> SkinLint<'a> {
    fn warn(
        &mut self,
        span: SourceSpan,
        code: &'static str,
        message: impl Into<String>,
        fix: &str,
    ) {
        self.diagnostics.push(Diagnostic::warning(
            self.blueprint,
            span,
            self.uri,
            code,
            message.into(),
            fix.to_owned(),
        ));
    }

    fn node(&mut self, node: &'a BlueprintNode) {
        if plain_primitive(node) {
            for &name in SCROLL_PROPS {
                if let Some(prop) = node.prop(name)
                    && self.ineffective_scroll_prop(node, name)
                {
                    self.scroll_warning(prop.span, name);
                }
            }
        }
        if let Some(definition) = template_call(self.blueprint, node) {
            if let Some(items) = node
                .prop("items")
                .filter(|entry| nonempty_list(&entry.value))
                && node
                    .children
                    .iter()
                    .any(|slot| items_slot(slot) && has_slot_body(slot))
                && projected_items_slot(self.blueprint, &definition.children)
            {
                self.warn(items.span, "W109_SLOT_SHADOWS_DATA_PROP",
                    "the supplied `items` slot replaces the fallback for the `items` argument",
                    "provide either declarative items or custom slot items, not both (slot items shadows the items prop)");
            }
            if let Some(request) = dismiss_request(node)
                && !has_handler(node, "dismiss")
                && forwards_dismiss_request(definition, request.name.as_deref().unwrap_or_default())
            {
                self.dismiss_warning(request);
            }
        }
    }

    fn scroll_warning(&mut self, span: SourceSpan, name: &str) {
        self.warn(
            span,
            "W104_INEFFECTIVE_SCROLL_PROP",
            format!("`{name}` is authored on a non-scrolling primitive"),
            "switch the container to scroll_view or remove the no-op scroll property",
        );
    }

    fn ineffective_scroll_prop(&self, node: &BlueprintNode, name: &str) -> bool {
        if text(node.prop("scroll-mode")) == Some("never") {
            return true;
        }
        // Core can scroll a primitive when an axis is authored and it has something to scroll.
        if name == "scroll-axis" {
            return node
                .children
                .iter()
                .all(|child| matches!(child.tag.as_str(), "style" | "on"))
                && node.tag == "box"
                && node.arg(0).is_none();
        }
        node.prop("scroll-axis").is_none()
            && !self
                .matching_styles(node)
                .any(|style| style_prop(style, "scroll-axis").is_some())
    }

    fn shared_styles(&mut self, palettes: &Palettes) {
        let nodes: Vec<_> = descendants(&self.blueprint.declarations)
            .filter(|node| {
                node.prop("class").is_some()
                    || node.entries.iter().any(|entry| {
                        entry
                            .name
                            .as_deref()
                            .is_some_and(|name| name.starts_with("class:"))
                    })
            })
            .collect();
        for style in self.blueprint.declarations("style") {
            let Some(selector) = single_selector(style) else {
                continue;
            };
            if let Some(class) = selector.strip_prefix('.').filter(|class| identifier(class))
                && !style.exported
                && SCROLL_PROPS
                    .iter()
                    .any(|name| style_prop(style, name).is_some())
            {
                let targets: Vec<_> = nodes
                    .iter()
                    .copied()
                    .filter(|node| {
                        node.span.file_id == style.span.file_id && could_have_class(node, class)
                    })
                    .collect();
                let forwarded = descendants(&self.blueprint.declarations).any(|node| {
                    node.span.file_id == style.span.file_id
                        && node.tag == "@root"
                        && could_have_class(node, class)
                });
                if !forwarded && targets.iter().any(|node| has_class(node, class)) {
                    for &name in SCROLL_PROPS {
                        if let Some(prop) = style_prop(style, name)
                            && targets.iter().all(|node| {
                                plain_primitive(node) && self.ineffective_scroll_prop(node, name)
                            })
                        {
                            self.scroll_warning(prop.span, name);
                        }
                    }
                }
            }
            self.inset_shadow(style, selector, palettes);
        }
    }

    fn matching_styles(
        &self,
        node: &'a BlueprintNode,
    ) -> impl Iterator<Item = &'a BlueprintNode> + '_ {
        self.blueprint
            .declarations("style")
            .filter(move |style| {
                style_visible(style, node)
                    && single_selector(style).is_some_and(|selector| {
                        static_selector(selector) && matches_prefix(selector, node)
                    })
            })
            .chain(node.children.iter().filter(|style| {
                style.tag == "style"
                    && style.arg(0).is_none()
                    && style.prop("@predicates").is_none()
            }))
    }

    fn property(&self, node: &'a BlueprintNode, name: &str) -> Option<&'a BlueprintEntry> {
        node.prop(name).or_else(|| {
            let mut entries = self
                .matching_styles(node)
                .filter_map(|style| style_prop(style, name));
            let first = entries.next()?;
            entries
                .all(|entry| entry.value == first.value)
                .then_some(first)
        })
    }

    fn inset_shadow(&mut self, focus: &BlueprintNode, selector: &str, palettes: &Palettes) {
        let Some(prefix) = focus_prefix(selector) else {
            return;
        };
        if style_prop(focus, "inset-shadow-color").is_none()
            && style_prop(focus, "inset-shadow-spread").is_none()
        {
            return;
        }
        let mut resets_x = false;
        let mut resets_y = false;
        let mut replaces_box = false;
        for style in self.blueprint.declarations("style") {
            if styles_share_scope(style, focus) && single_selector(style) == Some(selector) {
                replaces_box |= style_prop(style, "box-shadow").is_some();
                resets_x |= style_prop(style, "inset-shadow-offset-x").is_some();
                resets_y |= style_prop(style, "inset-shadow-offset-y").is_some();
            }
        }
        if replaces_box || (resets_x && resets_y) {
            return;
        }
        let mut recipes = self.blueprint.declarations("style").filter(|style| {
            styles_share_scope(style, focus) && single_selector(style) == Some(prefix)
        });
        let mut leak_x = false;
        let mut leak_y = false;
        if !recipes.all(|style| {
            let base_resets_x = style_prop(style, "inset-shadow-offset-x").is_some();
            let base_resets_y = style_prop(style, "inset-shadow-offset-y").is_some();
            if let Some(shadow) = style_prop(style, "box-shadow") {
                let (has_x, has_y) = inset_offset_axes(self.blueprint, palettes, shadow, 0);
                let x = has_x && !base_resets_x && !resets_x;
                let y = has_y && !base_resets_y && !resets_y;
                leak_x |= x;
                leak_y |= y;
                return x || y;
            }
            !(base_resets_x && base_resets_y)
        }) || (!leak_x && !leak_y)
        {
            return;
        }
        // A per-node shadow or offset may replace the shared recipe. Warn only if
        // a matching node can inherit it, or the exported style has no local use.
        let mut targets = descendants(&self.blueprint.declarations)
            .filter(|node| style_visible(focus, node) && matches_prefix(prefix, node))
            .peekable();
        if targets.peek().is_some()
            && !targets.any(|node| {
                node.prop("box-shadow").is_none()
                    && ((leak_x && node.prop("inset-shadow-offset-x").is_none())
                        || (leak_y && node.prop("inset-shadow-offset-y").is_none()))
            })
        {
            return;
        }
        self.warn(focus.span, "W106_INSET_SHADOW_OFFSET_LEAK",
            format!("`{selector}` can inherit a non-zero offset from its base inset shadow"),
            "reset inset-shadow-offset-x: 0 and inset-shadow-offset-y: 0 in the focus rule so base bevel offsets do not skew the focus ring");
    }

    fn control(
        &mut self,
        control: &'a BlueprintNode,
        parts: &[&'a BlueprintNode],
        tags: &[CustomTagSpec],
        complete: bool,
    ) {
        let tag = control.tag.as_str();
        let modal = MODALS.contains(&tag);
        let anchored = ANCHORED_OVERLAYS.contains(&tag);
        let contents: Vec<_> = parts
            .iter()
            .copied()
            .filter(|part| text(part.prop("part")) == Some("content"))
            .collect();
        for &content in &contents {
            if POPUP_COLLECTIONS.contains(&tag) {
                self.popup_height(content, &content.children, tags);
            }
            if matches!(tag, "drawer" | "sheet") && scroll_view(content) {
                self.warn(content.span, "W111_SWIPE_SCROLL_CONFLICT", format!("`{tag}` puts its swipeable `@part(content)` on a `scroll_view`"),
                    "attach @part(content) to the outer panel box and place a scroll_view inside for body content so swipe gestures do not fight scrolling");
            }
            if anchored && !literal_bool(control.prop("follow-cursor"), true) {
                for &name in ORIGIN_PROPS {
                    if let Some(origin) = self
                        .property(content, name)
                        .filter(|entry| literal_number(&entry.value))
                    {
                        self.warn(origin.span, "W108_OVERLAY_LIFECYCLE_TRAP", format!("`{name}` fixes the transform origin of an anchored overlay"),
                            "omit explicit origin-x/origin-y on flipped portaled overlays so Core computes the anchor origin dynamically");
                    }
                }
            }
        }
        if !modal && !anchored {
            return;
        }
        for trigger in parts
            .iter()
            .copied()
            .filter(|part| text(part.prop("part")) == Some("trigger"))
        {
            if !literal_bool(control.prop("trigger-wrapper"), true)
                && tab_stop(trigger)
                && !self.matching_styles(trigger).any(|style| {
                    style_prop(style, "focusable").is_some()
                        || style_prop(style, "focus-mode").is_some()
                })
                && focusable_child(&trigger.children)
            {
                self.warn(trigger.span, "W107_NESTED_OVERLAY_TRIGGER", format!("`{tag}` has a focusable `@part(trigger)` wrapping another Tab stop"),
                    "set focusable: false on the trigger wrapper when nesting a focusable control to avoid duplicate Tab stops");
            }
        }
        if tag == "dialog"
            && let Some(role) = control
                .prop("role")
                .filter(|entry| entry.as_str() == Some("alertdialog"))
        {
            self.warn(role.span, "W108_OVERLAY_LIFECYCLE_TRAP", "`dialog` authors the `alertdialog` role without alert-dialog behavior",
                "use alert_dialog instead of dialog with role='alertdialog' so Escape and outside-click blocking apply");
        }
        let handles = |event| {
            has_handler(control, event) || contents.iter().any(|part| has_handler(part, event))
        };
        // Unresolved template/slot projections can supply the content handler.
        if complete || !contents.is_empty() {
            if modal
                && let Some(open) = control
                    .prop("open")
                    .filter(|entry| literal_bool(Some(entry), true))
                && control.prop("bind:open").is_none()
                && !handles("dismiss")
                && !handles("open-change")
            {
                self.warn(open.span, "W108_OVERLAY_LIFECYCLE_TRAP", format!("`{tag}` uses read-only `open: true` without a dismissal handler"),
                    "bind open with <=> or handle on dismiss / on open-change so the modal can be dismissed");
            }
            if let Some(request) = dismiss_request(control).or_else(|| {
                control
                    .prop("delegate-dismiss")
                    .filter(|entry| literal_bool(Some(entry), true))
            }) && !handles("dismiss")
            {
                self.dismiss_warning(request);
            }
        }
    }

    fn dismiss_warning(&mut self, request: &BlueprintEntry) {
        self.warn(
            request.span,
            "W108_OVERLAY_LIFECYCLE_TRAP",
            "the overlay delegates dismissal but has no `on dismiss` handler",
            "add an on dismiss handler when request-dismiss is true",
        );
    }

    fn popup_height(
        &mut self,
        content: &'a BlueprintNode,
        children: &'a [BlueprintNode],
        tags: &[CustomTagSpec],
    ) {
        if scroll_view(content) {
            if let Some(height) = self
                .property(content, "height")
                .filter(|entry| fixed_height(&entry.value))
            {
                self.height_warning(height);
            }
            return;
        }
        let parent_height = self
            .property(content, "height")
            .filter(|entry| fixed_height(&entry.value));
        for scroll in scoped_descendants(children, tags).filter(|node| scroll_view(node)) {
            let Some(height) = self.property(scroll, "height") else {
                continue;
            };
            if fixed_height(&height.value) {
                self.height_warning(height);
            } else if full_height(&height.value)
                && let Some(parent) = parent_height
            {
                self.height_warning(parent);
            }
        }
    }

    fn height_warning(&mut self, height: &BlueprintEntry) {
        if self.diagnostics.iter().any(|item| {
            item.code == "W105_FIXED_POPUP_SCROLL_HEIGHT" && item.span == height.span.into()
        }) {
            return;
        }
        self.warn(
            height.span,
            "W105_FIXED_POPUP_SCROLL_HEIGHT",
            "a fixed height can keep a short popup list from shrinking",
            "replace fixed height with max-height so short popup lists shrink naturally",
        );
    }
}

fn plain_primitive(node: &BlueprintNode) -> bool {
    matches!(
        node.tag.as_str(),
        "box" | "row" | "col" | "stack" | "grid" | "text" | "button" | "icon" | "image"
    )
}

fn scroll_view(node: &BlueprintNode) -> bool {
    matches!(node.tag.as_str(), "scroll_view" | "scroll-view")
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
}

fn single_selector(style: &BlueprintNode) -> Option<&str> {
    (style.arg(1).is_none() && style.prop("@predicates").is_none())
        .then(|| text(style.arg(0)))
        .flatten()
}

fn static_selector(selector: &str) -> bool {
    !selector.is_empty()
        && selector
            .split(['.', '#'])
            .enumerate()
            .all(|(index, piece)| (index == 0 && matches!(piece, "" | "*")) || identifier(piece))
}

fn style_prop<'a>(style: &'a BlueprintNode, name: &str) -> Option<&'a BlueprintEntry> {
    style.children.iter().rfind(|node| node.tag == name)?.arg(0)
}

fn has_class(node: &BlueprintNode, class: &str) -> bool {
    text(node.prop("class")).is_some_and(|value| value.split_whitespace().any(|name| name == class))
}

fn could_have_class(node: &BlueprintNode, class: &str) -> bool {
    has_class(node, class)
        || node
            .prop("class")
            .is_some_and(|entry| !matches!(entry.value, PropExpr::Literal(_)))
        || node
            .prop(&format!("class:{class}"))
            .is_some_and(|entry| !literal_bool(Some(entry), false))
}

fn literal_bool(entry: Option<&BlueprintEntry>, expected: bool) -> bool {
    matches!(entry.map(|entry| &entry.value), Some(PropExpr::Literal(UiValue::Bool(value))) if *value == expected)
}

fn literal_number(value: &PropExpr) -> bool {
    matches!(
        value,
        PropExpr::Literal(
            UiValue::I64(_) | UiValue::U64(_) | UiValue::F64(_) | UiValue::Length(Length::Px(_))
        )
    )
}

fn full_height(value: &PropExpr) -> bool {
    matches!(
        value,
        PropExpr::Literal(UiValue::Length(Length::Percent(100.0)))
    ) || matches!(value, PropExpr::Literal(UiValue::Str(text)) if text.as_ref() == "100%")
}

fn fixed_height(value: &PropExpr) -> bool {
    match value {
        PropExpr::Literal(UiValue::Length(Length::Percent(_) | Length::Auto)) => false,
        PropExpr::Literal(UiValue::Length(_)) => true,
        PropExpr::Expression(_) | PropExpr::Token(_) => true,
        value => literal_number(value),
    }
}

fn scoped_descendants<'a>(
    nodes: &'a [BlueprintNode],
    tags: &'a [CustomTagSpec],
) -> Box<dyn Iterator<Item = &'a BlueprintNode> + 'a> {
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

fn items_slot(node: &BlueprintNode) -> bool {
    node.tag == "slot" && node.has_block && text(node.arg(0)) == Some("items")
}

fn has_slot_body(node: &BlueprintNode) -> bool {
    node.children
        .iter()
        .any(|child| !matches!(child.tag.as_str(), "let" | "style" | "tokens" | "on"))
}

fn nonempty_list(value: &PropExpr) -> bool {
    match value {
        PropExpr::Literal(UiValue::List(items)) => !items.is_empty(),
        PropExpr::Expression(expr) => {
            let parsed = fret_syntax::parse_expr(expr);
            let root = parsed.root();
            let mut expr = root
                .children()
                .find(|node| Expr::cast(node.clone()).is_some());
            while expr
                .as_ref()
                .is_some_and(|node| node.kind() == K::ParenExpr)
            {
                expr = expr.and_then(|node| {
                    node.children()
                        .find(|node| Expr::cast(node.clone()).is_some())
                });
            }
            parsed.is_ok()
                && expr.is_some_and(|node| {
                    node.kind() == K::ListExpr
                        && node
                            .children()
                            .any(|node| Expr::cast(node.clone()).is_some())
                })
        }
        _ => false,
    }
}

fn projected_items_slot(blueprint: &UiBlueprint, nodes: &[BlueprintNode]) -> bool {
    nodes.iter().any(|node| {
        if node.tag == "use" || template_call(blueprint, node).is_some() {
            // Blocks on a call supply slots, but may themselves project a caller slot.
            return node
                .children
                .iter()
                .filter(|child| child.tag == "slot")
                .any(|slot| projected_items_slot(blueprint, &slot.children));
        }
        (items_slot(node) && has_slot_body(node)) || projected_items_slot(blueprint, &node.children)
    })
}

fn tab_stop(node: &BlueprintNode) -> bool {
    if literal_bool(node.prop("disabled"), true) || literal_bool(node.prop("when"), false) {
        return false;
    }
    match node.prop("focus-mode").or_else(|| node.prop("focusable")) {
        None => true,
        Some(entry) => {
            let PropExpr::Literal(value) = &entry.value else {
                return false;
            };
            let mut style = NodeStyle::default();
            style.apply_property("focus-mode", value) && style.focus_mode == FocusMode::All
        }
    }
}

fn focusable_child(children: &[BlueprintNode]) -> bool {
    children.iter().any(|child| match child.tag.as_str() {
        "button" | "text_input" | "text-input" | "text_area" | "text-area" => tab_stop(child),
        "slot" | "else" => focusable_child(&child.children),
        "if" | "else-if" if !literal_bool(child.arg(0), false) && !without_slot(child.arg(0)) => {
            focusable_child(&child.children)
        }
        _ => false,
    })
}

fn without_slot(entry: Option<&BlueprintEntry>) -> bool {
    let Some(PropExpr::Expression(expr)) = entry.map(|entry| &entry.value) else {
        return false;
    };
    let parsed = fret_syntax::parse_expr(expr);
    let root = parsed.root();
    fn guarded(node: &fret_syntax::SyntaxNode) -> bool {
        let mut operands = node
            .children()
            .filter(|node| Expr::cast(node.clone()).is_some());
        match node.kind() {
            K::ParenExpr => operands.any(|node| guarded(&node)),
            K::PrefixExpr if node.text().trim_start().starts_with('!') => operands.any(|operand| {
                operand.kind() == K::CallExpr
                    && child(&operand, K::Name).is_some_and(|name| trimmed(&name).0 == "has_slot")
            }),
            K::BinaryExpr
                if node
                    .children_with_tokens()
                    .any(|element| element.kind() == K::And) =>
            {
                operands.any(|node| guarded(&node))
            }
            _ => false,
        }
    }
    parsed.is_ok() && root.children().any(|node| guarded(&node))
}

fn has_handler(node: &BlueprintNode, name: &str) -> bool {
    node.children
        .iter()
        .any(|child| child.tag == "on" && text(child.arg(0)) == Some(name))
        || node
            .prop(&format!("on-{name}"))
            .is_some_and(|entry| !matches!(entry.value, PropExpr::Literal(UiValue::Null)))
}

fn dismiss_request(node: &BlueprintNode) -> Option<&BlueprintEntry> {
    ["request-dismiss", "request_dismiss"]
        .into_iter()
        .find_map(|name| {
            node.prop(name)
                .filter(|entry| literal_bool(Some(entry), true))
        })
}

fn forwards_dismiss_request(definition: &BlueprintNode, argument: &str) -> bool {
    descendants(&definition.children).any(|node| {
        (MODALS.contains(&node.tag.as_str()) || ANCHORED_OVERLAYS.contains(&node.tag.as_str()))
            && matches!(node.prop("delegate-dismiss").map(|entry| &entry.value), Some(PropExpr::Expression(expr)) if expr == argument)
    }) && definition.children.iter().any(|node| node.tag == "event" && text(node.arg(0)) == Some("dismiss"))
}

fn styles_share_scope(base: &BlueprintNode, focus: &BlueprintNode) -> bool {
    base.exported || base.span.file_id == focus.span.file_id
}

fn focus_prefix(selector: &str) -> Option<&str> {
    let (prefix, suffix) = selector.split_once(':')?;
    if !static_selector(prefix) || !prefix.contains(['.', '#']) {
        return None;
    }
    let tail = suffix
        .strip_prefix("focus-visible")
        .or_else(|| suffix.strip_prefix("focus-within"))?;
    (tail.is_empty() || tail == ":not(:disabled)").then_some(prefix)
}

fn inset_offset_axes(
    blueprint: &UiBlueprint,
    palettes: &Palettes,
    entry: &BlueprintEntry,
    depth: usize,
) -> (bool, bool) {
    match &entry.value {
        PropExpr::Literal(value) => {
            let mut style = NodeStyle::default();
            if style.apply_property("box-shadow", value)
                && let Some(shadow) = style
                    .decoration
                    .as_ref()
                    .and_then(|decoration| decoration.shadows.iter().find(|shadow| shadow.inset))
            {
                (shadow.offset[0] != 0.0, shadow.offset[1] != 0.0)
            } else {
                (false, false)
            }
        }
        PropExpr::Token(name) if depth < 16 => {
            let canonical = blueprint.canonical_token(entry.span.file_id, name);
            let local: Vec<_> = blueprint
                .declarations("tokens")
                .flat_map(|block| &block.children)
                .filter(|token| {
                    blueprint.canonical_token(token.span.file_id, &token.tag) == canonical
                        && (token.exported || token.span.file_id == entry.span.file_id)
                })
                .filter_map(|token| token.arg(0))
                .collect();
            if !local.is_empty() {
                let mut x = true;
                let mut y = true;
                for value in local {
                    let (vx, vy) = inset_offset_axes(blueprint, palettes, value, depth + 1);
                    x &= vx;
                    y &= vy;
                }
                return (x, y);
            }
            let Some(variants) = blueprint
                .dependencies
                .get(entry.span.file_id as usize)
                .and_then(|dep| palettes.get(palette_package(&dep.uri)?))
            else {
                return (false, false);
            };
            let mut x = false;
            let mut y = false;
            for palette in variants {
                if let Some(value) = palette
                    .declarations("tokens")
                    .flat_map(|block| &block.children)
                    .find(|token| token.tag == *name)
                    .and_then(|token| token.arg(0))
                {
                    let (vx, vy) = inset_offset_axes(palette, palettes, value, depth + 1);
                    x |= vx;
                    y |= vy;
                }
            }
            (x, y)
        }
        _ => (false, false),
    }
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
                let range = part.range();
                warnings.push(Diagnostic::warning_at(
                    Some(snapshot),
                    SourceSpan {
                        file_id: item.span.file_id,
                        start: range.start as usize,
                        len: (range.end - range.start) as usize,
                    },
                    uri,
                    DUPLICATE_PART,
                    "this element has multiple private `@part` annotations".into(),
                    REMOVE_DUPLICATE_PART.into(),
                ));
            }
        }
    }
    warnings
}
