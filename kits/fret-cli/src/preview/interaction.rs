use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{self, Write},
    iter::successors,
};

use fret_a11y::{
    Accessibility, GraftTarget,
    accesskit::{Action, Node, NodeId as AccessId, Toggled, TreeUpdate},
};
use fret_base::{ControlId, ControlKind, PartId, RowKey};
use fret_core::{
    ChangeSource, FocusMode, InputEvent, KeyCode, Modifiers, NavDirection, NodeId, PointerButton,
    PointerId, PseudoState, UiAction, UiTree,
    behaviors::{Interaction, OutsidePressPolicy},
    paint::PaintCache,
    semantics::{SemanticsActions, SemanticsFlags, SemanticsRole},
};
use fret_data::{
    BlueprintError, UiValue, WriterAuthority,
    frame::{PublishedAction, SettlementOutcome},
};
use fret_render::{Color, DrawList, Rect};
use fret_tooling::oracle::{
    self, FocusBaseline, InteractiveOverlayReplay, MixedChannelScrubObservation, PreferenceKind,
    PreferenceSnapshot,
};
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
    inspect_preview_oracles(smoke.report, smoke.probe);
    report.interaction = Some(smoke.counts);
}

pub(super) fn inspect_preview_oracles(report: &mut PreviewReport, probe: &mut PreviewProbe<'_>) {
    if let Err(error) =
        probe_overlays(report, probe).and_then(|()| probe_mixed_scrub(report, probe))
    {
        report.blueprint_error(
            Phase::Interaction,
            &error,
            probe.mounted.module().custom_tags(),
        );
    }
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
        let mut before_paint = PaintCache::new();
        let mut before_draw = DrawList::new();
        let mut paint = PaintCache::new();
        paint.enable_damage_tracking();
        let mut draw = DrawList::new();
        for _ in 0..=self.locations.len() {
            self.probe
                .extract_public(&mut before_paint, &mut before_draw);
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
            if let Some(finding) = oracle::inspect_drawlist_focus(
                self.probe.runtime.tree,
                root,
                self.viewport(),
                &before_draw,
                &draw,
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
            self.probe.publish()?;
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
            let actions = self.probe.publish()?;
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
                self.verify_disabled(node, before_focus, &actions);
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

    fn verify_disabled(
        &mut self,
        node: NodeId,
        before_focus: Option<NodeId>,
        actions: &[PublishedAction],
    ) {
        self.counts.disabled_targets += 1;
        let owner = self
            .control(node)
            .and_then(|id| self.probe.base.state(id))
            .map(|state| state.node());
        let after_focus = self.probe.runtime.tree.focused();
        if (after_focus == Some(node) && before_focus != after_focus)
            || actions.iter().any(|action| match &action.action {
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
        let toggled = if expected {
            Toggled::True
        } else {
            Toggled::False
        };
        if self
            .bridge
            .published_id(node)
            .and_then(|id| self.access.nodes.get(&id))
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
            && self.access.focus != self.bridge.published_id(node)
        {
            self.report.fail(
                Phase::Semantics,
                "accesskit_focus",
                "the projected focus did not follow runtime focus",
                self.locations.get(&node).cloned(),
            );
        }
        for (&id, node) in &self.access.nodes {
            let retained = self.bridge.published_node(self.target.tree_id, id);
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

fn within_node(tree: &UiTree, node: NodeId, ancestor: NodeId) -> bool {
    successors(Some(node), |&current| tree.parent(current)).any(|current| current == ancestor)
}

fn is_overlay_open(tree: &UiTree, content: NodeId) -> bool {
    tree.state_attr(content, "data-state") != Some("closed")
        && tree.eligibility(content).is_painted()
        && tree
            .visual_bounds(content)
            .is_some_and(|bounds| bounds.width > 0.0 && bounds.height > 0.0)
}

fn overlay_items(
    tree: &UiTree,
    base: &fret_base::BaseRuntime,
    control_id: ControlId,
) -> Vec<NodeId> {
    let Some(control) = base.state(control_id) else {
        return Vec::new();
    };
    control
        .parts()
        .iter()
        .filter(|part| matches!(part.owner.part.0, "option" | "item" | "entry"))
        .map(|part| part.node)
        .filter(|&item| !tree.pseudo_state(item).contains(PseudoState::DISABLED))
        .collect()
}

fn is_focus_in_overlay(
    tree: &UiTree,
    control_node: NodeId,
    content: NodeId,
    kind: ControlKind,
) -> bool {
    tree.focused().is_some_and(|focused| {
        within_node(tree, focused, content)
            || (matches!(
                kind,
                ControlKind::Select | ControlKind::Combobox | ControlKind::Autocomplete
            ) && within_node(tree, focused, control_node)
                && tree
                    .semantic_node(focused)
                    .and_then(|node| node.active_descendant)
                    .is_some_and(|descendant| within_node(tree, descendant, content)))
    })
}

fn focused_overlay_item(tree: &UiTree, items: &[NodeId]) -> Option<NodeId> {
    let focused = tree.focused()?;
    let target = tree
        .semantic_node(focused)
        .and_then(|node| node.active_descendant)
        .unwrap_or(focused);
    items
        .iter()
        .copied()
        .find(|&item| within_node(tree, target, item))
}

fn select_overlay_item(
    probe: &mut PreviewProbe<'_>,
    control: ControlId,
    authority: WriterAuthority,
    items: &[NodeId],
    warmup: u32,
) -> Result<bool, BlueprintError> {
    let expected = focused_overlay_item(probe.runtime.tree, items).and_then(|item| {
        probe
            .mounted
            .active_prop(probe.runtime.store, item, "item-key")
            .filter(|value| RowKey::from_value(value).is_some())
            .or_else(|| probe.runtime.tree.key(item).map(UiValue::from))
    });
    let before = probe.base.state(control).map(|state| {
        (
            state.accepted_value().clone(),
            state.revision(),
            state.edit_key(),
        )
    });
    probe.dispatch_key(KeyCode::Enter);
    let edit = probe.base.state(control).and_then(|state| state.edit_key());
    let batch = probe.publish_batch()?;
    let _ = probe.settle(warmup)?;
    let (Some(expected), Some((previous, revision, previous_edit)), Some(state)) =
        (expected, before, probe.base.state(control))
    else {
        return Ok(false);
    };
    let accepted = state.accepted_value();
    let selected = if let Some(list) = accepted.as_list() {
        let previously_selected = previous
            .as_list()
            .is_some_and(|list| list.contains(&expected));
        list.contains(&expected) != previously_selected
    } else {
        *accepted == expected
    };
    let receipt = match authority {
        WriterAuthority::LocalSlot => state.revision() > revision && state.change_source() == ChangeSource::Keyboard,
        WriterAuthority::MountedLocalPath(_) => edit.is_some_and(|edit| {
            Some(edit) != previous_edit && batch.settlements.iter().any(|settlement| {
                settlement.tx.0 == edit.tx
                    && matches!(settlement.outcome, SettlementOutcome::Applied { revision } if revision == state.revision())
            })
        }),
        _ => false,
    };
    Ok(selected && *accepted != previous && receipt && state.edit_key().is_none())
}

fn probe_overlay_outside_press(
    report: &mut PreviewReport,
    probe: &mut PreviewProbe<'_>,
    trigger: NodeId,
    content: NodeId,
    viewport: Rect,
    warmup: u32,
) -> Result<(), BlueprintError> {
    let root = probe.input.root;
    let tree = &*probe.runtime.tree;
    let Some(layer) = tree
        .surface_layers(root)
        .find(|layer| layer.root == content)
    else {
        return Ok(());
    };
    let (Some(opening), Some(bounds)) = (
        tree.layer_open_generation(content),
        tree.visual_bounds(content)
            .and_then(|bounds| bounds.intersection(viewport)),
    ) else {
        return Ok(());
    };
    if !layer.dismiss_on_backdrop || layer.outside_press != OutsidePressPolicy::Intentional {
        return Ok(());
    }
    let inside = [
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    ];
    if !tree
        .inspect_hit_test(root, inside)
        .is_some_and(|node| within_node(tree, node, content))
    {
        return Ok(());
    }
    let outside = [0.05, 0.95]
        .into_iter()
        .flat_map(|x| {
            [0.05, 0.95].map(|y| {
                [
                    viewport.x + x * viewport.width,
                    viewport.y + y * viewport.height,
                ]
            })
        })
        .find(|&point| {
            !bounds.contains(point[0], point[1])
                && !tree
                    .visual_bounds(trigger)
                    .is_some_and(|trigger| trigger.contains(point[0], point[1]))
                && !tree.inspect_hit_test(root, point).is_some_and(|node| {
                    within_node(tree, node, content)
                        || tree.can_interact_in(root, node, Interaction::Focus)
                })
        });
    let Some(outside) = outside else {
        return Ok(());
    };
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    probe.dispatch(InputEvent::PointerDown {
        id,
        point: inside,
        button,
    });
    probe.dispatch(InputEvent::PointerMove {
        id,
        point: outside,
        delta: [outside[0] - inside[0], outside[1] - inside[1]],
    });
    probe.dispatch(InputEvent::PointerUp {
        id,
        point: outside,
        button,
    });
    let _ = probe.publish()?;
    let _ = probe.settle(warmup)?;
    let after_inside_release = probe.runtime.tree.layer_open_generation(content);
    probe.dispatch(InputEvent::PointerDown {
        id,
        point: outside,
        button,
    });
    let _ = probe.publish()?;
    let after_outside_down = probe.runtime.tree.layer_open_generation(content);
    probe.dispatch(InputEvent::PointerUp {
        id,
        point: outside,
        button,
    });
    probe.dispatch(InputEvent::PointerLeave { id });
    let _ = probe.publish()?;
    let _ = probe.settle(warmup)?;
    report.record_oracle(oracle::inspect_overlay_outside_press(
        probe.runtime.tree,
        root,
        content,
        oracle::OverlayOutsidePressReplay {
            opening,
            after_inside_release,
            after_outside_down,
        },
    ));
    Ok(())
}

fn try_open_overlay(
    probe: &mut PreviewProbe<'_>,
    kind: ControlKind,
    trigger: NodeId,
    content: NodeId,
    warmup: u32,
) -> Result<(bool, Vec<PublishedAction>), BlueprintError> {
    let root = probe.input.root;
    let mut actions = Vec::new();
    let mut click_target = trigger;
    if kind == ControlKind::ContextMenu {
        let candidates: Vec<NodeId> = probe
            .runtime
            .tree
            .node_ids()
            .filter(|&node| {
                within_node(probe.runtime.tree, node, trigger)
                    && probe
                        .runtime
                        .tree
                        .can_interact_in(root, node, Interaction::Focus)
            })
            .collect();
        if let Some(target) = candidates
            .into_iter()
            .find(|&node| probe.runtime.tree.set_focus_in(root, node))
        {
            click_target = target;
        }
    } else if probe
        .runtime
        .tree
        .can_interact_in(root, trigger, Interaction::Focus)
    {
        let _ = probe.runtime.tree.set_focus_in(root, trigger);
        probe.dispatch_key(KeyCode::Enter);
        actions.extend(probe.publish()?);
        let _ = probe.settle(warmup)?;
        if is_overlay_open(probe.runtime.tree, content) {
            return Ok((true, actions));
        }
    }
    let [width, height] = probe.input.viewport.size;
    let viewport = Rect::new(0.0, 0.0, width, height);
    if let Some(bounds) = probe
        .runtime
        .tree
        .visual_bounds(click_target)
        .and_then(|rect| rect.intersection(viewport))
    {
        let point = [
            bounds.x + 0.5 * bounds.width,
            bounds.y + 0.5 * bounds.height,
        ];
        let id = PointerId::Mouse;
        let button = if kind == ControlKind::ContextMenu {
            PointerButton::Secondary
        } else {
            PointerButton::Primary
        };
        probe.dispatch(InputEvent::PointerMove {
            id,
            point,
            delta: [0.0; 2],
        });
        probe.dispatch(InputEvent::PointerDown { id, point, button });
        probe.dispatch(InputEvent::PointerUp { id, point, button });
        probe.dispatch(InputEvent::PointerLeave { id });
        actions.extend(probe.publish()?);
        let _ = probe.settle(warmup)?;
    }
    Ok((is_overlay_open(probe.runtime.tree, content), actions))
}

fn scroll_overlay_to_tail(
    probe: &mut PreviewProbe<'_>,
    scroller: NodeId,
    viewport: Rect,
    warmup: u32,
) -> Result<(), BlueprintError> {
    probe.key(KeyCode::End)?;
    let _ = probe.settle(warmup)?;
    let limit = probe.runtime.tree.scroll_limit(scroller)[1];
    if limit <= 0.5 || probe.runtime.tree.scroll_offset(scroller)[1] + 1.0 >= limit {
        return Ok(());
    }
    let Some(bounds) = probe
        .runtime
        .tree
        .visual_bounds(scroller)
        .and_then(|rect| rect.intersection(viewport))
    else {
        return Ok(());
    };
    let point = [
        bounds.x + 0.5 * bounds.width,
        bounds.y + 0.5 * bounds.height,
    ];
    let before = probe.runtime.tree.scroll_offset(scroller)[1];
    let step = limit + 256.0;
    probe.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point,
        delta: [0.0, step],
        modifiers: Modifiers::default(),
    });
    let _ = probe.settle(warmup)?;
    if probe.runtime.tree.scroll_offset(scroller)[1] <= before + 0.5 {
        probe.dispatch(InputEvent::Wheel {
            id: PointerId::Mouse,
            point,
            delta: [0.0, -step],
            modifiers: Modifiers::default(),
        });
        let _ = probe.settle(warmup)?;
    }
    Ok(())
}

fn probe_overlays(
    report: &mut PreviewReport,
    probe: &mut PreviewProbe<'_>,
) -> Result<(), BlueprintError> {
    let root = probe.input.root;
    let [width, height] = probe.input.viewport.size;
    let viewport = Rect::new(0.0, 0.0, width, height);
    let warmup = report.fixture.frames;
    let overlays: Vec<(ControlId, ControlKind, NodeId, NodeId, Option<NodeId>)> = probe
        .runtime
        .tree
        .node_ids()
        .filter_map(|node| {
            let id = probe.base.control(node)?;
            let state = probe.base.state(id)?;
            if state.node() != node || probe.runtime.tree.interaction_root(node) != root {
                return None;
            }
            let kind = state.spec().kind;
            if !matches!(
                kind,
                ControlKind::Select
                    | ControlKind::Combobox
                    | ControlKind::Autocomplete
                    | ControlKind::CommandPalette
                    | ControlKind::Menu
                    | ControlKind::ContextMenu
                    | ControlKind::Popover
            ) {
                return None;
            }
            let content = state.part(PartId("content"))?;
            let trigger = state.part(PartId("trigger"));
            Some((id, kind, node, content, trigger))
        })
        .collect();

    let mut locale_revision = 1_u64;
    for (control_id, kind, control_node, content, trigger) in overlays {
        if !probe.mounted.is_live_node(control_node) || !probe.mounted.is_live_node(content) {
            continue;
        }
        let was_open = is_overlay_open(probe.runtime.tree, content);
        if was_open {
            let items = overlay_items(probe.runtime.tree, probe.base, control_id);
            if items.len() >= 2
                && let Some(scroller) =
                    oracle::find_overlay_vertical_scroller(probe.runtime.tree, content, &items)
                && probe.runtime.tree.scroll_limit(scroller)[1] > 0.5
            {
                scroll_overlay_to_tail(probe, scroller, viewport, warmup)?;
                report.record_oracle(oracle::inspect_overlay_tail_reachability(
                    probe.runtime.tree,
                    viewport,
                    scroller,
                    *items.last().expect("at least two items"),
                ));
            }
            continue;
        }
        let Some(trigger) = trigger.filter(|&node| {
            probe.mounted.is_live_node(node)
                && !probe
                    .runtime
                    .tree
                    .pseudo_state(node)
                    .contains(PseudoState::DISABLED)
                && probe
                    .runtime
                    .tree
                    .can_interact_in(root, node, Interaction::Activate)
        }) else {
            continue;
        };
        let authority = probe
            .runtime
            .tree
            .occupant_id(control_node)
            .map(|occupant| {
                probe.base.resolve_writer_authority(
                    probe.runtime.tree,
                    probe.runtime.store,
                    occupant,
                )
            });
        let selection_authority = authority.filter(|authority| {
            matches!(
                authority,
                WriterAuthority::LocalSlot | WriterAuthority::MountedLocalPath(_)
            )
        });
        let selection_kind = matches!(
            kind,
            ControlKind::Select | ControlKind::Combobox | ControlKind::Autocomplete
        );
        if selection_kind && selection_authority.is_none() {
            continue;
        }

        let (opened, open_actions) = try_open_overlay(probe, kind, trigger, content, warmup)?;
        if !opened {
            let host_routed = open_actions.iter().any(|action| {
                matches!(
                    action.action,
                    UiAction::SetPath { .. } | UiAction::Trigger { .. }
                )
            });
            if host_routed {
                continue;
            }
        }
        let items = overlay_items(probe.runtime.tree, probe.base, control_id);
        let items: Vec<_> = items
            .into_iter()
            .filter(|&item| {
                !opened
                    || probe
                        .runtime
                        .tree
                        .can_interact_in(root, item, Interaction::Activate)
            })
            .collect();
        if !selection_kind || items.len() < 2 {
            if opened {
                probe_overlay_outside_press(report, probe, trigger, content, viewport, warmup)?;
                if is_overlay_open(probe.runtime.tree, content) {
                    probe.key(KeyCode::Escape)?;
                    let _ = probe.settle(warmup)?;
                }
            }
            continue;
        }

        if opened && items.len() >= 2 {
            for finding in oracle::inspect_long_overlay_scrollability(
                probe.runtime.tree,
                root,
                probe.base,
                viewport,
                2,
            ) {
                if finding.node_id == Some(content) {
                    report.record_oracle(finding);
                }
            }
            if let Some(scroller) =
                oracle::find_overlay_vertical_scroller(probe.runtime.tree, content, &items)
                && probe.runtime.tree.scroll_limit(scroller)[1] > 0.5
            {
                scroll_overlay_to_tail(probe, scroller, viewport, warmup)?;
                report.record_oracle(oracle::inspect_overlay_tail_reachability(
                    probe.runtime.tree,
                    viewport,
                    scroller,
                    *items.last().expect("at least two items"),
                ));
                probe.key(KeyCode::Home)?;
                let _ = probe.settle(warmup)?;
            }
        }

        let before_navigation = focused_overlay_item(probe.runtime.tree, &items);
        if opened {
            probe.key(KeyCode::Arrow(NavDirection::Down))?;
            let _ = probe.settle(warmup)?;
        }
        let after_navigation = focused_overlay_item(probe.runtime.tree, &items);
        let navigated =
            opened && after_navigation.is_some() && after_navigation != before_navigation;

        let orig_env = report
            .fixture
            .environment(fret_core::layout::ViewportMetrics::new(
                probe.input.viewport.size,
            ));
        let orig_reduced = probe.runtime.tree.reduced_motion();
        let orig_rtl = report.fixture.rtl();
        let mut preference_checks = Vec::with_capacity(3);

        let capture_pref = |preference: PreferenceKind,
                            probe: &mut PreviewProbe<'_>|
         -> Result<PreferenceSnapshot, BlueprintError> {
            let settled = probe.settle(warmup)?;
            let tree = &*probe.runtime.tree;
            let overlay_still_open = is_overlay_open(tree, content);
            let focus_inside_overlay = is_focus_in_overlay(tree, control_node, content, kind);
            let visible_in_viewport = tree
                .visual_bounds(content)
                .and_then(|bounds| bounds.intersection(viewport))
                .is_some_and(|visible| visible.width > 1.0 && visible.height > 1.0);
            Ok(PreferenceSnapshot {
                preference,
                overlay_still_open,
                focus_inside_overlay,
                visible_in_viewport,
                wake: settled.idle,
            })
        };

        let mut hc_env = orig_env;
        hc_env.high_contrast = !orig_env.high_contrast;
        probe
            .runtime
            .store
            .set_surface_environment(probe.runtime.tree, root, hc_env);
        preference_checks.push(capture_pref(PreferenceKind::HighContrast, probe)?);

        let mut rm_env = orig_env;
        rm_env.reduced_motion = Some(!orig_reduced);
        probe.runtime.tree.set_reduced_motion(!orig_reduced);
        probe
            .runtime
            .store
            .set_surface_environment(probe.runtime.tree, root, rm_env);
        preference_checks.push(capture_pref(PreferenceKind::ReducedMotion, probe)?);

        probe.runtime.tree.set_reduced_motion(orig_reduced);
        probe
            .runtime
            .store
            .set_surface_environment(probe.runtime.tree, root, orig_env);
        report.fixture.set_live_rtl(
            probe.runtime.tree,
            probe.runtime.store,
            !orig_rtl,
            locale_revision,
        );
        locale_revision += 1;
        preference_checks.push(capture_pref(PreferenceKind::Rtl, probe)?);

        report.fixture.set_live_rtl(
            probe.runtime.tree,
            probe.runtime.store,
            orig_rtl,
            locale_revision,
        );
        locale_revision += 1;
        let _ = probe.settle(warmup)?;

        let select_receipt_settled = select_overlay_item(
            probe,
            control_id,
            selection_authority.expect("selection overlays require a local writer"),
            &items,
            warmup,
        )?;
        let select_exit_closed = !is_overlay_open(probe.runtime.tree, content);
        let select_focus_restored = probe
            .runtime
            .tree
            .focused()
            .is_some_and(|focused| within_node(probe.runtime.tree, focused, trigger));

        let (reopened, _) = try_open_overlay(probe, kind, trigger, content, warmup)?;
        for _ in 0..3 {
            probe.key(KeyCode::Escape)?;
            let _ = probe.publish()?;
            if !is_overlay_open(probe.runtime.tree, content) {
                break;
            }
        }
        let final_settled = probe.settle(warmup)?;
        let dismiss_exit_closed = reopened && !is_overlay_open(probe.runtime.tree, content);
        let dismiss_focus_restored = reopened
            && probe
                .runtime
                .tree
                .focused()
                .is_some_and(|focused| within_node(probe.runtime.tree, focused, trigger));

        let replay = InteractiveOverlayReplay {
            opened,
            navigated,
            preference_checks,
            select_exit_closed,
            select_receipt_settled,
            select_focus_restored,
            dismiss_exit_closed,
            dismiss_focus_restored,
            final_idle: final_settled.idle,
        };
        report.record_oracle(oracle::inspect_interactive_preference_replay(
            &replay,
            Some(probe.runtime.tree),
            Some(control_node),
        ));
        let (reopened, _) = try_open_overlay(probe, kind, trigger, content, warmup)?;
        if reopened {
            probe_overlay_outside_press(report, probe, trigger, content, viewport, warmup)?;
            if is_overlay_open(probe.runtime.tree, content) {
                probe.key(KeyCode::Escape)?;
                let _ = probe.settle(warmup)?;
            }
        }
    }
    Ok(())
}

fn probe_mixed_scrub(
    report: &mut PreviewReport,
    probe: &mut PreviewProbe<'_>,
) -> Result<(), BlueprintError> {
    let root = probe.input.root;
    let [width, height] = probe.input.viewport.size;
    let viewport = Rect::new(0.0, 0.0, width, height);
    let warmup = report.fixture.frames;

    struct Member {
        id: ControlId,
        node: NodeId,
        initial: f64,
        bounds: Rect,
    }

    let mut groups: BTreeMap<(NodeId, String), Vec<Member>> = BTreeMap::new();
    for node in probe.runtime.tree.node_ids() {
        let Some(id) = probe.base.control(node) else {
            continue;
        };
        let Some(state) = probe.base.state(id) else {
            continue;
        };
        if state.node() != node
            || state.spec().kind != ControlKind::DragNumber
            || probe.runtime.tree.interaction_root(node) != root
        {
            continue;
        }
        let Some(group_name) = state.scrub_group() else {
            continue;
        };
        let Some(parent) = probe.runtime.tree.parent(node) else {
            continue;
        };
        let Some(initial) = state.accepted_value().as_f64().filter(|v| v.is_finite()) else {
            continue;
        };
        let local_writable = matches!(
            state.port(),
            fret_base::ValuePort::AuthoredControlled { .. }
        ) || probe
            .runtime
            .tree
            .occupant_id(node)
            .is_some_and(|occupant| {
                matches!(
                    probe.base.resolve_writer_authority(
                        probe.runtime.tree,
                        probe.runtime.store,
                        occupant
                    ),
                    WriterAuthority::LocalSlot | WriterAuthority::MountedLocalPath(_)
                )
            });
        if !local_writable {
            continue;
        }
        let Some(handle) = state
            .part(PartId("handle"))
            .or_else(|| state.part(PartId("input")))
        else {
            continue;
        };
        if probe
            .runtime
            .tree
            .pseudo_state(handle)
            .contains(PseudoState::DISABLED)
            || !probe
                .runtime
                .tree
                .can_interact_in(root, handle, Interaction::Edit)
        {
            continue;
        }
        let Some(bounds) = probe
            .runtime
            .tree
            .visual_bounds(handle)
            .and_then(|rect| rect.intersection(viewport))
            .filter(|rect| rect.width >= 8.0 && rect.height >= 4.0)
        else {
            continue;
        };
        groups
            .entry((parent, group_name.to_owned()))
            .or_default()
            .push(Member {
                id,
                node,
                initial,
                bounds,
            });
    }

    for mut members in groups.into_values() {
        if members.len() < 2 {
            continue;
        }
        members.sort_by(|a, b| a.bounds.y.total_cmp(&b.bounds.y));
        let y_span = (members.last().unwrap().bounds.y - members[0].bounds.y).abs();
        if y_span < 4.0 {
            continue;
        }
        let min_v = members
            .iter()
            .map(|m| m.initial)
            .fold(f64::INFINITY, f64::min);
        let max_v = members
            .iter()
            .map(|m| m.initial)
            .fold(f64::NEG_INFINITY, f64::max);
        if (max_v - min_v).abs() <= 1e-4 {
            continue;
        }
        let overlap_left = members
            .iter()
            .map(|m| m.bounds.x)
            .fold(f32::NEG_INFINITY, f32::max);
        let overlap_right = members
            .iter()
            .map(|m| m.bounds.x + m.bounds.width)
            .fold(f32::INFINITY, f32::min);
        if overlap_right - overlap_left < 8.0 {
            continue;
        }

        let start_x = overlap_left + 2.0;
        let first_dx = ((overlap_right - start_x) * 0.4).clamp(4.0, 12.0);
        let start_y = members[0].bounds.y + 0.5 * members[0].bounds.height;
        let end_y = members.last().unwrap().bounds.y + 0.5 * members.last().unwrap().bounds.height;
        let sweep_x = start_x + first_dx;
        let final_dx = 10.0;
        let id = PointerId::Mouse;
        let button = PointerButton::Primary;

        probe.dispatch(InputEvent::PointerMove {
            id,
            point: [start_x, start_y],
            delta: [0.0; 2],
        });
        probe.dispatch(InputEvent::PointerDown {
            id,
            point: [start_x, start_y],
            button,
        });
        probe.dispatch(InputEvent::PointerMove {
            id,
            point: [sweep_x, start_y],
            delta: [first_dx, 0.0],
        });
        probe.dispatch(InputEvent::PointerMove {
            id,
            point: [sweep_x, end_y],
            delta: [0.0, end_y - start_y],
        });
        probe.dispatch(InputEvent::PointerMove {
            id,
            point: [sweep_x + final_dx, end_y],
            delta: [final_dx, 0.0],
        });
        probe.dispatch(InputEvent::PointerUp {
            id,
            point: [sweep_x + final_dx, end_y],
            button,
        });
        probe.dispatch(InputEvent::PointerLeave { id });
        let _ = probe.publish()?;
        let _ = probe.settle(warmup)?;

        let initial_values: Vec<f64> = members.iter().map(|m| m.initial).collect();
        let edited_values: Vec<f64> = members
            .iter()
            .map(|m| {
                probe
                    .base
                    .state(m.id)
                    .and_then(|state| state.accepted_value().as_f64())
                    .unwrap_or(f64::NAN)
            })
            .collect();
        let observation = MixedChannelScrubObservation {
            initial_values,
            edited_values,
            expected_delta: None,
            expected_scale: None,
            tolerance: 1e-3,
        };
        report.record_oracle(oracle::inspect_mixed_channel_scrub(
            &observation,
            Some(probe.runtime.tree),
            Some(members[0].node),
        ));
    }
    Ok(())
}
