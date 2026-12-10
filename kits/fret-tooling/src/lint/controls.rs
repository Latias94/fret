use std::collections::HashSet;

use fret_core::semantics::SemanticsRole as Role;
use fret_data::{BlueprintEntry, BlueprintNode, PropExpr, UiValue, patch::CustomTagSpec};

use crate::Diagnostic;

use super::{
    SkinLint,
    accessibility::{
        ResizeCursors, explicit_interaction, interactive_button, supplies_numeric_actions,
    },
    cascade::{NodeStyles, StyleIndex},
    descendants, has_part, literal_bool,
    overlays::{POPUP_COLLECTIONS, is_overlay},
    parts::collect_parts,
    styles::{matches_prefix, positive_pseudo, style_visible, top_level_colons},
    template, template_call, text,
};

fn static_aria_hidden_entry<'a>(local: &NodeStyles<'a, '_>) -> Option<&'a BlueprintEntry> {
    let entry = local
        .definite_property("aria-hidden")
        .filter(|entry| matches!(entry.value, PropExpr::Literal(UiValue::Bool(true))))?;
    if local.could_style("aria-hidden", |entry| {
        !matches!(entry.value, PropExpr::Literal(UiValue::Bool(true)))
    }) {
        return None;
    }
    Some(entry)
}

