use fret_core::{
    FocusMode, behaviors::LogicalFocusRow, input::FocusOnPointer, semantics::HasPopup,
};

use crate::{
    ControlProjector,
    projector::{Projection, activatable, activation},
};

use super::*;

impl Collection {
    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let owner = self.editor_owner(control);
        if !self.exiting {
            for &row in &self.rows {
                if !self.external || self.live_row(tree, row) {
                    self.project_row(projector, tree, control, owner, row);
                }
            }
        }
        self.project_owner(projector, tree, control);
        if self.exiting {
            return;
        }
        if self.editable() {
            if let Some(content) = self.content {
                tree.set_focus_on_pointer(content, FocusOnPointer::KeepPrior);
            }
            for node in [self.parts.input, self.parts.close].into_iter().flatten() {
                tree.set_focus_on_pointer(node, FocusOnPointer::Local);
            }
        }
        if let Some(empty) = self.parts.empty {
            tree.set_control_hidden(empty, self.loading || self.len() != 0);
        }
        if let Some(loading) = control.part(LOADING) {
            tree.set_control_hidden(loading, !self.loading);
        }
        for part in control
            .parts
            .iter()
            .filter(|part| matches!(part.owner.part, GROUP | CONTENT | RESULTS | CHIP_REMOVE))
        {
            let mut projection = Projection::default();
            match part.owner.part {
                GROUP | CONTENT | RESULTS => {
                    projection.semantics.multiselectable =
                        part.owner.part == CONTENT && self.multiple;
                    self.project_status(tree, &mut projection);
                    if part.owner.part == GROUP {
                        projection.semantics.labelled_by = control.parts.iter().find_map(|label| {
                            (label.owner.part == GROUP_LABEL
                                && successors(tree.parent(label.node), |&node| tree.parent(node))
                                    .find(|&node| {
                                        control.parts.iter().any(|binding| {
                                            binding.node == node && binding.owner.part == GROUP
                                        })
                                    })
                                    == Some(part.node))
                            .then_some(label.node)
                        });
                    }
                }
                CHIP_REMOVE => {
                    let enabled = self.multi_combobox()
                        && self.selection_writable(tree, control)
                        && self
                            .chip_removals
                            .get(&part.node)
                            .is_some_and(|key| self.selection.contains(key))
                        && !tree
                            .pseudo_state(part.node)
                            .intersects(P::DISABLED | P::READ_ONLY);
                    activation(
                        tree,
                        part.node,
                        if enabled {
                            FocusMode::All
                        } else {
                            FocusMode::None
                        },
                        ControlKeys::empty(),
                    );
                    tree.set_focus_on_pointer(part.node, FocusOnPointer::KeepPrior);
                    projection.semantics.actions = activatable(enabled);
                }
                _ => continue,
            }
            projector.project(
                tree,
                control.spec,
                part.node,
                Some(part.owner.part),
                projection,
            );
        }
        if let Some(label) = self.parts.value_label {
            let resolved = self.value_label(&control.accepted);
            let fallback = resolved
                .is_empty()
                .then(|| {
                    tree.authored_semantics(label)
                        .and_then(|semantics| semantics.placeholder.as_deref())
                        .or_else(|| {
                            self.parts
                                .trigger
                                .and_then(|trigger| tree.authored_semantics(trigger))
                                .and_then(|semantics| semantics.placeholder.as_deref())
                        })
                        .map(SmolStr::new)
                })
                .flatten();
            let placeholder = fallback.is_some();
            set_text(tree, label, fallback.as_deref().unwrap_or(&resolved));
            let mut projection = Projection::default();
            if placeholder {
                projection.attr("data-placeholder", "true");
            }
            projector.project(tree, control.spec, label, Some(VALUE_LABEL), projection);
        }
        if let Some(close) = self.parts.close {
            activation(tree, close, FocusMode::All, ControlKeys::empty());
        }
    }

    fn project_status(&self, tree: &UiTree, projection: &mut Projection) {
        projection.pseudo.set(P::OPEN, self.open.presented);
        projection.state = Some(if self.open.presented {
            "open"
        } else if self.popup() {
            "closed"
        } else {
            "idle"
        });
        projection.attr(
            "data-open",
            if self.open.presented { "true" } else { "false" },
        );
        projection.attr(
            "data-empty",
            if !self.loading && self.len() == 0 {
                "true"
            } else {
                "false"
            },
        );
        if self.loading {
            projection.attr("data-loading", "true");
            let mut properties = fret_core::semantics::SemanticsProperties::default();
            properties.busy = Some(true);
            projection.semantics.properties = Some(Arc::new(properties));
        }
        if self.composing(tree) {
            projection.attr("data-composing", "true");
        }
        projection.attr("data-count", self.len().to_string());
        projection.attr("data-query", self.filter_query.clone());
    }

    pub(in crate::runtime) fn project_owner(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let open = self.open.presented;
        let mut root = Projection {
            pseudo: control.projected_state(),
            ..Default::default()
        };
        self.project_status(tree, &mut root);
        root.pseudo
            .set(P::READ_ONLY, !self.editable() && !control.writable());
        if let Some(value) = control.accepted.as_str() {
            root.attr("data-value", value);
        }
        let active = if self.popup() && !open {
            None
        } else if self
            .focus
            .cursors()
            .any(|(seat, _)| seat != SeatId::PRIMARY)
        {
            self.cursor_index(tree, &control.accepted, SeatId::PRIMARY)
                .and_then(|index| self.eligible_bound_node(tree, index))
        } else {
            self.active_node(tree)
        };
        if self.external
            && let Some(owner) = self.editor_owner(control)
        {
            let row = |index: usize| LogicalFocusRow {
                key: self.items[index].key.focus_key(),
                index,
                parent: None,
            };
            let default = self
                .selected_index(tree, &control.accepted)
                .or_else(|| self.initial_active(tree))
                .map(row);
            let cursors: SmallVec<[_; 4]> = self
                .focus
                .cursors()
                .filter_map(|(seat, key)| Some((seat, row(self.focus_index(tree, key)?))))
                .collect();
            tree.set_logical_focus_cursors(owner, default, cursors);
        }
        if !self.popup() {
            activation(tree, control.root, FocusMode::All, self.keys());
            root.semantics.active_descendant = active;
            root.semantics.multiselectable = self.multiple;
            root.semantics.actions = activatable(control.writable() && active.is_some());
        }
        projector.project(tree, control.spec, control.root, None, root);

        let frozen_input = self.parts.input.filter(|&input| {
            self.exiting
                && self
                    .content
                    .is_some_and(|content| within(tree, input, content))
        });
        if let Some(input) = frozen_input {
            set_text(tree, input, &self.inline_input_value);
            self.project_opener(projector, tree, control, input, INPUT, None);
        }
        if let Some(input) = self
            .parts
            .input
            .filter(|&input| Some(input) != frozen_input)
        {
            if !matches!(tree.kind(input), Some(NodeKind::Text(_))) {
                set_text(tree, input, "");
            }
            let config = tree
                .text_edit(input)
                .and_then(|edit| edit.config())
                .unwrap_or_default();
            tree.set_text_input(
                input,
                Some(config.with(|config| {
                    config.multiline = false;
                    config.clear_on_escape = false;
                })),
            );
            if !self.palette() {
                tree.set_write_bindings(input, &[]);
            }
            activation(tree, input, FocusMode::All, self.keys());
            if tree.marked_range_utf16(input).is_none() {
                set_text(tree, input, self.inline_input_value.as_str());
            }
            self.project_opener(projector, tree, control, input, INPUT, active);
            if tree.focused() == Some(input) && !tree.is_text_editing(input) {
                tree.set_text_editing(input, true);
            }
        }
        if let Some(trigger) = self.parts.trigger {
            activation(tree, trigger, FocusMode::All, self.navigation_keys());
            self.project_opener(
                projector,
                tree,
                control,
                trigger,
                TRIGGER,
                (!self.editable()).then_some(active).flatten(),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn project_opener(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
        node: NodeId,
        part: PartId,
        active: Option<NodeId>,
    ) {
        let mut projection = Projection {
            pseudo: control.projected_state(),
            ..Default::default()
        };
        self.project_status(tree, &mut projection);
        projection.pseudo.set(
            P::READ_ONLY,
            part != INPUT && !self.palette() && !control.writable(),
        );
        let results = (self.palette() && part == INPUT)
            .then_some(self.parts.results)
            .flatten();
        projection.semantics.has_popup = Some(if self.palette() && part != INPUT {
            HasPopup::Dialog
        } else {
            HasPopup::ListBox
        });
        projection
            .semantics
            .controls
            .extend(results.or(self.content));
        if !self.palette() || part == INPUT {
            projection.semantics.active_descendant = active;
        }
        let mut actions = activatable(part == TRIGGER);
        if self.popup() && (part == TRIGGER || self.parts.trigger.is_none() && !self.palette()) {
            actions.set(
                fret_core::semantics::SemanticsActions::EXPAND,
                !self.open.presented,
            );
            actions.set(
                fret_core::semantics::SemanticsActions::COLLAPSE,
                self.open.presented,
            );
        }
        projection.semantics.actions = actions;
        if self.kind == ControlKind::Select && part == TRIGGER {
            projection.semantics.properties_mut().valuetext =
                Some(self.value_label(&control.accepted));
        }
        if let Some(value) = control.accepted.as_str() {
            projection.attr("data-value", value);
        }
        if let Some(feedback) = &self.field_feedback {
            feedback.apply(node, &mut projection);
        }
        projector.project(tree, control.spec, node, Some(part), projection);
    }

    pub(super) fn project_row(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
        owner: Option<NodeId>,
        row: Row,
    ) {
        let index = self.row_index(row);
        let command = self
            .registered_palette()
            .then(|| self.results.get(index))
            .flatten();
        let option = (!self.registered_palette())
            .then(|| self.items.get(index))
            .flatten();
        let position = self.position(index);
        let visible = position.is_some() && (command.is_some() || option.is_some());
        tree.set_control_hidden(row.node, !visible);
        activation(tree, row.node, FocusMode::None, ControlKeys::empty());
        tree.set_control_pointer_focus(row.node, owner);
        let highlighted = (!self.popup() || self.open.presented) && self.active == Some(index);
        let eligibility = self.eligibility(tree, index);
        let enabled = eligibility.is_selectable();
        let selected = if self.palette() {
            enabled && highlighted
        } else {
            (enabled || self.multi_combobox())
                && option.is_some_and(|item| self.selection.contains(&item.key))
        };
        let mut projection = Projection {
            active: highlighted,
            state: Some(if selected { "selected" } else { "idle" }),
            ..Default::default()
        };
        projection.pseudo.set(P::SELECTED, selected);
        projection.attr("data-selected", if selected { "true" } else { "false" });
        if let Some(position) = position {
            let edge = match (position == 0, position + 1 == self.len()) {
                (true, true) => "only",
                (true, false) => "first",
                (false, true) => "last",
                _ => "middle",
            };
            projection.attr("data-member-edge", edge);
        }
        projection.semantics.actions = activatable(
            visible
                && enabled
                && (self.palette() || self.selection_writable(tree, control))
                && !(self.multi_combobox() && tree.pseudo_state(row.node).contains(P::READ_ONLY)),
        );
        projection.semantics.position_in_set = position.map(|index| index + 1);
        projection.semantics.size_of_set = visible.then(|| self.len());
        projection.semantics.aria_disabled = visible && !enabled;
        if visible && !enabled {
            projection.attr("data-disabled", "true");
        }
        if let Some(item) = option {
            projection.semantics.label = Some(item.label.clone());
            projection.attr("data-key", key_text(&item.value));
            projection.attr("data-label", item.label.clone());
        }
        if let Some(result) = command {
            Self::project_command_row(tree, row, result, &mut projection);
        }
        if self.registered_palette() {
            for (part, node) in [(OPTION_LABEL, row.label), (SHORTCUT, row.shortcut)] {
                let Some(node) = node else { continue };
                let mut ink = Projection::default();
                if visible && !enabled {
                    ink.attr("data-disabled", "true");
                }
                projector.project(tree, control.spec, node, Some(part), ink);
            }
        }
        projector.project(tree, control.spec, row.node, Some(OPTION), projection);
    }

    fn project_command_row(
        tree: &mut UiTree,
        row: Row,
        result: &CommandMatch,
        projection: &mut Projection,
    ) {
        projection.semantics.label = Some(result.label.clone());
        projection.attr("data-label", result.label.clone());
        projection.attr("data-key", result.action.0.to_string());
        if let Some(shortcut) = &result.shortcut {
            projection.attr("data-shortcut", shortcut.clone());
        }
        if let Some(node) = row
            .label
            .or_else(|| matches!(tree.kind(row.node), Some(NodeKind::Text(_))).then_some(row.node))
        {
            set_text(tree, node, &result.label);
        }
        if let Some(node) = row.shortcut {
            set_text(tree, node, result.shortcut.as_deref().unwrap_or_default());
        }
        let reason = match &result.availability {
            CommandAvailability::Disabled { reason } => reason.as_ref(),
            _ => None,
        };
        if let Some(reason) = reason {
            projection.semantics.description = Some(reason.clone());
            projection.attr("data-disabled-reason", reason.clone());
        }
        if let Some(node) = row.reason {
            set_text(tree, node, reason.map_or("", SmolStr::as_str));
        }
        if !result.matched.grapheme_ranges.is_empty() {
            projection.attr(
                "data-match-graphemes",
                match_ranges(&result.matched.grapheme_ranges),
            );
        }
    }

    pub(super) fn value_label(&self, value: &UiValue) -> SmolStr {
        if let Some(text) = &self.free_text
            && value.as_str() == Some(text.as_str())
        {
            return text.clone();
        }
        let mut labels = row_keys(value)
            .filter_map(|key| self.indices.get(&key))
            .map(|&index| &self.items[index].label);
        if self.multiple {
            labels
                .map(SmolStr::as_str)
                .collect::<Vec<_>>()
                .join(", ")
                .into()
        } else {
            labels.next().cloned().unwrap_or_default()
        }
    }
}

fn match_ranges(ranges: &[Range<usize>]) -> String {
    use std::fmt::Write;
    let mut text = String::new();
    for range in ranges {
        if !text.is_empty() {
            text.push(',');
        }
        let _ = write!(text, "{}:{}", range.start, range.end);
    }
    text
}

fn set_text(tree: &mut UiTree, node: NodeId, text: &str) {
    if !matches!(tree.kind(node), Some(NodeKind::Text(current)) if current == text) {
        let _ = tree.node_mut(node).and_then(|mut node| node.set_text(text));
    }
}
