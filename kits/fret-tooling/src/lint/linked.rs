use std::collections::HashSet;

use fret_data::{
    BlueprintEntry, BlueprintNode, PropExpr, SourceSpan, UiBlueprint, UiValue, ValueKind,
    patch::CustomTagSpec,
    schema::{Type, TypeGraph},
};
use fret_syntax::{
    SyntaxKind as K, SyntaxNode,
    ast::{self, AstNode, Expr},
};

use super::{
    SkinLint, descendants, literal_bool, not_rendered, parts::collect_parts, styles::identifier,
    template_call, text,
};

const MODALS: &[&str] = &["dialog", "alert_dialog", "sheet", "drawer"];
const FLOAT_WRITING_CONTROLS: &[&str] = &["slider", "drag_number"];
const INTERACTIVE_VALUE_CONTROLS: &[&str] = &[
    "switch",
    "checkbox",
    "slider",
    "drag_number",
    "stepper",
    "radio_group",
    "checkbox_group",
    "toggle_group",
    "select",
    "combobox",
    "listbox",
    "tabs",
    "text_input",
    "text_area",
];
const MODAL_EXIT_EVENTS: &[&str] = &["dismiss", "open-change"];
const VALUE_REQUEST_EVENTS: &[&str] = &[
    "change",
    "value-change",
    "input",
    "commit",
    "submit",
    "select",
    "toggle",
];
const TRANSIENT_VISUAL_SEGMENTS: &[&str] = &[
    "hover",
    "hovered",
    "pressed",
    "focused",
    "focus_visible",
    "focus-visible",
];

#[derive(Clone)]
struct CallFrame<'a> {
    call: &'a BlueprintNode,
    callee: &'a BlueprintNode,
    caller_owners: Vec<&'a BlueprintNode>,
}

enum PortResolution<'a> {
    Writable {
        decl: &'a BlueprintNode,
        span: SourceSpan,
        path: Vec<&'a str>,
        owners: Vec<&'a BlueprintNode>,
    },
    ReadOnly {
        entry: &'a BlueprintEntry,
        is_literal_false: bool,
        is_literal_null: bool,
        is_literal_constant: bool,
        is_unresolved_param: bool,
    },
    Omitted,
    Absent,
}

impl<'a> SkinLint<'a> {
    pub(super) fn linked_contracts(&mut self, tags: &[CustomTagSpec], types: Option<&TypeGraph>) {
        self.transient_visual_externs(types);

        let declarations = &self.blueprint.declarations;
        let called: HashSet<_> = descendants(declarations)
            .filter_map(|node| template_call(self.blueprint, node).map(|target| target.span))
            .collect();
        let templates: Vec<_> = declarations
            .iter()
            .filter(|node| node.tag == "template")
            .collect();
        let roots: Vec<_> = templates
            .iter()
            .copied()
            .filter(|node| !called.contains(&node.span))
            .collect();
        let entry_points = if roots.is_empty() { templates } else { roots };

        let mut owners = Vec::new();
        let mut stack = Vec::new();
        for root in entry_points {
            owners.clear();
            stack.clear();
            owners.push(root);
            self.walk_linked(&root.children, tags, types, &mut owners, &mut stack);
        }
    }

    fn transient_visual_externs(&mut self, types: Option<&TypeGraph>) {
        for node in descendants(&self.blueprint.declarations) {
            if node.tag != "extern" {
                continue;
            }
            if !is_bool_declaration(node, types) {
                continue;
            }
            let Some(path_entry) = node.arg(0) else {
                continue;
            };
            let Some(path) = path_entry.as_str() else {
                continue;
            };
            let has_transient = path.split(['.', '/']).any(|segment| {
                TRANSIENT_VISUAL_SEGMENTS.contains(&segment.to_ascii_lowercase().as_str())
            });
            if has_transient {
                self.warn_once(self.warning(
                    path_entry.span,
                    "W128_TRANSIENT_VISUAL_STATE_IN_DATASTORE",
                    format!(
                        "`{path}` routes transient visual interaction state through an `extern` DataStore path"
                    ),
                    "keep hover, press, and focus visuals in pseudo-states, `@visual-from`, `@style-facts`, or paint-only motion instead of global DataStore state",
                ));
            }
        }
    }

