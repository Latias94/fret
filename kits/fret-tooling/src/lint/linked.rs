use std::collections::HashSet;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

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
    SkinLint, descendants, literal_bool, not_rendered, styles::identifier, template_call, text,
};

const MAX_LINKED_TEMPLATE_VISITS: usize = 4096;

#[cfg(test)]
static LAST_TEMPLATE_VISITS: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn last_linked_template_visits() -> usize {
    LAST_TEMPLATE_VISITS.load(Ordering::Relaxed)
}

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
const MODAL_EXIT_EVENTS: &[&str] = &["dismiss", "open-change", "open_change"];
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

#[derive(Clone, PartialEq, Eq, Hash)]
enum ParamSummary {
    Omitted,
    Absent,
    Writable { decl: SourceSpan, path: Vec<String> },
    LiteralBool(bool),
    LiteralNull,
    LiteralConstant(SourceSpan),
    UnresolvedParam,
    ReadOnlyDynamic,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct TemplateVisitKey {
    callee: SourceSpan,
    params: Vec<ParamSummary>,
    subscribed_events: Vec<String>,
}

struct LinkedWalkState {
    visited: HashSet<TemplateVisitKey>,
    visits: usize,
}

impl LinkedWalkState {
    fn new() -> Self {
        Self {
            visited: HashSet::new(),
            visits: 0,
        }
    }
}

#[derive(Clone)]
struct CallFrame<'a> {
    call: &'a BlueprintNode,
    callee: &'a BlueprintNode,
    caller_owners: Vec<&'a BlueprintNode>,
}