pub(super) fn check_controls<'a>(
    lint: &mut SkinLint<'a>,
    index: &StyleIndex<'a>,
    tags: &[CustomTagSpec],
    resize_cursors: &mut ResizeCursors<'a>,
) -> Vec<Diagnostic> {
    let blueprint = lint.blueprint;
    let uri = lint.uri;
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
    let mut numeric_parts = HashSet::new();
    for control in descendants(&blueprint.declarations) {
        lint.scroll_properties(control);
        lint.duplicate_accessible_name(control);
        if let Some(definition) = template_call(blueprint, control) {
            lint.shadowed_items_slot(control, definition);
            lint.template_dismiss(control, definition);
        }
        let local = index.for_node(control);
        for collision in local.collisions() {
            lint.state_override(collision);
        }
        for conflict in local.state_conflicts() {
            lint.state_conflict(conflict);
        }
        if interactive_button(control, &local) {
            lint.icon_name(control, &local, index);
        }
        let role = text(local.definite_property("role"));
        if role == Some("splitter")
            || (role == Some("separator")
                && local.definite_property("aria-orientation").is_some()
                && explicit_interaction(control, &local))
        {
            resize_cursors.observe(
                lint,
                control,
                &local,
                text(local.definite_property("aria-orientation")),
                resize_axis(&local, "aria-orientation", Some("horizontal")),
            );
        }
        lint.multiline_enter(control);
        lint.degenerate_range(control, tags);
        if control.tag == "accordion" {
            lint.accordion_headings(control, index, tags);
        }
        let Some(spec) = tags.iter().find(|spec| spec.tag == control.tag) else {
            continue;
        };
        if let Some(entry) = static_aria_hidden_entry(&local) {
            diagnostics.push(Diagnostic::warning(
                blueprint,
                entry.span,
                uri,
                "W142_ARIA_HIDDEN_BLOCKS_PAINT",
                format!(
                    "static `aria-hidden: true` on `{}` sets `SemanticsFlags::HIDDEN` and prevents painting the entire control",
                    control.tag
                ),
                "remove `aria-hidden: true` (or bind it dynamically); use `opacity: 0` and `pointer-filter: \"ignore-tree\"` for initially hidden visual projections".to_owned(),
            ));
        }
        let mut parts = Vec::new();
        let complete = collect_parts(blueprint, &control.children, tags, &mut parts, 0);
        if control.tag == "base_button"
            && complete
            && !parts.iter().any(|part| has_part(part, "trigger"))
        {
            lint.icon_name(control, &local, index);
        }
        lint.overlay(control, &parts, tags, complete);
        lint.virtual_collection_contract(control, tags);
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
            let local = index.for_node(part);
            if let Some(entry) = static_aria_hidden_entry(&local) {
                diagnostics.push(Diagnostic::warning(
                    blueprint,
                    entry.span,
                    uri,
                    "W142_ARIA_HIDDEN_BLOCKS_PAINT",
                    format!(
                        "static `aria-hidden: true` on `{}` `@part({name})` sets `SemanticsFlags::HIDDEN` and prevents painting this part",
                        control.tag
                    ),
                    "remove `aria-hidden: true` (or bind it dynamically); use `opacity: 0` and `pointer-filter: \"ignore-tree\"` for initially hidden visual slots".to_owned(),
                ));
            }
            if (name == "content" && is_overlay(&control.tag))
                || (name == "item"
                    && spec
                        .control_metadata()
                        .keyed_parts
                        .iter()
                        .any(|part| part.0 == name))
            {
                lint.closed_motion(part, &local, name == "content");
            }
            let Some(projection) = spec
                .projections()
                .iter()
                .find(|p| p.part.is_some_and(|id| id.0 == name))
            else {
                continue;
            };
            if matches!(name, "trigger" | "close" | "clear")
                && matches!(
                    projection.role,
                    Role::Button | Role::ComboBox | Role::CheckBox | Role::Switch
                )
                && !interactive_button(part, &local)
                && !literal_bool(local.definite_property("focusable"), false)
                && text(local.definite_property("focus-mode")) != Some("none")
            {
                lint.icon_name(part, &local, index);
            }
            if projection.role == Role::Splitter {
                let orientation = index.for_node(control);
                resize_cursors.observe(
                    lint,
                    part,
                    &local,
                    text(orientation.definite_property("orientation")),
                    resize_axis(
                        &orientation,
                        "orientation",
                        (control.tag == "split_pane").then_some("horizontal"),
                    ),
                );
            }
            if supplies_numeric_actions(&control.tag)
                && matches!(
                    projection.role,
                    Role::Slider | Role::SpinButton | Role::Splitter
                )
            {
                numeric_parts.insert(part.span);
            }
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
    for node in descendants(&blueprint.declarations) {
        let local = index.for_node(node);
        if !supplies_numeric_actions(&node.tag) && !numeric_parts.contains(&node.span) {
            lint.numeric_range(node, &local);
        }
        if local
            .definite_property("role")
            .and_then(BlueprintEntry::as_str)
            == Some("alert")
            || has_part(node, "error")
        {
            lint.alert_text(node, node, index, &mut HashSet::new());
        }
    }
    diagnostics
}

impl SkinLint<'_> {
    fn degenerate_range(&mut self, node: &BlueprintNode, tags: &[CustomTagSpec]) {
        if !matches!(node.tag.as_str(), "slider" | "drag_number" | "stepper") {
            return;
        }
        if let Some(min) = node.prop("min")
            && let Some(max) = node.prop("max")
            && let (Some(lower), Some(upper)) = (numeric_literal(min), numeric_literal(max))
            && lower > upper
        {
            let mut item = self.warning(
                min.span,
                "W121_DEGENERATE_CONTROL_RANGE",
                format!("`{}` has a minimum greater than its maximum", node.tag),
                "set min less than or equal to max",
            );
            item.related_spans
                .push(self.related(max.span, "The maximum bound is declared here"));
            self.diagnostics.push(item);
        }
        if let Some(step) = node.prop("step")
            && numeric_literal(step).is_some_and(|value| value <= 0.0)
        {
            self.warn(
                step.span,
                "W121_DEGENERATE_CONTROL_RANGE",
                format!("`{}` has a nonpositive step", node.tag),
                "set step to a positive number",
            );
        }
        if node.tag == "slider"
            && let (Some(min), Some(max), Some(step), Some(gap)) = (
                node.prop("min"),
                node.prop("max"),
                node.prop("step"),
                node.prop("min-steps-between-values"),
            )
            && let (Some(lower), Some(upper), Some(increment), Some(gap_steps)) = (
                numeric_literal(min),
                numeric_literal(max),
                numeric_literal(step),
                numeric_literal(gap),
            )
            && lower <= upper
            && increment > 0.0
            && gap_steps >= 1.0
            && let Some(thumbs) = static_thumb_count(&node.children, tags)
            && thumbs >= 2
        {
            let required = increment * gap_steps.floor() * (thumbs - 1) as f64;
            let available = upper - lower;
            let rounding = available * (4.0 * f64::EPSILON);
            if required - available > rounding {
                let mut item = self.warning(
                    gap.span,
                    "W121_IMPOSSIBLE_THUMB_SPACING",
                    format!(
                        "spacing {thumbs} slider thumbs requires a range of {required}, but the declared range is {available}"
                    ),
                    "reduce min-steps-between-values, increase the range, or use fewer thumbs",
                );
                item.related_spans = vec![
                    self.related(min.span, "The minimum bound is declared here"),
                    self.related(max.span, "The maximum bound is declared here"),
                    self.related(step.span, "The step size is declared here"),
                ];
                self.diagnostics.push(item);
            }
        }
    }

    fn virtual_collection_contract(&mut self, control: &BlueprintNode, tags: &[CustomTagSpec]) {
        if !matches!(
            control.tag.as_str(),
            "listbox" | "select" | "combobox" | "autocomplete" | "command_palette"
        ) {
            return;
        }
        let mut virtual_option_loops = Vec::new();
        collect_virtual_option_loops(
            &control.children,
            tags,
            control.prop("@virtual-adapter").map(|_| control),
            false,
            &mut virtual_option_loops,
        );
        for (loop_node, host_node, guarded) in &virtual_option_loops {
            let Some(host) = host_node else {
                continue;
            };
            if !guarded
                && let Some(when_entry) = host.prop("@virtual-when")
                && !literal_bool(Some(when_entry), true)
            {
                let span = loop_node
                    .prop("@virtual-adapter")
                    .map_or(loop_node.span, |entry| entry.span);
                let mut item = self.warning(
                    span,
                    "W137_VIRTUAL_COLLECTION_ADAPTER",
                    format!(
                        "`{}` renders an unconditional `for ... @virtual` option loop under a conditional `@virtual(..., when: ...)` viewport",
                        control.tag
                    ),
                    "wrap the `for ... @virtual` option loop in an `if (...)` matching the viewport's `when` guard",
                );
                item.related_spans.push(self.related(
                    when_entry.span,
                    "The conditional `@virtual` guard is declared here",
                ));
                self.diagnostics.push(item);
            }
        }
        if control.tag == "command_palette"
            && let Some((_, Some(host), _)) = virtual_option_loops.first()
            && let Some(host_entry) = host.prop("@virtual-adapter")
            && control
                .prop("authored-results")
                .is_none_or(|entry| literal_bool(Some(entry), false))
        {
            self.warn(
                host_entry.span,
                "W137_VIRTUAL_COLLECTION_ADAPTER",
                "virtual `command_palette` with `@part(option)` rows does not enable `authored-results`",
                "set `authored-results: true` (or `virtualized || ...`) on `command_palette`",
            );
        }
    }
}

