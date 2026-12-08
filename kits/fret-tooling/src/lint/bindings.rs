use fret_data::{BlueprintEntry, BlueprintNode, PropExpr, UiBlueprint, UiValue};
use fret_syntax::{
    SyntaxKind as K,
    ast::{AstNode, Expr},
};

use super::{SkinLint, emit_action, keyed, literal_bool, not_rendered, template_call, text};

impl<'a> SkinLint<'a> {
    pub(super) fn multiline_enter(&mut self, node: &BlueprintNode) {
        let default_multiline = match node.tag.as_str() {
            "text_area" | "text-area" => true,
            "text_input" | "text-input" => false,
            _ => return,
        };
        if !node
            .prop("multiline")
            .map_or(default_multiline, |entry| literal_bool(Some(entry), true))
            || not_rendered(node)
        {
            return;
        }
        // Core dispatches Submit directly when the editor handles Primary+Enter.
        if literal_bool(node.prop("primary-enter-submit"), true) {
            return;
        }
        if let Some(handler) = node
            .children
            .iter()
            .find(|child| child.tag == "on" && text(child.arg(0)) == Some("submit"))
            && !has_submit_shortcut(self.blueprint, handler)
        {
            self.warn(
                handler.span,
                "W115_MULTILINE_ENTER_COMMIT_UNREACHABLE",
                "plain Enter inserts a newline in this multiline editor and does not dispatch `submit`",
                "enable primary-enter-submit, bind a text-input-enabled shortcut, or provide a separate submit button",
            );
        } else if let Some(entry) = enter_commit(node) {
            self.warn(
                entry.span,
                "W115_MULTILINE_ENTER_COMMIT_UNREACHABLE",
                "this multiline editor uses an Enter commit policy without a primary-Enter commit path",
                "enable primary-enter-submit or use a change or blur commit policy",
            );
        }
    }

    pub(super) fn keyed_value(&mut self, hit: keyed::NarrowedBinding<'_>) {
        use crate::machine_fix::lint_edits;

        let kind = hit.kind.trim_end_matches('?');
        let replacement = if kind.starts_with("List<") {
            "List<RowKey>"
        } else {
            "RowKey"
        };
        let mut item = self.warning(
            hit.declaration.prop("@type").map_or(hit.declaration.span, |ty| ty.span),
            "W116_KEYED_PART_VALUE_TYPE_MISMATCH",
            format!("`{}` narrows the `{}` selection to string keys", text(hit.declaration.arg(0)).unwrap_or("value"), hit.control.tag),
            &format!("preserve `{replacement}` for numeric and string keys, or explicitly map the key domain to strings"),
        );
        item.related_spans.push(self.related(
            hit.binding.span,
            "This binding carries the keyed control's selection",
        ));
        if let Some(key) = hit.key {
            item.related_spans
                .push(self.related(key, "This item key can be numeric"));
        }
        if !hit.literal_keys.is_empty()
            && let Some(edits) = hit
                .literal_keys
                .iter()
                .map(|(span, value)| {
                    if span.file_id != hit.declaration.span.file_id {
                        return None;
                    }
                    let root = self.fixes.root(self.blueprint, *span)?;
                    lint_edits::keyed_literal(&root, *span, value)
                })
                .collect::<Option<Vec<_>>>()
        {
            item.fix = Some("Use string item keys to match the selection type".into());
            lint_edits::set_edits(&mut item, edits);
        }
        self.diagnostics.push(item);
    }

    pub(super) fn shadowed_items_slot(&mut self, node: &BlueprintNode, definition: &BlueprintNode) {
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
    }
}

fn enter_commit(node: &BlueprintNode) -> Option<&BlueprintEntry> {
    let binding = node.prop("bind:value").or_else(|| {
        node.prop("value").filter(|entry| {
            entry
                .annotation
                .as_deref()
                .is_some_and(|annotation| annotation.starts_with("@forward:"))
        })
    })?;
    match binding.annotation.as_deref() {
        Some("enter" | "@forward:absent:enter") => Some(binding),
        None | Some("@forward:absent:") => node
            .prop("commit")
            .filter(|entry| entry.as_str() == Some("enter")),
        _ => None,
    }
}

fn has_submit_shortcut(blueprint: &UiBlueprint, handler: &BlueprintNode) -> bool {
    let [emit] = handler.children.as_slice() else {
        return false;
    };
    let Some(action) =
        emit_action(blueprint, emit).filter(|_| emit.tag == "emit" && emit.entries.len() == 1)
    else {
        return false;
    };
    blueprint
        .declarations("keymap")
        .filter(|map| map.prop("context").is_none())
        .flat_map(|map| &map.children)
        .any(|binding| {
            // Plain Enter is handled by the text editor before keymap routing.
            binding.span.file_id == handler.span.file_id
                && literal_bool(binding.prop("allow-in-text-input"), true)
                && text(binding.arg(1)) == Some(action)
                && binding.prop("args").is_none()
                && binding.prop("context").is_none()
                && text(binding.arg(0))
                    .and_then(|chord| chord.split_whitespace().next())
                    .is_some_and(|stroke| !consumed_enter_shortcut(stroke))
        })
}

fn consumed_enter_shortcut(stroke: &str) -> bool {
    let stroke = stroke.to_ascii_lowercase();
    let mut parts = stroke.rsplit('+');
    if !matches!(parts.next(), Some("enter" | "return" | "numpadenter")) {
        return false;
    }
    let mut has_primary = false;
    for part in parts {
        match part {
            "shift" => {}
            "primary" | "ctrl" | "control" | "meta" | "cmd" | "command" | "super"
                if !has_primary =>
            {
                has_primary = true;
            }
            _ => return false,
        }
    }
    !has_primary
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
