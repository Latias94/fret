//! Generative Accessibility projection & AccessKit action fuzzer exercising
//! incremental tree updates, modal occlusion, relations, virtual viewports, and stale IDs.

use std::collections::HashSet;

use fret_a11y::{
    Accessibility, ActionResult, GraftTarget, VirtualItem, VirtualViewport,
    accesskit::{Action, ActionData, ActionRequest, NodeId as AccessId, Point, ScrollHint, TreeId},
};
use fret_core::{
    FocusMode, NodeId, NodeKind, NodeStyle, UiTree,
    behaviors::{Layer, LayerKind},
    layout::{FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics},
    semantics::{
        LiveRegion, SemanticsActions, SemanticsFlags, SemanticsNode, SemanticsNumeric,
        SemanticsRole,
    },
    text::TextLayoutCache,
};

use crate::MAX_INPUT_BYTES;

/// Summary of one [`a11y_actions`] fuzz execution.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct A11yActionsReport {
    /// Incremental `TreeUpdate` batches emitted.
    pub updates: usize,
    /// AccessKit `ActionRequest` calls dispatched.
    pub actions: usize,
    /// Actions that were rejected/ignored (disabled, occluded, stale, or unsupported).
    pub rejected_actions: usize,
    /// Modal open/close transitions executed.
    pub modal_toggles: usize,
}

const WINDOW: GraftTarget = GraftTarget {
    tree_id: TreeId::ROOT,
    scale: 1.0,
};

fn role_for(tag: u8) -> SemanticsRole {
    match tag % 10 {
        0 => SemanticsRole::Button,
        1 => SemanticsRole::CheckBox,
        2 => SemanticsRole::Switch,
        3 => SemanticsRole::Slider,
        4 => SemanticsRole::TextInput,
        5 => SemanticsRole::SpinButton,
        6 => SemanticsRole::List,
        7 => SemanticsRole::ListItem,
        8 => SemanticsRole::Dialog,
        _ => SemanticsRole::Alert,
    }
}

fn action_for(tag: u8) -> (Action, Option<ActionData>) {
    match tag % 15 {
        0 => (Action::Click, None),
        1 => (Action::Focus, None),
        2 => (Action::Blur, None),
        3 => (Action::Increment, None),
        4 => (Action::Decrement, None),
        5 => (Action::Expand, None),
        6 => (Action::Collapse, None),
        7 => (Action::SetValue, Some(ActionData::NumericValue(42.0))),
        8 => (Action::SetValue, Some(ActionData::Value("hello".into()))),
        9 => (
            Action::ReplaceSelectedText,
            Some(ActionData::Value("abc".into())),
        ),
        10 => (
            Action::ScrollIntoView,
            Some(ActionData::ScrollHint(ScrollHint::TopLeft)),
        ),
        11 => (
            Action::SetScrollOffset,
            Some(ActionData::SetScrollOffset(Point::new(12.0, 24.0))),
        ),
        12 => (Action::ShowContextMenu, None),
        13 => (Action::ShowTooltip, None),
        _ => (Action::HideTooltip, None),
    }
}

fn check_published_tree(
    bridge: &Accessibility,
    tree: &UiTree,
    live_nodes: &[NodeId],
    published: &mut HashSet<AccessId>,
    updates: &[fret_a11y::accesskit::TreeUpdate],
) {
    for update in updates {
        for &(id, _) in &update.nodes {
            published.insert(id);
        }
        // Every child ID referenced in an update must be a known published node in this batch or earlier.
        for &(id, ref node) in &update.nodes {
            for &child in node.children() {
                assert!(
                    published.contains(&child),
                    "node {id:?} references unpublished child {child:?}",
                );
            }
        }
    }
    // Verify published_id <-> published_node bijection for every currently live node.
    for &node_id in live_nodes {
        if let Some(access_id) = bridge.published_id(node_id) {
            assert_eq!(
                bridge.published_node(TreeId::ROOT, access_id),
                Some(node_id),
                "published_id/published_node mismatch for live node {node_id:?}",
            );
        }
    }
    let _ = tree;
}

