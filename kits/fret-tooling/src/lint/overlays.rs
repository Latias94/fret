use std::collections::HashSet;

use fret_core::{FocusMode, NodeStyle, layout::Length};
use fret_data::{
    BlueprintEntry, BlueprintNode, PropExpr, SourceSpan, UiBlueprint, UiValue, patch::CustomTagSpec,
};
use fret_syntax::{
    SyntaxKind as K,
    ast::{AstNode, Expr},
};

use crate::semantic::index::{child, trimmed};

use super::{
    FIXED_POPUP_HEIGHT, SkinLint, controls::numeric_literal, descendants, emit_action,
    literal_bool, not_rendered, parts::scoped_descendants, styles::style_prop, template_call, text,
};

pub(super) const POPUP_COLLECTIONS: &[&str] = &[
    "select",
    "combobox",
    "autocomplete",
    "command_palette",
    "menu",
    "context_menu",
];
const ORIGIN_PROPS: &[&str] = &["origin-x", "origin-y"];
const MODALS: &[&str] = &["dialog", "alert_dialog", "sheet", "drawer"];
const ANCHORED_OVERLAYS: &[&str] = &["popover", "hover_card", "tooltip", "menu", "context_menu"];

pub(super) fn is_overlay(tag: &str) -> bool {
    [MODALS, ANCHORED_OVERLAYS, POPUP_COLLECTIONS]
        .iter()
        .any(|tags| tags.contains(&tag))
}

impl<'a> SkinLint<'a> {
    pub(super) fn overlay(
        &mut self,
        control: &'a BlueprintNode,
        parts: &[&'a BlueprintNode],
        tags: &[CustomTagSpec],
        complete: bool,
    ) {
        let tag = control.tag.as_str();
        if matches!(tag, "tooltip" | "hover_card")
            && let Some(delay) = control.prop("close-delay")
            && numeric_literal(delay).is_some_and(|value| value < 0.0)
        {
            self.warn(
                delay.span,
                "W151_NEGATIVE_CLOSE_DELAY",
                format!("`{tag}` has a negative close delay"),
                "use a nonnegative duration for close-delay",
            );
        }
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
        self.duplicate_close_event(control, parts, &contents);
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
                && !handles("open_change")
                && !handles("open-change")
            {
                self.warn(open.span, "W108_OVERLAY_LIFECYCLE_TRAP", format!("`{tag}` uses read-only `open: true` without a dismissal handler"),
                    "bind open with <=> or handle on dismiss / on open_change so the modal can be dismissed");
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
        use crate::machine_fix::lint_edits;

        let mut issue = self.warning(
            height.span,
            FIXED_POPUP_HEIGHT,
            "a fixed height can keep a short popup list from shrinking",
            "replace fixed height with max-height so short popup lists shrink naturally",
        );
        if let Some(root) = self.fixes.root(self.blueprint, height.span)
            && let Some(edit) = lint_edits::popup_height(&root, height.span)
        {
            lint_edits::set_edits(&mut issue, vec![edit]);
        }
        self.warn_once(issue);
    }

    fn duplicate_close_event(
        &mut self,
        control: &BlueprintNode,
        parts: &[&BlueprintNode],
        contents: &[&BlueprintNode],
    ) {
        if control
            .prop("delegate-close")
            .is_some_and(|entry| !literal_bool(Some(entry), false))
        {
            return;
        }
        let delegates = literal_bool(control.prop("delegate-dismiss"), true);
        let read_only_open = control.prop("open").is_some_and(|open| {
            !matches!(
                open.value,
                PropExpr::Literal(UiValue::Bool(false) | UiValue::Null)
            )
        }) && control.prop("bind:open").is_none()
            && !has_handler(control, "open_change")
            && !has_handler(control, "open-change");
        if !delegates && !read_only_open {
            return;
        }
        for &close in parts.iter().filter(|part| {
            text(part.prop("part")) == Some("close")
                && !not_rendered(part)
                && !literal_bool(part.prop("disabled"), true)
        }) {
            for click in unconditional_emits(close, "click") {
                for &content in contents {
                    if contents.len() != 1
                        && !descendants(&content.children).any(|node| node.span == close.span)
                    {
                        continue;
                    }
                    let direct_emission = |emit: &&BlueprintNode| {
                        same_emission(self.blueprint, click, emit, control, close, content)
                    };
                    if let Some(dismiss) =
                        unconditional_emits(content, "dismiss").find(direct_emission)
                    {
                        let mut item = self.warning(
                            click.span,
                            "W123_DUPLICATE_OVERLAY_CLOSE_EVENT",
                            "this close part and its delegated dismiss handler emit the same action",
                            "emit the action from the dismiss handler, or use @part(authored-close) on a dialog button that owns the close request",
                        );
                        item.related_spans.push(
                            self.related(
                                dismiss.span,
                                "The delegated dismiss emits the action here",
                            ),
                        );
                        self.warn_once(item);
                    }
                }
            }
        }
    }

    pub(super) fn inline_scroll_containment(&mut self, tags: &[CustomTagSpec]) {
        let declarations = &self.blueprint.declarations;
        if !descendants(declarations).any(containing_editor) {
            return;
        }
        let called: HashSet<_> = descendants(declarations)
            .filter_map(|node| template_call(self.blueprint, node).map(|target| target.span))
            .collect();
        let mut visited = HashSet::new();
        for root in declarations
            .iter()
            .filter(|node| !called.contains(&node.span))
        {
            self.inline_editors(root, tags, false, &mut visited);
        }
    }

    fn inline_editors(
        &mut self,
        node: &BlueprintNode,
        tags: &[CustomTagSpec],
        overlay_owner: bool,
        visited: &mut HashSet<(SourceSpan, bool)>,
    ) {
        if node.prop("@portal-target").is_some()
            || overlay_owner
                && node.prop("part").is_some_and(|part| {
                    !matches!(part.value, PropExpr::Literal(_)) || part.as_str() == Some("content")
                })
        {
            return;
        }
        if containing_editor(node)
            && let Some(overscroll) = node.prop("overscroll-behavior")
        {
            self.warn_once(self.warning(
                overscroll.span,
                "W124_INLINE_SCROLL_CONTAIN_TRAP",
                "this inline text area stops scrolling from chaining to its page",
                "set overscroll-behavior to auto on inline text areas",
            ));
        }
        if let Some(target) = template_call(self.blueprint, node) {
            if visited.insert((target.span, overlay_owner)) {
                self.inline_editors(target, tags, overlay_owner, visited);
            }
            // Supplied slots can be projected into an overlay inside the callee.
            return;
        }
        let overlay_owner = is_overlay(&node.tag)
            || overlay_owner
                && !tags
                    .iter()
                    .any(|spec| spec.tag == node.tag && !spec.parts().is_empty());
        for child in &node.children {
            self.inline_editors(child, tags, overlay_owner, visited);
        }
    }

    pub(super) fn template_dismiss(&mut self, node: &BlueprintNode, definition: &BlueprintNode) {
        if let Some(request) = dismiss_request(node)
            && !has_handler(node, "dismiss")
            && forwards_dismiss_request(definition, request.name.as_deref().unwrap_or_default())
        {
            self.dismiss_warning(request);
        }
    }
}

fn unconditional_emits<'a>(
    node: &'a BlueprintNode,
    event: &'a str,
) -> impl Iterator<Item = &'a BlueprintNode> {
    node.children
        .iter()
        .filter(move |child| child.tag == "on" && text(child.arg(0)) == Some(event))
        .flat_map(|handler| &handler.children)
        .filter(|op| op.tag == "emit")
}

