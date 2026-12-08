use fret_data::{
    BlueprintEntry, BlueprintNode, PropExpr, SourceSpan, UiBlueprint, UiValue,
    schema::{Members, Type, TypeGraph, TypeId},
};
use fret_syntax::{
    SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken,
    ast::{AstNode, Expr},
};

use super::{
    SkinLint, descendants, emit_action, keyed, literal_bool, not_rendered, template_call, text,
};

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

    pub(super) fn unqualified_enum_reads(&mut self, types: &TypeGraph) {
        let mut warnings = Vec::new();
        for node in descendants(&self.blueprint.declarations) {
            for entry in node.entries.iter() {
                let PropExpr::Expression(source) = &entry.value else {
                    continue;
                };
                let Some((root, prefix)) =
                    parse_entry_expr(source, entry.annotation.as_deref() == Some("@pure-block"))
                else {
                    continue;
                };
                let mut hits = Vec::new();
                collect_unqualified_enum_reads(&root, entry.span, types, &mut hits);
                for (range, authored_name, case_name, enum_name) in hits {
                    let start_u32 = range.start.saturating_sub(prefix);
                    let len_u32 = range.end.saturating_sub(range.start);
                    let span = SourceSpan {
                        file_id: entry.span.file_id,
                        start: entry.span.start.saturating_add(start_u32 as usize),
                        len: len_u32 as usize,
                    };
                    warnings.push((span, authored_name, case_name, enum_name));
                }
            }
        }
        for (span, authored_name, case_name, enum_name) in warnings {
            self.warn(
                span,
                "W138_UNQUALIFIED_ENUM_CASE_IN_EXPR",
                format!(
                    "`{authored_name}` is read as an untyped DataStore path instead of enum case `{enum_name}::{case_name}`"
                ),
                &format!("qualify as `{enum_name}::{case_name}` or use `match`"),
            );
        }
    }
}

fn non_trivia_tokens(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    node.children_with_tokens()
        .filter_map(|element| match element {
            SyntaxElement::Token(token) if !token.kind().is_trivia() => Some(token),
            _ => None,
        })
}

fn is_expr_node(node: &SyntaxNode) -> bool {
    Expr::cast(node.clone()).is_some()
}

fn parse_entry_expr(source: &str, block: bool) -> Option<(SyntaxNode, u32)> {
    if block {
        const PREFIX: &str = "@fret(1)\ncomputed fragment: Value ";
        let parsed = fret_syntax::parse(&format!("{PREFIX}{source}\n"));
        if !parsed.diagnostics().is_empty() {
            return None;
        }
        let computed = parsed
            .root()
            .children()
            .find(|child| child.kind() == K::Computed)?;
        let body = computed
            .children()
            .find(|child| child.kind() == K::PureBlock)?;
        Some((body, PREFIX.len() as u32))
    } else if source.contains('\n') {
        let parsed = fret_syntax::parse_expr(&format!("({source})"));
        if !parsed.diagnostics().is_empty() {
            return None;
        }
        let outer = parsed.root().children().find(is_expr_node)?;
        let inner = outer.children().find(is_expr_node)?;
        Some((inner, 1))
    } else {
        let parsed = fret_syntax::parse_expr(source);
        if !parsed.diagnostics().is_empty() {
            return None;
        }
        let expr = parsed.root().children().find(is_expr_node)?;
        Some((expr, 0))
    }
}

fn peel_nullable(types: &TypeGraph, mut id: TypeId) -> TypeId {
    while let Some(Type::Nullable(inner)) = types.get_type(id) {
        id = *inner;
    }
    id
}

fn collect_unqualified_enum_reads(
    node: &SyntaxNode,
    entry_span: SourceSpan,
    types: &TypeGraph,
    out: &mut Vec<(fret_syntax::TextRange, String, String, String)>,
) {
    if node.kind() == K::BinaryExpr {
        let is_eq = non_trivia_tokens(node).any(|token| matches!(token.kind(), K::EqEq | K::NotEq));
        let is_coalesce = non_trivia_tokens(node).any(|token| token.kind() == K::Coalesce);
        if is_eq || is_coalesce {
            let mut operands = node.children().filter(is_expr_node);
            if let (Some(left), Some(right)) = (operands.next(), operands.next()) {
                check_enum_pair(&left, &right, entry_span, types, out);
                if is_eq {
                    check_enum_pair(&right, &left, entry_span, types, out);
                }
            }
        }
    }
    for child in node.children() {
        collect_unqualified_enum_reads(&child, entry_span, types, out);
    }
}

fn check_enum_pair(
    typed_side: &SyntaxNode,
    candidate: &SyntaxNode,
    entry_span: SourceSpan,
    types: &TypeGraph,
    out: &mut Vec<(fret_syntax::TextRange, String, String, String)>,
) {
    let mut inner = candidate.clone();
    while inner.kind() == K::ParenExpr {
        let Some(child) = inner.children().find(is_expr_node) else {
            return;
        };
        inner = child;
    }
    if inner.kind() != K::NameExpr {
        return;
    }
    let name = inner.text();
    let name = name.trim();
    if name.is_empty() || name.contains("::") {
        return;
    }
    if types.is_enum_constructor(entry_span, inner.range())
        || types.expr_type_at(entry_span, inner.range()).is_some()
    {
        return;
    }
    let Some(typed) = types.expr_type_at(entry_span, typed_side.range()) else {
        return;
    };
    let base = peel_nullable(types, typed);
    let Some((enum_name, Members::Enum(variants))) = types.nominal_type(base) else {
        return;
    };
    if let Some((variant, _)) = variants
        .iter()
        .find(|(variant, _)| variant.eq_ignore_ascii_case(name))
    {
        out.push((
            inner.range(),
            name.to_owned(),
            variant.to_string(),
            enum_name.to_owned(),
        ));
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