/// Exercises incremental `fret-a11y` tree updates, modal occlusion, relations,
/// virtual viewports, node deletion, and AccessKit `ActionRequest` reachability.
pub fn a11y_actions(input: &[u8]) -> Option<A11yActionsReport> {
    if input.len() > MAX_INPUT_BYTES || input.is_empty() {
        return None;
    }

    let mut tree = UiTree::new();
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);

    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Column;
            style.width = Length::Px(320.0);
            style.height = Length::Px(240.0);
            style.overflow_y = Overflow::Scroll;
        }),
    );
    let modal = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(200.0);
            style.height = Length::Px(120.0);
            style.focus_mode = FocusMode::All;
        }),
    );
    let modal_btn = tree
        .spawn_child(
            modal,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(80.0);
                style.height = Length::Px(32.0);
                style.focus_mode = FocusMode::All;
            }),
        )
        .expect("modal button spawns");

    let mut nodes = vec![root, modal, modal_btn];
    let mut removable = Vec::new();
    let initial_count = (usize::from(input[0]) % 10).saturating_add(4);
    for idx in 0..initial_count {
        let child = tree
            .spawn_child(
                root,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(120.0);
                    style.height = Length::Px(28.0);
                    style.focus_mode = FocusMode::All;
                }),
            )
            .expect("child spawns");
        let role = role_for(input.get(idx + 1).copied().unwrap_or(idx as u8));
        let mut sem = SemanticsNode::new(role);
        sem.label = Some(format!("Node {idx}").into());
        sem.actions = SemanticsActions::ACTIVATE
            | SemanticsActions::FOCUS
            | SemanticsActions::BLUR
            | SemanticsActions::INCREMENT
            | SemanticsActions::DECREMENT
            | SemanticsActions::SET_VALUE
            | SemanticsActions::EXPAND
            | SemanticsActions::COLLAPSE;
        if role == SemanticsRole::Slider || role == SemanticsRole::SpinButton {
            sem.numeric = Some(SemanticsNumeric {
                value: 10.0,
                min: 0.0,
                max: 100.0,
                step: 5.0,
            });
        }
        tree.node_mut(child)
            .unwrap()
            .set_semantics(Some(sem))
            .unwrap();
        nodes.push(child);
        removable.push(child);
    }

    tree.node_mut(modal)
        .unwrap()
        .set_semantics(Some(
            SemanticsNode::new(SemanticsRole::Dialog).with(|s| s.label = Some("Modal".into())),
        ))
        .unwrap();
    tree.node_mut(modal_btn)
        .unwrap()
        .set_semantics(Some(SemanticsNode::new(SemanticsRole::Button).with(|s| {
            s.label = Some("Confirm".into());
            s.actions = SemanticsActions::ACTIVATE | SemanticsActions::FOCUS;
        })))
        .unwrap();

    tree.layout(LayoutPass::new(ViewportMetrics::new([320.0, 240.0])).with_text(&mut text, 1.0));
    let mut published = HashSet::new();
    let initial_updates = bridge.update(&tree, root, &mut text, WINDOW);
    check_published_tree(&bridge, &tree, &nodes, &mut published, &initial_updates);

    let mut report = A11yActionsReport {
        updates: initial_updates.len(),
        ..Default::default()
    };
    let mut known_access_ids: Vec<AccessId> = published.iter().copied().collect();
    let mut modal_open = false;
    let mut cursor = 1usize;

    while cursor + 2 <= input.len() && report.actions < 64 {
        let op = input[cursor];
        let arg = input[cursor + 1];
        cursor += 2;

        match op % 9 {
            0 => {
                // Toggle modal occlusion layer.
                modal_open = !modal_open;
                if modal_open {
                    let _ = tree.open_layer(root, Layer::new(modal, LayerKind::Modal));
                } else {
                    let _ = tree.close_layer(modal);
                }
                report.modal_toggles += 1;
            }
            1 if !removable.is_empty() => {
                // Mutate semantics flags (disabled / read-only / invalid / live / secret).
                let target = removable[usize::from(arg) % removable.len()];
                let mut flags = SemanticsFlags::empty();
                if arg & 1 != 0 {
                    flags |= SemanticsFlags::DISABLED;
                }
                if arg & 2 != 0 {
                    flags |= SemanticsFlags::READ_ONLY;
                }
                if arg & 4 != 0 {
                    flags |= SemanticsFlags::INVALID;
                }
                if arg & 8 != 0 {
                    flags |= SemanticsFlags::EXPANDED;
                }
                if arg & 16 != 0 {
                    flags |= SemanticsFlags::SECRET;
                }
                let mut sem = SemanticsNode::new(role_for(arg));
                sem.label = Some(format!("Mut {arg}").into());
                sem.flags = flags;
                sem.live = if arg & 32 != 0 {
                    Some(LiveRegion::Polite)
                } else {
                    None
                };
                sem.actions = SemanticsActions::ACTIVATE
                    | SemanticsActions::FOCUS
                    | SemanticsActions::INCREMENT
                    | SemanticsActions::SET_VALUE;
                let _ = tree
                    .node_mut(target)
                    .and_then(|mut n| n.set_semantics(Some(sem)));
            }
            2 if removable.len() >= 2 => {
                // Wire cross-node labelled_by / described_by / error_message relations.
                let a = removable[usize::from(arg) % removable.len()];
                let b = removable[usize::from(arg.wrapping_add(1)) % removable.len()];
                let mut sem = SemanticsNode::new(SemanticsRole::TextInput);
                sem.label = Some("Field".into());
                sem.set_labelled_by_targets([b]);
                sem.set_described_by_targets([b]);
                sem.properties_mut().error_message = Some(b);
                sem.flags = if arg & 1 != 0 {
                    SemanticsFlags::INVALID
                } else {
                    SemanticsFlags::empty()
                };
                let _ = tree
                    .node_mut(a)
                    .and_then(|mut n| n.set_semantics(Some(sem)));
            }
            3 if removable.len() > 2 => {
                // Remove a node while keeping its old AccessId in known_access_ids to test stale actions.
                let idx = usize::from(arg) % removable.len();
                let removed = removable.swap_remove(idx);
                nodes.retain(|&n| n != removed);
                let _ = tree.remove_subtree(removed);
            }
            4 => {
                // Attach or clear a VirtualViewport on root.
                if arg & 1 == 0 {
                    let visible_len = removable.len().min(3);
                    bridge.set_virtual_viewport(
                        &tree,
                        VirtualViewport {
                            container: root,
                            total_count: 10,
                            visible: 0..visible_len,
                            fixed_nodes: &[],
                            a11y_focused_item: None,
                        },
                        |i| {
                            Some(VirtualItem {
                                key: format!("row-{i}").into(),
                                node: removable.get(i).copied(),
                            })
                        },
                    );
                } else {
                    bridge.clear_virtual_viewport(root);
                }
            }
            5 => {
                // Dispatch ActionRequest against a known (possibly stale, disabled, or occluded) AccessId.
                if !known_access_ids.is_empty() {
                    let target_node = known_access_ids[usize::from(arg) % known_access_ids.len()];
                    let (action, data) = action_for(op.wrapping_add(arg));
                    let result = bridge.action(
                        &mut tree,
                        ActionRequest {
                            action,
                            target_tree: TreeId::ROOT,
                            target_node,
                            data,
                        },
                    );
                    report.actions += 1;
                    if matches!(result, ActionResult::Ignored) {
                        report.rejected_actions += 1;
                    }
                    // Verify disabled nodes never accept Click!
                    if action == Action::Click
                        && let Some(node_id) = bridge.published_node(TreeId::ROOT, target_node)
                    {
                        let is_disabled = tree
                            .semantics_projection()
                            .flags(node_id)
                            .contains(SemanticsFlags::DISABLED);
                        if is_disabled {
                            assert!(
                                matches!(result, ActionResult::Ignored),
                                "disabled node {node_id:?} must ignore AccessKit Click",
                            );
                        }
                    }
                }
            }
            6 => {
                // Dispatch ActionRequest against synthetic / unknown AccessId.
                let synthetic = AccessId((1u64 << 63) | u64::from(arg));
                let (action, data) = action_for(arg);
                let result = bridge.action(
                    &mut tree,
                    ActionRequest {
                        action,
                        target_tree: TreeId::ROOT,
                        target_node: synthetic,
                        data,
                    },
                );
                report.actions += 1;
                if matches!(result, ActionResult::Ignored) {
                    report.rejected_actions += 1;
                }
            }
            7 => {
                // Toggle active state or reset bridge.
                if arg & 1 == 0 {
                    bridge.set_active(false);
                    bridge.set_active(true);
                } else {
                    bridge.reset();
                    bridge.set_active(true);
                    published.clear();
                }
            }
            _ => {}
        }

        tree.layout(
            LayoutPass::new(ViewportMetrics::new([320.0, 240.0])).with_text(&mut text, 1.0),
        );
        let batch = bridge.update(&tree, root, &mut text, WINDOW);
        if !batch.is_empty() {
            report.updates += batch.len();
            check_published_tree(&bridge, &tree, &nodes, &mut published, &batch);
            for update in &batch {
                for &(id, _) in &update.nodes {
                    if !known_access_ids.contains(&id) && known_access_ids.len() < 128 {
                        known_access_ids.push(id);
                    }
                }
            }
        }
    }

    Some(report)
}
