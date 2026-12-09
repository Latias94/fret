use std::{ops::Range, time::Duration};

use fret_a11y::{
    A11yFrame, ActionResult, VirtualItem, VirtualViewport,
    accesskit::{Action, ActionRequest, Affine},
};
use fret_base::{NodePool, PoolChange, ScrollAlign, ScrollAnchor, SizeModel, VirtualAxis};
use fret_core::{
    FocusMode, NodeId, NodeKind, NodeStyle, UiTree,
    layout::{Length, Overflow, Position},
    semantics::{LiveRegion, SemanticsNode, SemanticsRole},
};
use fret_data::DataStore;

use super::{FretTester, Observations, runner::FrameAudit};

const ROWS: usize = 100_000;
const ROW_HEIGHT: f32 = 20.0;
const VIEWPORT: f32 = 50.0;

struct VirtualRows {
    root: NodeId,
    axis: VirtualAxis,
    visible: Range<usize>,
    slots: NodePool<usize>,
}

impl VirtualRows {
    fn new() -> (Self, FretTester) {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(160.0);
                style.height = Length::Px(VIEWPORT);
                style.overflow_y = Overflow::Scroll;
            }),
        );
        tree.node_mut(root)
            .unwrap()
            .set_semantics(Some(SemanticsNode::new(SemanticsRole::Table)))
            .unwrap();
        tree.spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.height = Length::Px(ROWS as f32 * ROW_HEIGHT);
                style.flex_shrink = 0.0;
                style.width = Length::Px(1.0);
            }),
        )
        .unwrap();
        let mut ui = FretTester::new(tree, DataStore::new(), root, (160.0, VIEWPORT));
        ui.layout();
        let rows = Self {
            root,
            axis: VirtualAxis::new(ROWS, 1, SizeModel::Uniform(f64::from(ROW_HEIGHT))).unwrap(),
            visible: 0..0,
            slots: NodePool::default(),
        };
        (rows, ui)
    }

    fn scroll(&mut self, ui: &mut FretTester, offset: f64) {
        let frame = self
            .axis
            .begin_frame(offset, f64::from(VIEWPORT), ScrollAnchor::Start);
        let plan = self.axis.plan(&frame, 0, &[], &[]);
        let _ = ui
            .tree
            .set_scroll_offset(self.root, [0.0, plan.scroll_offset as f32]);
        self.visible = plan.visible;
        self.slots
            .reconcile(&mut ui.tree, self.visible.clone(), |tree, change| {
                let PoolChange::Bind {
                    key: &index, node, ..
                } = change
                else {
                    return;
                };
                tree.append_child(self.root, node).unwrap();
                let mut slot = tree.node_mut(node).unwrap();
                slot.set_kind(NodeKind::Text(format!("Item {}", index + 1).into()))
                    .unwrap();
                slot.edit_style(|style| {
                    style.position = Position::Absolute;
                    style.inset.top = Length::Px(index as f32 * ROW_HEIGHT);
                    style.inset.start = Length::Px(0.0);
                    style.width = Length::Px(120.0);
                    style.height = Length::Px(ROW_HEIGHT);
                    style.focus_mode = FocusMode::All;
                })
                .unwrap();
                let mut semantic = SemanticsNode::new(SemanticsRole::Row);
                semantic.label = Some(format!("Item {}", index + 1).into());
                slot.set_semantics(Some(semantic)).unwrap();
            });
    }

    fn present(
        &self,
        ui: &mut FretTester,
        frames: &mut FrameAudit<'_>,
        dt: Duration,
        scrolling: bool,
        published_offset: f64,
    ) {
        frames.present_with(ui, dt, "virtual AccessKit publication", |ui| {
            let current = f64::from(ui.tree.scroll_offset(self.root)[1]);
            if !scrolling {
                assert_eq!(current, published_offset, "settled virtual scroll offset");
            }
            let frame = A11yFrame {
                scrolling,
                ..Default::default()
            };
            ui.assert_surface_invariants_with_a11y(
                frame,
                |tree, bridge| {
                    let mut reads = 0;
                    bridge.set_virtual_viewport(
                        tree,
                        VirtualViewport {
                            container: self.root,
                            total_count: ROWS,
                            visible: self.visible.clone(),
                            fixed_nodes: &[],
                            a11y_focused_item: None,
                        },
                        |index| {
                            reads += 1;
                            Some(VirtualItem {
                                key: index.to_string().into(),
                                node: self.slots.get(&index),
                            })
                        },
                    );
                    assert!(reads <= self.visible.len() + 24);
                },
                |reference, updates| {
                    if current == published_offset {
                        return;
                    }
                    // Keep comparing the entire projected tree during a coalesced scroll.
                    let container = reference.published_id(self.root).unwrap();
                    let nodes = &mut updates
                        .iter_mut()
                        .find(|update| update.nodes.iter().any(|(id, _)| *id == container))
                        .unwrap()
                        .nodes;
                    let (_, shell) = nodes.iter_mut().find(|(id, _)| *id == container).unwrap();
                    shell.set_scroll_y(published_offset);
                    let scroll = shell.children()[0];
                    let (_, contents) = nodes.iter_mut().find(|(id, _)| *id == scroll).unwrap();
                    contents.set_transform(Affine::translate((0.0, -published_offset)));
                },
            );
            let container = ui.surface_audit_node(self.root).unwrap();
            assert_eq!(container.data().row_count(), Some(ROWS));
            assert_eq!(container.data().scroll_y(), Some(published_offset));
            assert!(
                container
                    .children()
                    .next()
                    .unwrap()
                    .children()
                    .next()
                    .unwrap()
                    .child_ids()
                    .len()
                    <= 500
            );
        });
    }

    fn request(&self, ui: &FretTester, index: usize) -> ActionRequest {
        let container = ui.surface_audit_node(self.root).unwrap();
        let rows = container
            .children()
            .next()
            .unwrap()
            .children()
            .next()
            .unwrap();
        let (target_node, target_tree) = rows
            .children()
            .find(|node| node.data().position_in_set() == Some(index))
            .expect("published virtual row")
            .locate();
        ActionRequest {
            action: Action::Focus,
            target_tree,
            target_node,
            data: None,
        }
    }
}

