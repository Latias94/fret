use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{self, Write},
    iter::successors,
};

use fret_a11y::{
    Accessibility, GraftTarget,
    accesskit::{Action, Node, NodeId as AccessId, Toggled, TreeUpdate},
};
use fret_base::{ControlId, ControlKind};
use fret_core::{
    FocusMode, InputEvent, KeyCode, NodeId, PointerButton, PointerId, PseudoState, UiAction,
    behaviors::Interaction,
    paint::PaintCache,
    semantics::{SemanticsActions, SemanticsFlags, SemanticsRole},
};
use fret_data::{BlueprintError, WriterAuthority};
use fret_render::{Color, DrawList, Rect};
use fret_tooling::oracle::{self, FocusBaseline};
use serde::Serialize;

use super::{Phase, PreviewReport, Status, inspect::NodeLocation, probe::PreviewProbe};

#[derive(Debug, Default, Serialize)]
pub(super) struct Report {
    keyboard_targets: usize,
    keyboard_activations: usize,
    pointer_targets: usize,
    pointer_activations: usize,
    disabled_targets: usize,
    accesskit_updates: usize,
}

impl Report {
    pub(super) fn write_text(&self, out: &mut impl Write) -> io::Result<()> {
        writeln!(
            out,
            "keyboard {} targets, {} state changes",
            self.keyboard_targets, self.keyboard_activations
        )?;
        writeln!(
            out,
            "pointer {} targets, {} state changes, {} disabled targets",
            self.pointer_targets, self.pointer_activations, self.disabled_targets
        )?;
        writeln!(out, "AccessKit {} updates", self.accesskit_updates)
    }
}

pub(super) fn inspect(
    report: &mut PreviewReport,
    probe: &mut PreviewProbe<'_>,
    locations: &HashMap<NodeId, NodeLocation>,
    bridge: Accessibility,
    target: GraftTarget,
    updates: Vec<TreeUpdate>,
) {
    report.phases.interaction = Some(Status::Passed);
    let mut smoke = Smoke {
        report,
        probe,
        locations,
        bridge,
        target,
        access: AccessTree::default(),
        counts: Report::default(),
    };
    smoke.project(updates);
    if let Err(error) = smoke.keyboard().and_then(|()| smoke.pointer()) {
        smoke.report.blueprint_error(
            Phase::Interaction,
            &error,
            smoke.probe.mounted.module().custom_tags(),
        );
    }
    report.interaction = Some(smoke.counts);
}

struct Smoke<'a, 'mount> {
    report: &'a mut PreviewReport,
    probe: &'a mut PreviewProbe<'mount>,
    locations: &'a HashMap<NodeId, NodeLocation>,
    bridge: Accessibility,
    target: GraftTarget,
    access: AccessTree,
    counts: Report,
}

impl Smoke<'_, '_> {
    fn keyboard(&mut self) -> Result<(), BlueprintError> {
        let baseline = FocusBaseline::capture_with_dpi(
            self.probe.runtime.tree,
            self.probe.runtime.tree.node_ids(),
            self.report.fixture.scale,
        );
        let root = self.probe.input.root;
        let route_expected = self.probe.runtime.tree.node_ids().any(|node| {
            self.probe.runtime.tree.focus_mode(node) == FocusMode::All
                && self
                    .probe
                    .runtime
                    .tree
                    .can_interact_in(root, node, Interaction::Focus)
        });
        let mut visited = HashSet::new();
        let mut paint = PaintCache::new();
        paint.enable_damage_tracking();
        let mut draw = DrawList::new();
        for _ in 0..=self.locations.len() {
            self.probe.key(KeyCode::Tab)?;
            self.settle()?;
            let tree = &self.probe.runtime.tree;
            let Some(node) = tree.focused() else { break };
            if !tree.can_interact_in(root, node, Interaction::Focus) || !tree.focus_visible() {
                self.fail(
                    "keyboard_focus",
                    "Tab did not settle on an eligible focus-visible target",
                    node,
                );
                break;
            }
            if !visited.insert(node) {
                break;
            }
            self.counts.keyboard_targets += 1;
            self.probe.extract_public(&mut paint, &mut draw);
            if let Some(finding) = oracle::inspect_focus(
                self.probe.runtime.tree,
                root,
                self.viewport(),
                &baseline,
                &paint,
                Color::TRANSPARENT,
            ) {
                self.report.record_oracle(finding);
            }
            if let Some(activation) = self.local_toggle(node) {
                self.probe.key(KeyCode::Space)?;
                self.settle()?;
                self.counts.keyboard_activations +=
                    usize::from(self.verify_toggle(node, activation, "Space"));
            }
        }
        if route_expected && visited.is_empty() {
            self.report.fail(
                Phase::Interaction,
                "keyboard_focus",
                "Tab did not reach a focusable target",
                None,
            );
        }
        Ok(())
    }