fn collect_virtual_option_loops<'a>(
    nodes: &'a [BlueprintNode],
    tags: &[CustomTagSpec],
    enclosing_host: Option<&'a BlueprintNode>,
    guarded: bool,
    out: &mut Vec<(&'a BlueprintNode, Option<&'a BlueprintNode>, bool)>,
) {
    for node in nodes {
        if node.tag == "virtual-for" {
            if contains_option_part(&node.children, tags) {
                out.push((node, enclosing_host, guarded));
            }
            continue;
        }
        if tags.iter().any(|spec| spec.tag == node.tag)
            && matches!(
                node.tag.as_str(),
                "listbox" | "select" | "combobox" | "autocomplete" | "command_palette"
            )
        {
            continue;
        }
        let next_host = node
            .prop("@virtual-adapter")
            .map(|_| node)
            .or(enclosing_host);
        let next_guarded =
            guarded || matches!(node.tag.as_str(), "if" | "else-if" | "else" | "match");
        collect_virtual_option_loops(&node.children, tags, next_host, next_guarded, out);
    }
}

fn contains_option_part(nodes: &[BlueprintNode], tags: &[CustomTagSpec]) -> bool {
    for node in nodes {
        if has_part(node, "option") {
            return true;
        }
        if tags.iter().any(|spec| spec.tag == node.tag)
            && matches!(
                node.tag.as_str(),
                "listbox" | "select" | "combobox" | "autocomplete" | "command_palette"
            )
        {
            continue;
        }
        if contains_option_part(&node.children, tags) {
            return true;
        }
    }
    false
}

fn resize_axis<'a>(
    styles: &NodeStyles<'a, '_>,
    property: &str,
    default: Option<&'a str>,
) -> Option<&'a str> {
    if let Some(entry) = styles.definite_property(property) {
        entry.as_str()
    } else if styles.could_supply(property, |_| true) {
        None
    } else {
        default
    }
}

pub(super) fn numeric_literal(entry: &BlueprintEntry) -> Option<f64> {
    let PropExpr::Literal(value) = &entry.value else {
        return None;
    };
    value
        .as_f64()
        .or_else(|| value.as_i64().map(|value| value as f64))
        .filter(|value| value.is_finite())
}

fn static_thumb_count(nodes: &[BlueprintNode], tags: &[CustomTagSpec]) -> Option<usize> {
    let mut count = 0;
    for node in nodes {
        if tags
            .iter()
            .any(|tag| tag.tag == node.tag && tag.is_part_boundary())
        {
            continue;
        }
        match node.tag.as_str() {
            "if" if literal_bool(node.arg(0), false) => continue,
            "if" if literal_bool(node.arg(0), true) => {}
            "if" | "else-if" | "else" | "for" | "virtual-for" | "match" | "slot" | "use" => {
                return None;
            }
            _ => {}
        }
        if let Some(when) = node.prop("when") {
            if literal_bool(Some(when), false) {
                continue;
            }
            if !literal_bool(Some(when), true) {
                return None;
            }
        }
        count += usize::from(text(node.prop("part")) == Some("thumb"));
        count += static_thumb_count(&node.children, tags)?;
    }
    Some(count)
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
