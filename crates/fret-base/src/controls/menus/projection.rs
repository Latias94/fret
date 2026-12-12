use fret_core::semantics::HasPopup;

use crate::ControlProjector;

use super::*;

impl Menus {
    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let is_entry = self.checkable() || self.kind == ControlKind::MenuItem;
        let mut root = Projection {
            pseudo: control.projected_state(),
            ..Default::default()
        };
        let disabled = |tree: &UiTree, node| {
            tree.pseudo_state(node).contains(P::DISABLED)
                || tree.semantic_flags(node).contains(F::DISABLED)
        };
        let root_disabled = root.pseudo.contains(P::DISABLED) || disabled(tree, control.root);
        if self.popup() {
            root.pseudo.set(P::OPEN, self.open.presented);
        }
        let checked = if self.kind == ControlKind::MenuItemRadio && self.radio_group.is_some() {
            self.radio_selected
        } else {
            control.accepted == UiValue::Bool(true)
        };
        if is_entry {
            root.pseudo.set(P::CHECKED, checked);
            root.state = self
                .checkable()
                .then_some(if checked { "checked" } else { "unchecked" });
            if !root_disabled && control.writable() {
                root.semantics.actions = A::ACTIVATE;
            }
            root.semantics.focus_when_disabled = true;
            activation(
                tree,
                control.root,
                if self.focus_order.contains(&control.root) {
                    FocusMode::All
                } else {
                    FocusMode::Click
                },
                MENU_KEYS,
            );
        } else if self.kind == ControlKind::MenuBar {
            root.semantics.orientation = Some(Orientation::Horizontal);
        } else if self.kind == ControlKind::ContextMenu && control.part(TRIGGER).is_none() {
            root.semantics
                .actions
                .set(A::SHOW_CONTEXT_MENU, control.writable() && !control.secret);
        } else if self.kind == ControlKind::RadialMenu {
            root.semantics.active_descendant = self.radial_target(
                tree,
                control,
                tree.interaction_root(control.root),
                SeatId::PRIMARY,
            );
            if control.writable() && !root_disabled {
                root.semantics.actions = A::ACTIVATE;
            }
            activation(tree, control.root, FocusMode::All, BAR_KEYS);
        }
        projector.project(tree, control.spec, control.root, None, root);
        if let Some(indicator) = control.part(INDICATOR) {
            let mut projection = Projection {
                state: Some(if checked { "checked" } else { "unchecked" }),
                ..Default::default()
            };
            projection.pseudo.set(P::CHECKED, checked);
            projector.project(tree, control.spec, indicator, Some(INDICATOR), projection);
        }
        if let Some(wrapper) = control.part(TRIGGER) {
            let entry = Projection {
                state: Some(if self.open.presented {
                    "open"
                } else {
                    "closed"
                }),
                ..Default::default()
            };
            if self.trigger.is_some_and(|trigger| trigger.node != wrapper) {
                tree.set_control_activation(wrapper, false);
                tree.set_control_keys(wrapper, ControlKeys::empty());
                tree.set_control_focus_mode(wrapper, Some(FocusMode::None));
                let rules = [project(Some(TRIGGER), R::Box, P::INVALID, OPEN_STATE)];
                projector.project_rules(tree, wrapper, &rules, Some(TRIGGER), entry);
            } else {
                self.project_trigger(projector, tree, control, wrapper, entry, disabled);
            }
        }
        if let Some(content) = control.part(CONTENT) {
            let mut panel = Projection {
                state: Some(if self.open.presented {
                    "open"
                } else {
                    "closed"
                }),
                ..Default::default()
            };
            if tree.authored_semantics(content).is_none_or(|authored| {
                authored.label.as_deref().is_none_or(str::is_empty)
                    && authored.labelled_by_targets().next().is_none()
            }) {
                panel.semantics.labelled_by = self.trigger.map(|target| target.node);
            }
            if self.open.presented && self.opening.as_ref().is_some_and(|opening| opening.instant) {
                panel.attr("data-instant", "group");
            }
            projector.project(tree, control.spec, content, Some(CONTENT), panel);
        }
    }

    fn project_trigger(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
        trigger: NodeId,
        mut entry: Projection,
        disabled: impl Fn(&UiTree, NodeId) -> bool,
    ) {
        entry.pseudo.set(P::OPEN, self.open.presented);
        entry.semantics.controls.extend(control.part(CONTENT));
        entry.semantics.has_popup = Some(HasPopup::Menu);
        if self.kind == ControlKind::ContextMenu {
            let role = tree
                .authored_semantics(trigger)
                .map_or(R::Auto, |node| node.role);
            entry.semantics.actions.set(
                A::SHOW_CONTEXT_MENU,
                control.writable() && !control.secret && !disabled(tree, trigger),
            );
            if control
                .parts
                .iter()
                .any(|part| part.node == trigger && part.owner.part == TRIGGER)
                && !tree.has_control_semantic_action(trigger, A::ACTIVATE)
            {
                let authored_focus = self.context_authored_focus
                    || tree.style(trigger).is_some_and(|style| {
                        style.focus_mode != FocusMode::None || style.tab_index.is_some()
                    });
                let has_focusable_child = has_focusable_descendant(tree, trigger);
                tree.set_control_focus_mode(
                    trigger,
                    (!authored_focus && !has_focusable_child).then_some(FocusMode::All),
                );
            }
            let rules = [project(
                Some(TRIGGER),
                role,
                P::OPEN.union(P::INVALID),
                OPEN_STATE,
            )];
            projector.project_rules(tree, trigger, &rules, Some(TRIGGER), entry);
        } else {
            if control.writable() && !control.secret && !disabled(tree, trigger) {
                entry.semantics.actions = A::ACTIVATE;
            }
            entry.semantics.focus_when_disabled = self.composite_trigger;
            self.configure_trigger_activation(tree, trigger);
            let spec = if self.composite_trigger {
                &COMPOSITE_TRIGGER
            } else {
                control.spec
            };
            projector.project(tree, spec, trigger, Some(TRIGGER), entry);
        }
    }

    fn configure_trigger_activation(&self, tree: &mut UiTree, trigger: NodeId) {
        let focus = if self.composite_trigger && !self.focus_order.contains(&trigger) {
            FocusMode::Click
        } else {
            FocusMode::All
        };
        activation(tree, trigger, focus, BAR_KEYS | Typeahead::KEYS);
    }
}