fn same_emission(
    blueprint: &UiBlueprint,
    left: &BlueprintNode,
    right: &BlueprintNode,
    control: &BlueprintNode,
    close: &BlueprintNode,
    content: &BlueprintNode,
) -> bool {
    // Linked action aliases resolve to their ActionId. Self events can be compared
    // only when both handlers belong to the same authored template instance.
    let same_action = match (emit_action(blueprint, left), emit_action(blueprint, right)) {
        (Some(a), Some(b)) => a == b,
        _ => match (
            left.arg(0).map(|arg| &arg.value),
            right.arg(0).map(|arg| &arg.value),
        ) {
            (Some(PropExpr::Expression(a)), Some(PropExpr::Expression(b))) => {
                a == b
                    && a.starts_with("self::")
                    && [close, content].into_iter().all(|part| {
                        descendants(&control.children).any(|node| node.span == part.span)
                    })
            }
            _ => false,
        },
    };
    same_action
        && match (left.prop("arg"), right.prop("arg")) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                matches!((&a.value, &b.value), (PropExpr::Literal(a), PropExpr::Literal(b)) if a == b)
            }
            _ => false,
        }
}

fn containing_editor(node: &BlueprintNode) -> bool {
    matches!(node.tag.as_str(), "text_area" | "text-area")
        && text(node.prop("overscroll-behavior")) == Some("contain")
}

pub(super) fn scroll_view(node: &BlueprintNode) -> bool {
    matches!(node.tag.as_str(), "scroll_view" | "scroll-view")
}

fn literal_number(value: &PropExpr) -> bool {
    matches!(
        value,
        PropExpr::Literal(
            UiValue::I64(_) | UiValue::U64(_) | UiValue::F64(_) | UiValue::Length(Length::Px(_))
        )
    )
}

pub(super) fn full_height(value: &PropExpr) -> bool {
    matches!(
        value,
        PropExpr::Literal(UiValue::Length(Length::Percent(100.0)))
    ) || matches!(value, PropExpr::Literal(UiValue::Str(text)) if text.as_ref() == "100%")
}

pub(super) fn fixed_height(value: &PropExpr) -> bool {
    match value {
        PropExpr::Literal(UiValue::Length(Length::Percent(_) | Length::Auto)) => false,
        PropExpr::Literal(UiValue::Length(_)) => true,
        PropExpr::Expression(_) | PropExpr::Token(_) => true,
        value => literal_number(value),
    }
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
