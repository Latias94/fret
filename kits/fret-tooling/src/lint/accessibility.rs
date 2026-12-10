use std::collections::{BTreeMap, HashSet};

use fret_data::{
    BlueprintEntry, BlueprintNode, PropExpr, SourceSpan, UiBlueprint, UiValue, asset::AssetUri,
    patch::CustomTagSpec,
};

use crate::{Diagnostic, machine_fix::lint_edits};

use super::{
    SkinLint,
    cascade::{NodeStyles, StyleIndex},
    descendants, has_part, literal_bool, not_rendered, template_call, text,
};

impl<'a> SkinLint<'a> {
    pub(super) fn duplicate_accessible_name(&mut self, node: &BlueprintNode) {
        if let (Some(reference), Some(label)) = (node.prop("labelled-by"), node.prop("aria-label"))
            && !matches!(reference.value, PropExpr::Literal(UiValue::Null))
            && reference
                .as_str()
                .is_none_or(|name| !name.trim().is_empty())
            && label.as_str().is_some_and(|name| !name.trim().is_empty())
        {
            let mut item = self.warning(
                label.span,
                "W152_DUPLICATE_ACCESSIBLE_NAME",
                "this node supplies both a static accessible label and a label reference",
                "use the label reference for the name, or make the two naming properties mutually exclusive",
            );
            item.related_spans
                .push(self.related(reference.span, "Label reference on the same node"));
            self.warn_once(item);
        }
    }

    pub(super) fn icon_name(
        &mut self,
        node: &'a BlueprintNode,
        styles: &NodeStyles<'_, '_>,
        index: &StyleIndex<'a>,
    ) {
        if not_rendered(node)
            || may_have_name(styles)
            || icon_only(self.blueprint, index, &node.children, false, 0) != Some(true)
        {
            return;
        }
        self.warn_once(self.warning(
            node.span,
            "W113_UNNAMED_ICON_BUTTON",
            "this icon-only button has no accessible name",
            "give the button a nonempty aria-label or labelled-by reference",
        ));
    }

    pub(super) fn alert_text(
        &mut self,
        alert: &'a BlueprintNode,
        node: &'a BlueprintNode,
        index: &StyleIndex<'a>,
        visited: &mut HashSet<SourceSpan>,
    ) {
        if not_rendered(node) {
            return;
        }
        if matches!(node.tag.as_str(), "text" | "rich_text" | "rich-text") {
            let styles = index.for_node(node);
            let truncation = styles
                .definite_property("text-overflow")
                .filter(|entry| matches!(entry.as_str(), Some("ellipsis" | "middle-ellipsis")))
                .or_else(|| {
                    styles.definite_property("max-lines").filter(|entry| {
                        matches!(
                            entry.value,
                            PropExpr::Literal(
                                UiValue::I64(1) | UiValue::U64(1) | UiValue::F64(1.0)
                            )
                        )
                    })
                })
                .or_else(|| {
                    styles
                        .definite_property("white-space")
                        .filter(|entry| matches!(entry.as_str(), Some("nowrap" | "pre")))
                })
                .or_else(|| {
                    styles
                        .definite_property("wrap")
                        .filter(|entry| literal_bool(Some(entry), false))
                });
            if let Some(entry) = truncation {
                let mut item = self.warning(
                    entry.span,
                    "W118_ALERT_TEXT_TRUNCATED",
                    "this alert or validation error restricts text to a clipped or ellipsized line",
                    "allow error text to wrap and grow without ellipsis or a single-line limit",
                );
                if entry.span != alert.span {
                    item.related_spans.push(self.related(
                        alert.span,
                        "Alert or validation error that contains this text",
                    ));
                }
                self.warn_once(item);
            }
        }
        if node.tag == "use"
            && let Some(target) = template_call(self.blueprint, node)
            && visited.insert(target.span)
        {
            self.alert_text(alert, target, index, visited);
        }
        for child in &node.children {
            if !matches!(child.tag.as_str(), "style" | "on") {
                self.alert_text(alert, child, index, visited);
            }
        }
    }