impl BaseRuntime {
    pub(in crate::runtime) fn project_wrapped_menu_trigger(&self, tree: &mut UiTree, node: NodeId) {
        let Some(id) = self.wrapped_menu_trigger_owner(tree, node) else {
            return;
        };
        let control = &self.controls[id];
        let Behavior::Menus(menu) = &control.behavior else {
            return;
        };
        let mut semantics = tree.control_semantics(node).cloned().unwrap_or_default();
        semantics.role = if menu.composite_trigger {
            R::MenuItem
        } else {
            R::Button
        };
        semantics.actions.set(
            A::ACTIVATE,
            control.writable() && !control.secret && self.menu_trigger_enabled(tree, id, node),
        );
        semantics.aria_disabled = self.menu_trigger_loading(node);
        semantics.focus_when_disabled = menu.composite_trigger;
        semantics.has_popup = Some(HasPopup::Menu);
        semantics.controls.clear();
        semantics.controls.extend(control.part(CONTENT));
        semantics.owned.insert(P::OPEN);
        semantics.state.set(P::OPEN, menu.open.presented);
        tree.set_control_semantics(node, Some(semantics));
        menu.configure_trigger_activation(tree, node);
    }
}

fn has_focusable_descendant(tree: &UiTree, root: NodeId) -> bool {
    let mut stack: Vec<NodeId> = tree.children(root).to_vec();
    while let Some(node) = stack.pop() {
        if tree.focus_mode(node) != FocusMode::None
            || tree
                .style(node)
                .is_some_and(|style| style.tab_index.is_some())
        {
            return true;
        }
        stack.extend_from_slice(tree.children(node));
    }
    false
}