#[derive(Clone)]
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
        let mut walk = LinkedWalkState::new();
        for root in entry_points {
            owners.clear();
            stack.clear();
            owners.push(root);
            self.walk_linked(
                &root.children,
                tags,
                types,
                &mut owners,
                &mut stack,
                &mut walk,
            );
        }
        #[cfg(test)]
        LAST_TEMPLATE_VISITS.store(walk.visits, Ordering::Relaxed);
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
            // Only flag paths whose terminal state segment denotes transient interaction visuals
            // (so persistent domain preferences like `settings.hover.enabled` do not false-positive).
            let terminal = path.rsplit(['.', '/']).next().unwrap_or(path);
            let normalized = terminal.to_ascii_lowercase();
            let leaf = normalized.strip_prefix("is_").unwrap_or(&normalized);
            let has_transient = TRANSIENT_VISUAL_SEGMENTS.contains(&leaf);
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
        walk: &mut LinkedWalkState,
    ) {
        for node in nodes {
            if walk.visits >= MAX_LINKED_TEMPLATE_VISITS {
                return;
            }
            if matches!(node.tag.as_str(), "style" | "on") || not_rendered(node) {
                continue;
            }
            if let Some(callee) = template_call(self.blueprint, node) {
                // Walk any inline children/slots authored on the callsite in caller scope.
                owners.push(node);
                self.walk_linked(&node.children, tags, types, owners, stack, walk);
                owners.pop();

                if stack.len() < 32
                    && walk.visits < MAX_LINKED_TEMPLATE_VISITS
                    && !stack.iter().any(|frame| frame.callee.span == callee.span)
                {
                    let key = build_visit_key(self.blueprint, node, callee, owners, stack);
                    if !walk.visited.insert(key) {
                        continue;
                    }
                    walk.visits += 1;
                    let caller_owners = owners.clone();
                    stack.push(CallFrame {
                        call: node,
                        callee,
                        caller_owners,
                    });
                    let mut callee_owners = vec![callee];
                    self.walk_linked(
                        &callee.children,
                        tags,
                        types,
                        &mut callee_owners,
                        stack,
                        walk,
                    );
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
            self.walk_linked(&node.children, tags, types, owners, stack, walk);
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
        let mut part_owners = owners.to_vec();
        part_owners.push(control);
        let mut part_stack = stack.to_vec();
        let complete = collect_parts_with_frames(
            self.blueprint,
            &control.children,
            tags,
            &mut part_owners,
            &mut part_stack,
            &mut parts,
            0,
        );
        let contents: Vec<_> = parts
            .into_iter()
            .filter(|(part, _)| text(part.prop("part")) == Some("content"))
            .collect();
        if !complete && contents.is_empty() {
            return;
        }
        if has_effective_handler(control, MODAL_EXIT_EVENTS, stack)
            || contents.iter().any(|(part, frame_stack)| {
                has_effective_handler(part, MODAL_EXIT_EVENTS, frame_stack)
            })
        {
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
        if has_effective_handler(control, VALUE_REQUEST_EVENTS, stack) {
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
                !from_bind,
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
    let branches = coalesce_branches(source);
    if branches.is_empty() {
        return resolve_readonly_expr(blueprint, entry, owners, stack);
    }

    let mut supplied_seen = false;
    let mut null_entry: Option<&'a BlueprintEntry> = None;
    for (index, branch) in branches.iter().enumerate() {
        let is_terminal = index + 1 == branches.len();
        if let Some(path) = parse_identifier_path(branch) {
            let head = path[0];
            if path.len() == 1
                && let Some(param) = template_param(owners, head)
            {
                let Some((frame, rest)) = stack.split_last() else {
                    return PortResolution::ReadOnly {
                        entry,
                        is_literal_false: false,
                        is_literal_null: false,
                        is_literal_constant: false,
                        is_unresolved_param: true,
                    };
                };
                // Per spec 3.2: `<=?>` skips Omitted params before the first supplied slot;
                // once a supplied slot was seen (with a null value), ordinary `??` reads defaults.
                let branch_writable = writable_allowed && !supplied_seen;
                match resolve_caller_arg(
                    blueprint,
                    frame,
                    rest,
                    param,
                    head,
                    branch_writable,
                    supplied_seen,
                ) {
                    PortResolution::Omitted | PortResolution::Absent => {
                        continue;
                    }
                    writable @ PortResolution::Writable { .. } => {
                        if !supplied_seen {
                            return writable;
                        }
                        return PortResolution::ReadOnly {
                            entry,
                            is_literal_false: false,
                            is_literal_null: false,
                            is_literal_constant: false,
                            is_unresolved_param: false,
                        };
                    }
                    PortResolution::ReadOnly {
                        entry: ro_entry,
                        is_literal_null: true,
                        ..
                    } => {
                        supplied_seen = true;
                        null_entry.get_or_insert(ro_entry);
                        continue;
                    }
                    other @ PortResolution::ReadOnly { .. } => {
                        return other;
                    }
                }
            }
            if !supplied_seen
                && is_terminal
                && writable_allowed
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
            return PortResolution::ReadOnly {
                entry,
                is_literal_false: false,
                is_literal_null: false,
                is_literal_constant: false,
                is_unresolved_param: false,
            };
        }
        if let Some((is_false, is_null, is_const)) = classify_expr_literal(branch) {
            if is_null {
                supplied_seen = true;
                null_entry.get_or_insert(entry);
                continue;
            }
            return PortResolution::ReadOnly {
                entry,
                is_literal_false: is_false,
                is_literal_null: false,
                is_literal_constant: is_const,
                is_unresolved_param: false,
            };
        }
        return PortResolution::ReadOnly {
            entry,
            is_literal_false: false,
            is_literal_null: false,
            is_literal_constant: false,
            is_unresolved_param: false,
        };
    }

    if let Some(null_entry) = null_entry {
        PortResolution::ReadOnly {
            entry: null_entry,
            is_literal_false: false,
            is_literal_null: true,
            is_literal_constant: true,
            is_unresolved_param: false,
        }
    } else {
        PortResolution::Omitted
    }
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
            return resolve_caller_arg(blueprint, frame, rest, param, path[0], false, true);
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
    param: &'a BlueprintNode,
    param_name: &str,
    writable_allowed: bool,
    use_default_on_omit: bool,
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
    if use_default_on_omit && let Some(default_entry) = param.arg(1) {
        let callee_owners = [frame.callee];
        let (is_literal_false, is_literal_null, is_literal_constant) =
            classify_literal(&default_entry.value);
        if is_literal_constant {
            return PortResolution::ReadOnly {
                entry: default_entry,
                is_literal_false,
                is_literal_null,
                is_literal_constant,
                is_unresolved_param: false,
            };
        }
        return resolve_readonly_expr(blueprint, default_entry, &callee_owners, rest);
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

fn has_effective_handler(target: &BlueprintNode, events: &[&str], stack: &[CallFrame<'_>]) -> bool {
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
                    if has_effective_handler(frame.call, &[event_name], rest) {
                        return true;
                    }
                } else {
                    return true;
                }
            }
            "set" | "write-intent" => return true,
            "event-if" | "event-match" | "event-arm" | "if" | "else-if" | "else" | "for"
            | "match" | "match-arm" => {
                if handler_body_is_effective(&op.children, stack) {
                    return true;
                }
            }
            "let" => {}
            _ => {}
        }
    }
    false
}

fn collect_parts_with_frames<'a>(
    blueprint: &'a UiBlueprint,
    nodes: &'a [BlueprintNode],
    tags: &[CustomTagSpec],
    owners: &mut Vec<&'a BlueprintNode>,
    stack: &mut Vec<CallFrame<'a>>,
    parts: &mut Vec<(&'a BlueprintNode, Vec<CallFrame<'a>>)>,
    depth: usize,
) -> bool {
    if depth == 32 {
        return false;
    }
    let mut complete = true;
    for node in nodes {
        if let Some(callee) = template_call(blueprint, node) {
            if stack.len() < 32 && !stack.iter().any(|frame| frame.callee.span == callee.span) {
                let caller_owners = owners.clone();
                stack.push(CallFrame {
                    call: node,
                    callee,
                    caller_owners,
                });
                let mut callee_owners = vec![callee];
                complete &= collect_parts_with_frames(
                    blueprint,
                    &callee.children,
                    tags,
                    &mut callee_owners,
                    stack,
                    parts,
                    depth + 1,
                );
                stack.pop();
            } else {
                complete = false;
            }
        } else if node.tag == "use" {
            complete = false;
        }
        if node.tag == "slot" {
            complete = false;
        }
        if tags
            .iter()
            .any(|tag| tag.tag == node.tag && !tag.parts().is_empty())
        {
            continue;
        }
        if node.prop("part").is_some() {
            parts.push((node, stack.clone()));
        }
        owners.push(node);
        complete &= collect_parts_with_frames(
            blueprint,
            &node.children,
            tags,
            owners,
            stack,
            parts,
            depth + 1,
        );
        owners.pop();
    }
    complete
}

fn build_visit_key<'a>(
    blueprint: &'a UiBlueprint,
    call: &'a BlueprintNode,
    callee: &'a BlueprintNode,
    caller_owners: &[&'a BlueprintNode],
    stack: &[CallFrame<'a>],
) -> TemplateVisitKey {
    let params = callee
        .children
        .iter()
        .filter(|child| child.tag == "param")
        .filter_map(|param| text(param.arg(0)))
        .map(|name| {
            if call.prop(&format!("bind:{name}")).is_none() && call.prop(name).is_none() {
                return ParamSummary::Omitted;
            }
            match resolve_port(blueprint, call, name, caller_owners, stack, true) {
                PortResolution::Writable { decl, path, .. } => ParamSummary::Writable {
                    decl: decl.span,
                    path: path.into_iter().map(str::to_owned).collect(),
                },
                PortResolution::ReadOnly {
                    entry,
                    is_literal_null: true,
                    ..
                } => {
                    let _ = entry;
                    ParamSummary::LiteralNull
                }
                PortResolution::ReadOnly {
                    entry,
                    is_literal_constant: true,
                    ..
                } => match entry.value {
                    PropExpr::Literal(UiValue::Bool(b)) => ParamSummary::LiteralBool(b),
                    _ => ParamSummary::LiteralConstant(entry.span),
                },
                PortResolution::ReadOnly {
                    is_unresolved_param: true,
                    ..
                } => ParamSummary::UnresolvedParam,
                PortResolution::ReadOnly { .. } => ParamSummary::ReadOnlyDynamic,
                PortResolution::Omitted => ParamSummary::Omitted,
                PortResolution::Absent => ParamSummary::Absent,
            }
        })
        .collect();
    let mut subscribed_events: Vec<String> = callee
        .children
        .iter()
        .filter(|child| child.tag == "event")
        .filter_map(|event| text(event.arg(0)))
        .filter(|event_name| has_effective_handler(call, &[event_name], stack))
        .map(str::to_owned)
        .collect();
    subscribed_events.sort_unstable();
    subscribed_events.dedup();
    TemplateVisitKey {
        callee: callee.span,
        params,
        subscribed_events,
    }
}

fn classify_literal(value: &PropExpr) -> (bool, bool, bool) {
    match value {
        PropExpr::Literal(UiValue::Bool(false)) => (true, false, true),
        PropExpr::Literal(UiValue::Null) => (false, true, true),
        PropExpr::Literal(_) => (false, false, true),
        _ => (false, false, false),
    }
}

fn classify_expr_literal(raw: &str) -> Option<(bool, bool, bool)> {
    let trimmed = raw.trim();
    match trimmed {
        "false" => Some((true, false, true)),
        "true" => Some((false, false, true)),
        "null" => Some((false, true, true)),
        _ => {
            if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
                || trimmed.parse::<f64>().is_ok()
            {
                Some((false, false, true))
            } else {
                None
            }
        }
    }
}

fn parse_identifier_path(raw: &str) -> Option<Vec<&str>> {
    let mut value = raw.trim();
    while let Some(inner) = value
        .strip_prefix('(')
        .and_then(|value| value.strip_suffix(')'))
    {
        value = inner.trim();
    }
    if matches!(value, "true" | "false" | "null") {
        return None;
    }
    let parts: Vec<_> = value.split('.').map(str::trim).collect();
    (!parts.is_empty() && parts.iter().all(|part| identifier(part))).then_some(parts)
}

fn simple_path(entry: &BlueprintEntry) -> Option<Vec<&str>> {
    let (PropExpr::WriteTarget(raw) | PropExpr::Expression(raw)) = &entry.value else {
        return None;
    };
    parse_identifier_path(raw)
}

fn coalesce_branches(source: &str) -> Vec<&str> {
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
            source
                .get(range.start as usize..range.end as usize)
                .map(str::trim)
                .filter(|slice| !slice.is_empty())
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