    fn pointer(&mut self) -> Result<(), BlueprintError> {
        let root = self.probe.input.root;
        let targets: Vec<_> = self
            .probe
            .runtime
            .tree
            .node_ids()
            .filter(|&node| {
                let tree = &self.probe.runtime.tree;
                matches!(tree.focus_mode(node), FocusMode::All | FocusMode::Click)
                    || tree.semantic_node(node).is_some_and(|node| {
                        node.actions.contains(SemanticsActions::ACTIVATE)
                            || matches!(
                                node.role,
                                SemanticsRole::Button
                                    | SemanticsRole::CheckBox
                                    | SemanticsRole::Switch
                                    | SemanticsRole::RadioButton
                            )
                    })
            })
            .collect();
        let id = PointerId::Mouse;
        for node in targets {
            let tree = &self.probe.runtime.tree;
            if !self.probe.mounted.is_live_node(node) || !tree.eligibility(node).is_painted() {
                continue;
            }
            let Some(bounds) = tree
                .visual_bounds(node)
                .and_then(|bounds| bounds.intersection(self.viewport()))
            else {
                continue;
            };
            let point = [
                bounds.x + 0.5 * bounds.width,
                bounds.y + 0.5 * bounds.height,
            ];
            let disabled = tree.pseudo_state(node).contains(PseudoState::DISABLED);
            let hit = if disabled {
                tree.inspect_hit_test(root, point)
            } else {
                tree.hit_test(root, point)
            };
            if !hit.is_some_and(|hit| {
                successors(Some(hit), |&node| tree.parent(node)).any(|hit| hit == node)
            }) {
                self.report.limit(
                    &[Phase::Interaction],
                    "pointer_target",
                    "target center is outside hittable geometry",
                    self.locations.get(&node).cloned(),
                );
                continue;
            }
            let activation = self.local_toggle(node);
            self.probe.dispatch(InputEvent::PointerMove {
                id,
                point: [point[0] - 8.0, point[1]],
                delta: [0.0; 2],
            });
            self.probe.dispatch(InputEvent::PointerMove {
                id,
                point,
                delta: [8.0, 0.0],
            });
            self.settle()?;
            let tree = &self.probe.runtime.tree;
            if tree.pointer_hovers(id, node) == disabled
                || tree.pseudo_state(node).contains(PseudoState::HOVERED) == disabled
            {
                self.fail(
                    "pointer_hover",
                    "pointer movement produced the wrong hover state",
                    node,
                );
            }
            let button = PointerButton::Primary;
            let before_focus = self.probe.runtime.tree.focused();
            let _ = self
                .probe
                .runtime
                .store
                .drain_actions(self.probe.runtime.tree);
            self.probe
                .dispatch(InputEvent::PointerDown { id, point, button });
            if disabled
                && self
                    .probe
                    .runtime
                    .tree
                    .pseudo_state(node)
                    .contains(PseudoState::ACTIVE)
            {
                self.fail(
                    "disabled_press",
                    "pointer down activated a disabled target",
                    node,
                );
            }
            self.probe
                .dispatch(InputEvent::PointerUp { id, point, button });
            self.probe.dispatch(InputEvent::PointerLeave { id });
            self.settle()?;
            let tree = &self.probe.runtime.tree;
            if tree.pointer_hovers(id, node) || tree.pointer_capture(id).is_some() {
                self.fail(
                    "pointer_cleanup",
                    "pointer release and leave left hover or capture active",
                    node,
                );
            }
            if disabled {
                self.verify_disabled(node, before_focus);
            } else {
                self.counts.pointer_targets += 1;
                if let Some(activation) = activation {
                    self.counts.pointer_activations +=
                        usize::from(self.verify_toggle(node, activation, "pointer tap"));
                }
            }
        }
        Ok(())
    }

    fn verify_disabled(&mut self, node: NodeId, before_focus: Option<NodeId>) {
        self.counts.disabled_targets += 1;
        let owner = self
            .control(node)
            .and_then(|id| self.probe.base.state(id))
            .map(|state| state.node());
        let tree = &mut *self.probe.runtime.tree;
        let after_focus = tree.focused();
        let actions = self.probe.runtime.store.drain_actions(tree);
        if (after_focus == Some(node) && before_focus != after_focus)
            || actions.iter().any(|action| match action {
                UiAction::Trigger { source, .. } | UiAction::SetPath { source, .. } => {
                    *source == node || Some(*source) == owner
                }
                _ => false,
            })
        {
            self.fail(
                "disabled_press",
                "a disabled target accepted pointer focus or emitted an action",
                node,
            );
        }
    }

    fn control(&self, node: NodeId) -> Option<ControlId> {
        self.probe
            .base
            .part_owner(node)
            .map(|owner| owner.control)
            .or_else(|| self.probe.base.control(node))
    }

    fn local_toggle(&self, node: NodeId) -> Option<(ControlId, bool)> {
        let tree = &*self.probe.runtime.tree;
        let id = self.control(node)?;
        let state = self.probe.base.state(id)?;
        let owner = state
            .spec()
            .focus_owner
            .and_then(|part| state.part(part))
            .unwrap_or(state.node());
        if node != owner
            || !matches!(
                state.spec().kind,
                ControlKind::Toggle | ControlKind::Switch | ControlKind::Checkbox
            )
            || !tree.can_interact_in(self.probe.input.root, node, Interaction::Activate)
        {
            return None;
        }
        let authority = self.probe.base.resolve_writer_authority(
            tree,
            self.probe.runtime.store,
            tree.occupant_id(state.node())?,
        );
        matches!(
            authority,
            WriterAuthority::LocalSlot | WriterAuthority::MountedLocalPath(_)
        )
        .then(|| (id, !state.accepted_value().as_bool().unwrap_or(false)))
    }