    fn walk_linked(
        &mut self,
        nodes: &'a [BlueprintNode],
        tags: &[CustomTagSpec],
        types: Option<&TypeGraph>,
        owners: &mut Vec<&'a BlueprintNode>,
        stack: &mut Vec<CallFrame<'a>>,
    ) {
        for node in nodes {
            if matches!(node.tag.as_str(), "style" | "on") || not_rendered(node) {
                continue;
            }
            if let Some(callee) = template_call(self.blueprint, node) {
                // Walk any inline children/slots authored on the callsite in caller scope.
                owners.push(node);
                self.walk_linked(&node.children, tags, types, owners, stack);
                owners.pop();

                if stack.len() < 32 && !stack.iter().any(|frame| frame.callee.span == callee.span) {
                    let caller_owners = owners.clone();
                    stack.push(CallFrame {
                        call: node,
                        callee,
                        caller_owners,
                    });
                    let mut callee_owners = vec![callee];
                    self.walk_linked(&callee.children, tags, types, &mut callee_owners, stack);
                    stack.pop();
                }
                continue;
            }

            if MODALS.contains(&node.tag.as_str()) {
                self.check_linked_modal_exit(node, tags, owners, stack);
            }
            if FLOAT_WRITING_CONTROLS.contains(&node.tag.as_str()) {
                self.check_linked_float_write_domain(node, types, owners, stack);
            }
            if INTERACTIVE_VALUE_CONTROLS.contains(&node.tag.as_str()) {
                self.check_linked_interactive_constant(node, owners, stack);
            }

            owners.push(node);
            self.walk_linked(&node.children, tags, types, owners, stack);
            owners.pop();
        }
    }