pub(super) fn replay(mode: u8, frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    let (mut rows, mut ui) = VirtualRows::new();
    let start = 200 + 11 * usize::from(mode);
    let initial = start as f64 * f64::from(ROW_HEIGHT);
    rows.scroll(&mut ui, initial);
    rows.present(&mut ui, frames, Duration::ZERO, false, initial);
    let old = rows.request(&ui, start);
    let former_slot = rows.slots.slot_token(&start).unwrap();

    ui.tree
        .announce(rows.root, "Log updated", LiveRegion::Polite);
    for (offset, dt, scrolling, published) in [
        (2.0, 40, true, 0.0),
        (4.0, 59, true, 0.0),
        (6.0, 1, true, 6.0),
        (8.0, 6, true, 6.0),
        (8.0, 0, false, 8.0),
    ] {
        rows.scroll(&mut ui, initial + offset);
        rows.present(
            &mut ui,
            frames,
            Duration::from_millis(dt),
            scrolling,
            initial + published,
        );
        assert_eq!(rows.request(&ui, start), old);
    }
    let distant = 90_000 + usize::from(mode);
    let offset = distant as f64 * f64::from(ROW_HEIGHT);
    rows.scroll(&mut ui, offset);
    rows.present(&mut ui, frames, Duration::from_millis(934), false, offset);
    assert!(!former_slot.occupant().is_live_in(&ui.tree));
    assert_eq!(ui.replay_surface_audit_action(old), ActionResult::Ignored);

    let index = distant - 1;
    assert!(rows.slots.get(&index).is_none());
    let request = rows.request(&ui, index);
    let ActionResult::RevealVirtual(reveal) = ui.replay_surface_audit_action(request.clone())
    else {
        panic!("overscan address must produce a logical reveal");
    };
    assert_eq!(reveal.container, rows.root);
    let key = ui
        .surface_audit_reveal_key(reveal)
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert_eq!(key, index);
    let target_offset = rows
        .axis
        .scroll_to_index(key, ScrollAlign::Nearest, offset, f64::from(VIEWPORT))
        .unwrap();
    assert_eq!(target_offset, offset - f64::from(ROW_HEIGHT));
    rows.scroll(&mut ui, target_offset);
    rows.present(&mut ui, frames, Duration::ZERO, false, target_offset);
    let target = rows.slots.get(&key).unwrap();
    assert_eq!(
        ui.replay_surface_audit_action(request.clone()),
        ActionResult::Handled
    );
    rows.present(&mut ui, frames, Duration::ZERO, false, target_offset);
    assert_eq!(rows.request(&ui, index), request);
    assert_eq!(ui.tree.focused(), Some(target));
    observed.virtual_accesskit_reveals += 1;
}