    pub(super) fn accordion_headings(
        &mut self,
        control: &'a BlueprintNode,
        index: &StyleIndex<'a>,
        tags: &[CustomTagSpec],
    ) {
        let root = index.for_node(control);
        let mut headings = AccordionHeadings {
            blueprint: self.blueprint,
            index,
            tags,
            triggers: Vec::new(),
            templates: HashSet::new(),
        };
        headings.visit(
            &control.children,
            heading_node(control, &root).then_some(control),
        );
        for (trigger, heading, has_other_control) in headings.triggers {
            let problem = if has_other_control {
                "shares its heading or trigger with another interactive control"
            } else if heading.is_none() {
                "has no heading"
            } else {
                continue;
            };
            self.warn_once(self.warning(
                trigger.span,
                "W122_ACCORDION_TRIGGER_WITHOUT_HEADING",
                format!("this accordion trigger {problem}"),
                "give the trigger its own heading and place other interactive controls outside it",
            ));
        }
    }

    pub(super) fn numeric_range(&mut self, node: &BlueprintNode, styles: &NodeStyles<'_, '_>) {
        let Some(role) = styles
            .definite_property("role")
            .filter(|role| matches!(role.as_str(), Some("slider" | "spinbutton")))
        else {
            return;
        };
        if not_rendered(node) {
            return;
        }
        let exposes_value = styles.could_supply("aria-valuenow", |entry| match entry.value {
            PropExpr::Literal(ref value) => {
                value.as_f64().is_some_and(f64::is_finite) || value.as_i64().is_some()
            }
            _ => true,
        });
        let missing = if exposes_value {
            "exposes a numeric value but has no adjustable actions"
        } else {
            "does not expose a numeric range and current value (`aria-valuenow`)"
        };
        self.warn(
            role.span,
            "W119_NUMERIC_ACTIONS_WITHOUT_RANGE",
            format!("custom `{}` {missing}", role.as_str().unwrap_or_default()),
            "use a slider or drag_number controller to project numeric values and adjustable actions",
        );
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum HandleSource<'a> {
    Uri(&'a AssetUri),
    Anonymous(usize, u32),
}

const RESIZE_HINT: &str =
    "give each projected handle a directional cursor that matches its resize axis";

#[derive(Debug, Default)]
pub(crate) struct ResizeCursors<'a> {
    handles: BTreeMap<(HandleSource<'a>, usize, usize), ResizeCursor>,
    blueprint_number: usize,
}

#[derive(Debug)]
struct ResizeCursor {
    cursor: Option<&'static str>,
    warning: Option<Diagnostic>,
}

impl<'a> ResizeCursors<'a> {
    pub(crate) fn begin_blueprint(&mut self) {
        self.blueprint_number += 1;
    }

    pub(super) fn observe(
        &mut self,
        lint: &mut SkinLint<'a>,
        handle: &BlueprintNode,
        styles: &NodeStyles<'_, '_>,
        orientation: Option<&str>,
        fix_axis: Option<&str>,
    ) {
        let span = handle.span;
        let source = lint
            .blueprint
            .source_snapshot(span.file_id)
            .and_then(|source| source.uri())
            .map_or(
                HandleSource::Anonymous(self.blueprint_number, span.file_id),
                HandleSource::Uri,
            );
        let cursor = match fix_axis {
            Some("horizontal") => Some("ew-resize"),
            Some("vertical") => Some("ns-resize"),
            _ => None,
        };
        let observed = self
            .handles
            .entry((source, span.start, span.len))
            .or_insert(ResizeCursor {
                cursor,
                warning: None,
            });
        if observed.cursor != cursor {
            observed.cursor = None;
        }

        let cursors: &[&str] = match orientation {
            Some("horizontal") => &["ew-resize", "col-resize"],
            Some("vertical") => &["ns-resize", "row-resize"],
            _ => &["ew-resize", "col-resize", "ns-resize", "row-resize"],
        };
        let fits_axis = |entry: &BlueprintEntry| match &entry.value {
            PropExpr::Literal(value) => value
                .as_str()
                .is_some_and(|cursor| cursors.contains(&cursor)),
            _ => true,
        };
        if observed.warning.is_some()
            || not_rendered(handle)
            || styles
                .definite_property("cursor")
                .map_or_else(|| styles.could_supply("cursor", fits_axis), fits_axis)
        {
            return;
        }
        let hint = match observed.cursor {
            Some("ew-resize") => {
                "set `cursor: \"ew-resize\"` or `\"col-resize\"` for horizontal resizing"
            }
            Some("ns-resize") => {
                "set `cursor: \"ns-resize\"` or `\"row-resize\"` for vertical resizing"
            }
            _ => RESIZE_HINT,
        };
        let mut issue = lint.warning(
            span,
            "W114_SPLITTER_MISSING_RESIZE_CURSOR",
            "this splitter handle lacks a resize cursor that matches its axis",
            hint,
        );
        if let Some(cursor) = observed.cursor
            && let Some(root) = lint.fixes.root(lint.blueprint, span)
            && let Some(edit) = lint_edits::resize_cursor(&root, span, cursor)
        {
            issue.fix = Some(format!("Set `cursor: \"{cursor}\"` on this handle"));
            lint_edits::set_edits(&mut issue, vec![edit]);
        }
        observed.warning = Some(issue);
    }

    pub(crate) fn diagnostics(self) -> Vec<Diagnostic> {
        self.handles
            .into_values()
            .filter_map(|observation| {
                let mut issue = observation.warning?;
                if observation.cursor.is_none() {
                    issue.fix = Some(RESIZE_HINT.into());
                    issue.edits.clear();
                    issue.applicability = None;
                }
                Some(issue)
            })
            .collect()
    }
}

fn hidden_control(node: &BlueprintNode, styles: &NodeStyles<'_, '_>) -> bool {
    not_rendered(node)
        || literal_bool(styles.definite_property("aria-hidden"), true)
        || text(styles.definite_property("display")) == Some("none")
        || matches!(node.tag.as_str(), "if" | "else-if") && literal_bool(node.arg(0), false)
}

fn heading_node(node: &BlueprintNode, styles: &NodeStyles<'_, '_>) -> bool {
    text(node.prop("part")) == Some("heading")
        || matches!(
            node.tag.as_str(),
            "heading" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
        )
        || styles.could_supply("role", |role| {
            role.as_str() == Some("heading") || !matches!(role.value, PropExpr::Literal(_))
        })
}

struct AccordionHeadings<'a, 'index> {
    blueprint: &'a UiBlueprint,
    index: &'index StyleIndex<'a>,
    tags: &'index [CustomTagSpec],
    triggers: Vec<(&'a BlueprintNode, Option<&'a BlueprintNode>, bool)>,
    templates: HashSet<SourceSpan>,
}

impl<'a> AccordionHeadings<'a, '_> {
    fn visit(&mut self, children: &'a [BlueprintNode], heading: Option<&'a BlueprintNode>) {
        for node in children {
            if self
                .tags
                .iter()
                .any(|spec| spec.tag == node.tag && !spec.parts().is_empty())
            {
                continue;
            }
            let local = self.index.for_node(node);
            if hidden_control(node, &local) {
                continue;
            }
            let heading = heading_node(node, &local).then_some(node).or(heading);
            if text(node.prop("part")) == Some("trigger") {
                let has_other = self.has_other_control(&node.children, node.span)
                    || heading.is_some_and(|heading| {
                        self.has_other_control(&heading.children, node.span)
                    });
                self.triggers.push((node, heading, has_other));
            }
            if let Some(template) = template_call(self.blueprint, node)
                && self.templates.insert(template.span)
            {
                self.visit(&template.children, heading);
                self.templates.remove(&template.span);
            }
            self.visit(&node.children, heading);
        }
    }

    fn has_other_control(&self, children: &[BlueprintNode], trigger: SourceSpan) -> bool {
        let mut trigger_arm: Option<usize> = None;
        let match_trigger_arm = children
            .iter()
            .enumerate()
            .filter(|(_, child)| child.tag == "match-arm")
            .find(|(_, arm)| descendants(&arm.children).any(|node| node.span == trigger))
            .map(|(idx, _)| idx);
        children.iter().enumerate().any(|(i, node)| {
            if node.tag == "match-arm" && match_trigger_arm.is_some_and(|arm| i != arm) {
                return false;
            }
            if node.tag == "if" {
                // Arms of one if/else chain cannot add controls to each other.
                trigger_arm = std::iter::once((i, node))
                    .chain(
                        children[i + 1..]
                            .iter()
                            .enumerate()
                            .take_while(|(_, child)| {
                                matches!(child.tag.as_str(), "else-if" | "else")
                            })
                            .map(|(offset, child)| (i + 1 + offset, child)),
                    )
                    .find(|(_, arm)| descendants(&arm.children).any(|node| node.span == trigger))
                    .map(|(idx, _)| idx);
            } else if !matches!(node.tag.as_str(), "else-if" | "else") {
                trigger_arm = None;
            }
            if matches!(node.tag.as_str(), "if" | "else-if" | "else")
                && trigger_arm.is_some_and(|arm| i != arm)
            {
                return false;
            }
            let styles = self.index.for_node(node);
            if hidden_control(node, &styles)
                || literal_bool(styles.definite_property("disabled"), true)
            {
                return false;
            }
            if node.span != trigger {
                let click = node
                    .children
                    .iter()
                    .any(|child| child.tag == "on" && text(child.arg(0)) == Some("click"));
                let focus_mode = text(styles.definite_property("focus-mode"));
                let focusable = focus_mode != Some("none")
                    && !literal_bool(styles.definite_property("focusable"), false);
                if click
                    || focusable
                        && (matches!(
                            node.tag.as_str(),
                            "button" | "text_input" | "text_area" | "text-input" | "text-area"
                        ) || text(node.prop("part")) == Some("trigger")
                            || self.tags.iter().any(|tag| {
                                tag.tag == node.tag && tag.control_metadata().focus_owner.is_some()
                            })
                            || matches!(focus_mode, Some("all" | "click"))
                            || literal_bool(styles.definite_property("focusable"), true))
                {
                    return true;
                }
            }
            self.has_other_control(&node.children, trigger)
        })
    }
}

pub(super) fn explicit_interaction(node: &BlueprintNode, styles: &NodeStyles<'_, '_>) -> bool {
    literal_bool(styles.definite_property("focusable"), true)
        || matches!(
            text(styles.definite_property("focus-mode")),
            Some("all" | "click")
        )
        || literal_bool(styles.definite_property("draggable"), true)
        || node.children.iter().any(|child| child.tag == "on")
}

pub(super) fn interactive_button(node: &BlueprintNode, styles: &NodeStyles<'_, '_>) -> bool {
    node.tag == "button"
        || text(styles.definite_property("role")) == Some("button")
        || (["trigger", "close", "clear"]
            .iter()
            .any(|name| has_part(node, name))
            && explicit_interaction(node, styles))
}

fn may_supply_name(entry: &BlueprintEntry) -> bool {
    match &entry.value {
        PropExpr::Literal(UiValue::Null) => false,
        PropExpr::Literal(UiValue::Str(value)) => !value.trim().is_empty(),
        _ => true,
    }
}

fn may_have_name(styles: &NodeStyles<'_, '_>) -> bool {
    ["aria-label", "labelled-by", "label", "value", "text"]
        .into_iter()
        .any(|name| styles.could_supply(name, may_supply_name))
}

fn icon_only<'a>(
    blueprint: &'a UiBlueprint,
    styles: &StyleIndex<'a>,
    children: &'a [BlueprintNode],
    hidden: bool,
    depth: usize,
) -> Option<bool> {
    if depth == 32 {
        return None;
    }
    let mut has_icon = false;
    for node in children {
        if literal_bool(node.prop("when"), false) || text(node.prop("display")) == Some("none") {
            continue;
        }
        let local = styles.for_node(node);
        let hidden = hidden || literal_bool(local.definite_property("aria-hidden"), true);
        has_icon |= match node.tag.as_str() {
            "icon" => true,
            "style" | "on" | "let" | "tokens" | "param" | "state" | "computed" | "event"
            | "@root" => false,
            "if" | "else-if" if literal_bool(node.arg(0), false) => false,
            "if" | "else-if" | "else" | "for" | "match" | "match-arm" => {
                icon_only(blueprint, styles, &node.children, hidden, depth + 1)?
            }
            "box" if !may_have_name(&local) => {
                icon_only(blueprint, styles, &node.children, hidden, depth + 1)?
            }
            "text" | "rich_text" | "rich-text" if !may_have_name(&local) => false,
            "use"
                if node
                    .children
                    .iter()
                    .all(|child| matches!(child.tag.as_str(), "style" | "on")) =>
            {
                let template = template_call(blueprint, node)?;
                icon_only(blueprint, styles, &template.children, hidden, depth + 1)?
            }
            _ if hidden => icon_only(blueprint, styles, &node.children, hidden, depth + 1)?,
            _ => return None,
        };
    }
    Some(has_icon)
}

pub(super) fn supplies_numeric_actions(tag: &str) -> bool {
    matches!(
        tag,
        "slider" | "number_field" | "drag_number" | "split_pane" | "scroll_bar"
    )
}