    fn verify_toggle(
        &mut self,
        node: NodeId,
        (id, expected): (ControlId, bool),
        input: &str,
    ) -> bool {
        if self
            .probe
            .base
            .state(id)
            .and_then(|state| state.accepted_value().as_bool())
            != Some(expected)
        {
            self.fail(
                "toggle_value",
                format!("{input} did not update the local value port"),
                node,
            );
            return false;
        }
        let tree = &*self.probe.runtime.tree;
        let toggled = if expected {
            Toggled::True
        } else {
            Toggled::False
        };
        if self
            .access
            .nodes
            .get(&AccessId(tree.semantics_id(node)))
            .and_then(Node::toggled)
            != Some(toggled)
        {
            self.report.fail(
                Phase::Semantics,
                "accesskit_toggle",
                format!("{input} changed the value without updating the accessible toggle state"),
                self.locations.get(&node).cloned(),
            );
        }
        true
    }

    fn settle(&mut self) -> Result<(), BlueprintError> {
        let settled = self.probe.settle(self.report.fixture.frames)?;
        if settled.wake.verdict != oracle::OracleVerdict::Pass {
            self.report.record_oracle(settled.wake);
        }
        let updates = self.bridge.update(
            self.probe.runtime.tree,
            self.probe.input.root,
            self.probe.runtime.text,
            self.target,
        );
        self.project(updates);
        Ok(())
    }

    fn project(&mut self, updates: Vec<TreeUpdate>) {
        self.counts.accesskit_updates += updates.len();
        if let Err(message) = self.access.apply(updates) {
            self.report
                .fail(Phase::Semantics, "accesskit_update", message, None);
            return;
        }
        let tree = &self.probe.runtime.tree;
        if let Some(node) = tree.focused()
            && !tree
                .semantic_flags(node)
                .intersects(SemanticsFlags::HIDDEN | SemanticsFlags::DEBUG_OVERLAY)
            && self.access.focus != Some(AccessId(tree.semantics_id(node)))
        {
            self.report.fail(
                Phase::Semantics,
                "accesskit_focus",
                "the projected focus did not follow runtime focus",
                self.locations.get(&node).cloned(),
            );
        }
        for (&id, node) in &self.access.nodes {
            let retained = tree.node_for_semantics_id(id.0);
            let expected = retained
                .is_some_and(|node| tree.semantic_flags(node).contains(SemanticsFlags::DISABLED));
            let mutable = [
                Action::Click,
                Action::SetValue,
                Action::Increment,
                Action::Decrement,
                Action::ReplaceSelectedText,
            ]
            .into_iter()
            .any(|action| node.supports_action(action));
            if expected && !node.is_disabled() || node.is_disabled() && mutable {
                self.report.fail(Phase::Semantics, "accesskit_disabled", "AccessKit must publish disabled state without activation or value-changing actions", retained.and_then(|node| self.locations.get(&node)).cloned());
            }
        }
    }

    fn fail(&mut self, kind: &'static str, message: impl Into<String>, node: NodeId) {
        self.report.fail(
            Phase::Interaction,
            kind,
            message,
            self.locations.get(&node).cloned(),
        );
    }

    fn viewport(&self) -> Rect {
        let [width, height] = self.probe.input.viewport.size;
        Rect::new(0.0, 0.0, width, height)
    }
}

#[derive(Default)]
struct AccessTree {
    root: Option<AccessId>,
    focus: Option<AccessId>,
    nodes: BTreeMap<AccessId, Node>,
}

impl AccessTree {
    fn apply(&mut self, updates: Vec<TreeUpdate>) -> Result<(), &'static str> {
        for update in updates {
            if let Some(tree) = update.tree {
                self.root = Some(tree.root);
            }
            let root = self
                .root
                .ok_or("the update has no initial AccessKit root")?;
            let mut published = HashSet::new();
            for (id, node) in update.nodes {
                if !published.insert(id) {
                    return Err("an update publishes a duplicate AccessKit node ID");
                }
                self.nodes.insert(id, node);
            }
            let mut reached = HashSet::new();
            let mut pending = vec![root];
            while let Some(id) = pending.pop() {
                if !reached.insert(id) {
                    return Err("an AccessKit node has multiple parents or forms a cycle");
                }
                let node = self
                    .nodes
                    .get(&id)
                    .ok_or("an update references an unpublished AccessKit child")?;
                pending.extend(node.children());
            }
            if !reached.contains(&update.focus) || !published.is_subset(&reached) {
                return Err("an AccessKit update publishes disconnected nodes or focus");
            }
            self.nodes.retain(|id, _| reached.contains(id));
            self.focus = Some(update.focus);
        }
        Ok(())
    }
}