    fn check_linked_modal_exit(
        &mut self,
        control: &'a BlueprintNode,
        tags: &[CustomTagSpec],
        owners: &[&'a BlueprintNode],
        stack: &[CallFrame<'a>],
    ) {
        let resolved = resolve_port(self.blueprint, control, "open", owners, stack, true);
        let PortResolution::ReadOnly {
            entry,
            is_literal_false,
            is_literal_null,
            is_unresolved_param,
            ..
        } = resolved
        else {
            return;
        };
        if is_literal_false || is_literal_null || is_unresolved_param {
            return;
        }
        let mut parts = Vec::new();
        let complete = collect_parts(self.blueprint, &control.children, tags, &mut parts, 0);
        let contents: Vec<_> = parts
            .into_iter()
            .filter(|part| text(part.prop("part")) == Some("content"))
            .collect();
        if !complete && contents.is_empty() {
            return;
        }
        if has_effective_handler(control, MODAL_EXIT_EVENTS, &contents, stack) {
            return;
        }
        let mut item = self.warning(
            entry.span,
            "W125_LINKED_MODAL_EXIT",
            format!(
                "`{}` receives a read-only `open` binding with no effective dismissal or close handler",
                control.tag
            ),
            "bind `open` with `<=>` or wire an `on dismiss` / `on open-change` handler that reaches an effect",
        );
        if entry.span != control.span {
            item.related_spans.push(self.related(
                control.span,
                format!(
                    "This `{}` cannot be dismissed through its linked call chain",
                    control.tag
                ),
            ));
        }
        self.warn_once(item);
    }

    fn check_linked_float_write_domain(
        &mut self,
        control: &'a BlueprintNode,
        types: Option<&TypeGraph>,
        owners: &[&'a BlueprintNode],
        stack: &[CallFrame<'a>],
    ) {
        if control.tag == "drag_number"
            && resolves_literal_bool(self.blueprint, control, "integer", owners, stack)
                == Some(true)
        {
            return;
        }
        let PortResolution::Writable {
            decl,
            span,
            path,
            owners: target_owners,
        } = resolve_port(self.blueprint, control, "value", owners, stack, true)
        else {
            return;
        };
        if !is_integer_target(self.blueprint, decl, &path, &target_owners, types) {
            return;
        }
        let target_name = path.join(".");
        let mut item = self.warning(
            span,
            "W126_LINKED_FORWARDED_WRITE_DOMAIN",
            format!(
                "`{}` writes floating-point edits into integer target `{target_name}`",
                control.tag
            ),
            "bind a `Number` destination, enable `integer: true`, or convert edits through an explicit handler",
        );
        item.related_spans.push(self.related(
            control.span,
            format!(
                "This `{}` writes floating-point values through the forwarded binding",
                control.tag
            ),
        ));
        self.warn_once(item);
    }

    fn check_linked_interactive_constant(
        &mut self,
        control: &'a BlueprintNode,
        owners: &[&'a BlueprintNode],
        stack: &[CallFrame<'a>],
    ) {
        if resolves_literal_bool(self.blueprint, control, "disabled", owners, stack) == Some(true)
            || resolves_literal_bool(self.blueprint, control, "read-only", owners, stack)
                == Some(true)
            || resolves_literal_bool(self.blueprint, control, "readonly", owners, stack)
                == Some(true)
        {
            return;
        }
        let PortResolution::ReadOnly {
            entry,
            is_literal_null,
            is_literal_constant,
            ..
        } = resolve_port(self.blueprint, control, "value", owners, stack, true)
        else {
            return;
        };
        if !is_literal_constant || is_literal_null {
            return;
        }
        if has_effective_handler(control, VALUE_REQUEST_EVENTS, &[], stack) {
            return;
        }
        let mut item = self.warning(
            entry.span,
            "W127_LINKED_UNWRITABLE_INTERACTIVE_CONSTANT",
            format!(
                "enabled `{}` receives a constant one-way value with neither a writable binding nor a change handler",
                control.tag
            ),
            "bind writable state with `<=>`, supply an `on change` / request handler, use `default-value`, or mark the control disabled/read-only",
        );
        if entry.span != control.span {
            item.related_spans.push(self.related(
                control.span,
                format!(
                    "This `{}` receives the constant through the template call chain",
                    control.tag
                ),
            ));
        }
        self.warn_once(item);
    }
}

fn resolve_port<'a>(
    blueprint: &'a UiBlueprint,
    node: &'a BlueprintNode,
    prop_name: &str,
    owners: &[&'a BlueprintNode],
    stack: &[CallFrame<'a>],
    writable_allowed: bool,
) -> PortResolution<'a> {
    if let Some(bind) = node.prop(&format!("bind:{prop_name}")) {
        return resolve_write_expr(blueprint, bind, owners, stack, writable_allowed, true);
    }
    let Some(entry) = node.prop(prop_name) else {
        return PortResolution::Absent;
    };
    let is_forward = entry
        .annotation
        .as_deref()
        .is_some_and(|annotation| annotation.starts_with("@forward:"));
    if is_forward {
        return resolve_forward_expr(blueprint, entry, owners, stack, writable_allowed);
    }
    resolve_readonly_expr(blueprint, entry, owners, stack)
}

fn resolve_write_expr<'a>(
    blueprint: &'a UiBlueprint,
    entry: &'a BlueprintEntry,
    owners: &[&'a BlueprintNode],
    stack: &[CallFrame<'a>],
    writable_allowed: bool,
    from_bind: bool,
) -> PortResolution<'a> {
    let Some(path) = simple_path(entry) else {
        return PortResolution::ReadOnly {
            entry,
            is_literal_false: false,
            is_literal_null: false,
            is_literal_constant: false,
            is_unresolved_param: false,
        };
    };
    let head = path[0];
    if path.len() == 1
        && let Some(param) = template_param(owners, head)
    {
        if let Some((frame, rest)) = stack.split_last() {
            return resolve_caller_arg(
                blueprint,
                frame,
                rest,
                param,
                head,
                writable_allowed && from_bind,
            );
        }
        return PortResolution::ReadOnly {
            entry,
            is_literal_false: false,
            is_literal_null: false,
            is_literal_constant: false,
            is_unresolved_param: true,
        };
    }
    if writable_allowed
        && let Some(decl) = resolve_value_decl(blueprint, owners, entry.span.file_id, head)
        && matches!(decl.tag.as_str(), "state" | "extern")
    {
        return PortResolution::Writable {
            decl,
            span: entry.span,
            path,
            owners: owners.to_vec(),
        };
    }
    PortResolution::ReadOnly {
        entry,
        is_literal_false: false,
        is_literal_null: false,
        is_literal_constant: false,
        is_unresolved_param: false,
    }
}

fn resolve_forward_expr<'a>(
    blueprint: &'a UiBlueprint,
    entry: &'a BlueprintEntry,
    owners: &[&'a BlueprintNode],
    stack: &[CallFrame<'a>],
    writable_allowed: bool,
) -> PortResolution<'a> {
    let PropExpr::Expression(source) = &entry.value else {
        return resolve_readonly_expr(blueprint, entry, owners, stack);
    };
    let spine = coalesce_leading_paths(source);
    if let Some(first_path) = spine.first() {
        let head = first_path[0];
        if first_path.len() == 1
            && let Some(param) = template_param(owners, head)
        {
            if let Some((frame, rest)) = stack.split_last() {
                return resolve_caller_arg(blueprint, frame, rest, param, head, writable_allowed);
            }
            return PortResolution::ReadOnly {
                entry,
                is_literal_false: false,
                is_literal_null: false,
                is_literal_constant: false,
                is_unresolved_param: true,
            };
        }
        if writable_allowed
            && let Some(decl) = resolve_value_decl(blueprint, owners, entry.span.file_id, head)
            && matches!(decl.tag.as_str(), "state" | "extern")
        {
            return PortResolution::Writable {
                decl,
                span: entry.span,
                path: first_path.clone(),
                owners: owners.to_vec(),
            };
        }
    }
    resolve_readonly_expr(blueprint, entry, owners, stack)
}

fn resolve_readonly_expr<'a>(
    blueprint: &'a UiBlueprint,
    entry: &'a BlueprintEntry,
    owners: &[&'a BlueprintNode],
    stack: &[CallFrame<'a>],
) -> PortResolution<'a> {
    if let Some(path) = simple_path(entry)
        && path.len() == 1
        && let Some(param) = template_param(owners, path[0])
    {
        if let Some((frame, rest)) = stack.split_last() {
            return resolve_caller_arg(blueprint, frame, rest, param, path[0], false);
        }
        return PortResolution::ReadOnly {
            entry,
            is_literal_false: false,
            is_literal_null: false,
            is_literal_constant: false,
            is_unresolved_param: true,
        };
    }
    let (is_literal_false, is_literal_null, is_literal_constant) = classify_literal(&entry.value);
    PortResolution::ReadOnly {
        entry,
        is_literal_false,
        is_literal_null,
        is_literal_constant,
        is_unresolved_param: false,
    }
}

fn resolve_caller_arg<'a>(
    blueprint: &'a UiBlueprint,
    frame: &CallFrame<'a>,
    rest: &[CallFrame<'a>],
    _param: &'a BlueprintNode,
    param_name: &str,
    writable_allowed: bool,
) -> PortResolution<'a> {
    if frame.call.prop(&format!("bind:{param_name}")).is_some()
        || frame.call.prop(param_name).is_some()
    {
        return resolve_port(
            blueprint,
            frame.call,
            param_name,
            &frame.caller_owners,
            rest,
            writable_allowed,
        );
    }
    PortResolution::Omitted
}

fn resolves_literal_bool<'a>(
    blueprint: &'a UiBlueprint,
    node: &'a BlueprintNode,
    prop_name: &str,
    owners: &[&'a BlueprintNode],
    stack: &[CallFrame<'a>],
) -> Option<bool> {
    if literal_bool(node.prop(prop_name), true) {
        return Some(true);
    }
    if literal_bool(node.prop(prop_name), false) {
        return Some(false);
    }
    match resolve_port(blueprint, node, prop_name, owners, stack, false) {
        PortResolution::ReadOnly { entry, .. } => match &entry.value {
            PropExpr::Literal(UiValue::Bool(value)) => Some(*value),
            _ => None,
        },
        _ => None,
    }
}

fn has_effective_handler(
    node: &BlueprintNode,
    events: &[&str],
    parts: &[&BlueprintNode],
    stack: &[CallFrame<'_>],
) -> bool {
    let targets = std::iter::once(node).chain(parts.iter().copied());
    for target in targets {
        for &event in events {
            if target
                .prop(&format!("on-{event}"))
                .is_some_and(|entry| !matches!(entry.value, PropExpr::Literal(UiValue::Null)))
            {
                return true;
            }
        }
        for handler in target.children.iter().filter(|child| {
            child.tag == "on" && text(child.arg(0)).is_some_and(|name| events.contains(&name))
        }) {
            if handler_body_is_effective(&handler.children, stack) {
                return true;
            }
        }
    }
    false
}

fn handler_body_is_effective(ops: &[BlueprintNode], stack: &[CallFrame<'_>]) -> bool {
    for op in ops {
        match op.tag.as_str() {
            "emit" => {
                if let Some(PropExpr::Expression(target)) = op.arg(0).map(|arg| &arg.value)
                    && let Some(event_name) = target.strip_prefix("self::")
                {
                    let Some((frame, rest)) = stack.split_last() else {
                        // Standalone library template: emitting `self::event` is valid on its own.
                        return true;
                    };
                    if has_effective_handler(frame.call, &[event_name], &[], rest) {
                        return true;
                    }
                } else {
                    return true;
                }
            }
            "if" | "else-if" | "else" | "for" | "match" | "match-arm" => {
                if handler_body_is_effective(&op.children, stack) {
                    return true;
                }
            }
            "let" => {}
            _ => return true,
        }
    }
    false
}

fn classify_literal(value: &PropExpr) -> (bool, bool, bool) {
    match value {
        PropExpr::Literal(UiValue::Bool(false)) => (true, false, true),
        PropExpr::Literal(UiValue::Null) => (false, true, true),
        PropExpr::Literal(_) => (false, false, true),
        _ => (false, false, false),
    }
}

fn simple_path(entry: &BlueprintEntry) -> Option<Vec<&str>> {
    let (PropExpr::WriteTarget(raw) | PropExpr::Expression(raw)) = &entry.value else {
        return None;
    };
    let mut value = raw.trim();
    while let Some(inner) = value
        .strip_prefix('(')
        .and_then(|value| value.strip_suffix(')'))
    {
        value = inner.trim();
    }
    let parts: Vec<_> = value.split('.').map(str::trim).collect();
    (!parts.is_empty() && parts.iter().all(|part| identifier(part))).then_some(parts)
}

fn coalesce_leading_paths(source: &str) -> Vec<Vec<&str>> {
    let parsed = fret_syntax::parse_expr(source);
    if !parsed.is_ok() {
        return Vec::new();
    }
    let Some(root) = parsed
        .root()
        .children()
        .find(|node| Expr::cast(node.clone()).is_some())
    else {
        return Vec::new();
    };
    let mut ranges = Vec::new();
    collect_coalesce_branches(root, &mut ranges);
    ranges
        .into_iter()
        .filter_map(|range| {
            let slice = source.get(range.start as usize..range.end as usize)?.trim();
            let parts: Vec<_> = slice.split('.').map(str::trim).collect();
            (!parts.is_empty() && parts.iter().all(|part| identifier(part))).then_some(parts)
        })
        .collect()
}

fn collect_coalesce_branches(mut node: SyntaxNode, out: &mut Vec<fret_syntax::TextRange>) {
    while node.kind() == K::ParenExpr {
        let Some(inner) = node
            .children()
            .find(|child| Expr::cast(child.clone()).is_some())
        else {
            return;
        };
        node = inner;
    }
    if node.kind() == K::BinaryExpr && ast::token(&node, K::Coalesce).is_some() {
        for operand in node
            .children()
            .filter(|child| Expr::cast(child.clone()).is_some())
        {
            collect_coalesce_branches(operand, out);
        }
        return;
    }
    out.push(node.range());
}

fn template_param<'a>(owners: &[&'a BlueprintNode], name: &str) -> Option<&'a BlueprintNode> {
    let template = owners.iter().rev().find(|owner| owner.tag == "template")?;
    template
        .children
        .iter()
        .find(|child| child.tag == "param" && text(child.arg(0)) == Some(name))
}

fn decl_local_name(node: &BlueprintNode) -> Option<&str> {
    let arg = node.arg(0)?;
    arg.annotation.as_deref().or_else(|| arg.as_str())
}

fn resolve_value_decl<'a>(
    blueprint: &'a UiBlueprint,
    owners: &[&'a BlueprintNode],
    file_id: u32,
    name: &str,
) -> Option<&'a BlueprintNode> {
    for owner in owners.iter().rev() {
        if let Some(found) = owner.children.iter().rev().find(|child| {
            matches!(
                child.tag.as_str(),
                "param" | "state" | "let" | "computed" | "extern"
            ) && decl_local_name(child) == Some(name)
        }) {
            return Some(found);
        }
    }
    blueprint.declarations.iter().rev().find(|decl| {
        decl.span.file_id == file_id
            && matches!(decl.tag.as_str(), "state" | "extern")
            && decl_local_name(decl) == Some(name)
    })
}

fn is_bool_declaration(node: &BlueprintNode, types: Option<&TypeGraph>) -> bool {
    if let Some(graph) = types
        && let Some(ty) = graph.declaration_type(node.span)
    {
        return matches!(
            unwrap_nullable(graph, ty),
            Some(Type::Scalar(_, ValueKind::Bool))
        );
    }
    text(node.prop("@type"))
        .is_some_and(|kind| matches!(kind.trim_end_matches('?'), "Bool" | "bool"))
}

fn is_integer_target(
    _blueprint: &UiBlueprint,
    decl: &BlueprintNode,
    path: &[&str],
    _owners: &[&BlueprintNode],
    types: Option<&TypeGraph>,
) -> bool {
    if let Some(graph) = types
        && let Some(mut ty) = graph.declaration_type(decl.span)
    {
        for &field in &path[1..] {
            let Some(next) = field_type(graph, ty, field) else {
                return false;
            };
            ty = next;
        }
        return matches!(
            unwrap_nullable(graph, ty),
            Some(Type::Scalar(_, ValueKind::I64 | ValueKind::U64))
        );
    }
    path.len() == 1
        && text(decl.prop("@type"))
            .is_some_and(|kind| matches!(kind.trim_end_matches('?'), "Int" | "i64" | "u64"))
}

fn unwrap_nullable(graph: &TypeGraph, ty: fret_data::schema::TypeId) -> Option<&Type> {
    match graph.get_type(ty)? {
        Type::Nullable(inner) => graph.get_type(*inner),
        other => Some(other),
    }
}

fn field_type(
    graph: &TypeGraph,
    ty: fret_data::schema::TypeId,
    field: &str,
) -> Option<fret_data::schema::TypeId> {
    let inner_id = match graph.get_type(ty)? {
        Type::Nullable(inner) => *inner,
        _ => ty,
    };
    match graph.get_type(inner_id)? {
        Type::Map(value) => Some(*value),
        Type::Nominal(_) => {
            let (_, fret_data::schema::Members::Struct(fields)) = graph.nominal_type(inner_id)?
            else {
                return None;
            };
            fields
                .iter()
                .find(|(name, _, _)| name == field)
                .map(|(_, id, _)| *id)
        }
        _ => None,
    }
}
