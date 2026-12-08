use std::{collections::HashMap, ops::Range};

use fret_base::{
    BandInsert, ControlId, ScrollAnchor, SegmentTree, SizeModel, TreeRow, TreeView, TreeViewSkin,
    VirtualAxis,
};
use fret_core::{
    InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, SeatId, UiAction,
    behaviors::RowKey,
    layout::{Length, OverflowAnchor, Position},
};
use fret_data::{
    UiValue, parse_blueprint,
    patch::{MountedBlueprint, SlotToken, VirtualRowPool},
};

use super::{FretTester, Observations, key, node};
use crate::{assert_mount_invariants, assert_virtual_pool_bounds};

const LIST_HEIGHT: f64 = 55.0;
const LIST_CAPACITY: usize = 10;
const TREE_CAPACITY: usize = 7;
const TREE_HEIGHT: f32 = 60.0;
const ROW_HEIGHT: f32 = 20.0;
const OVERSCAN: usize = 1;
const PREEDIT: &str = "测试";

#[derive(Clone, Copy)]
struct Row {
    id: u32,
    size: f64,
}

pub(super) struct VariableList {
    model: Vec<Row>,
    next: u32,
    axis: VirtualAxis,
    pool: VirtualRowPool<u32>,
    offset: f64,
    pin: Option<u32>,
}

impl VariableList {
    pub(super) fn new(ui: &mut FretTester) -> Self {
        let model: Vec<_> = (0..24)
            .map(|id| Row {
                id,
                size: 12.0 + f64::from(id % 5),
            })
            .collect();
        let segments = SegmentTree::new(model.iter().map(|row| row.size).collect()).unwrap();
        let source = r#"@fret(1)

template ListRow {
    state label: String = ""
    text {
        key: "list_label"
        text: label
        font-size: 10px
    }
}
"#;
        let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
        let mut list = Self {
            next: model.len() as u32,
            axis: VirtualAxis::new(model.len(), 1, SizeModel::Variable(segments)).unwrap(),
            model,
            pool: VirtualRowPool::new(module, "ListRow", LIST_CAPACITY, ["label"])
                .with_presenting_surface(ui.root()),
            offset: 0.0,
            pin: None,
        };
        let frame = list.axis.begin_frame(0.0, LIST_HEIGHT, ScrollAnchor::Start);
        list.sync(ui, &frame);
        list
    }

    pub(super) fn insert(&mut self, ui: &mut FretTester, at: u8, height: u8) -> bool {
        if self.model.len() >= 48 {
            return false;
        }
        let index = usize::from(at) % (self.model.len() + 1);
        let row = Row {
            id: self.next,
            size: row_size(height),
        };
        self.next += 1;
        self.mutate(ui, index..index, Some(row))
    }

    pub(super) fn remove(&mut self, ui: &mut FretTester, at: u8) -> bool {
        if self.model.is_empty() {
            return false;
        }
        let index = usize::from(at) % self.model.len();
        self.mutate(ui, index..index + 1, None)
    }

    pub(super) fn resize(&mut self, ui: &mut FretTester, at: u8, height: u8) -> bool {
        if self.model.is_empty() {
            return false;
        }
        let index = usize::from(at) % self.model.len();
        let anchor = self.anchor();
        let frame = self
            .axis
            .begin_frame(self.offset, LIST_HEIGHT, ScrollAnchor::Start);
        let size = row_size(height);
        self.axis.resize(index, size).unwrap();
        self.model[index].size = size;
        let preserved = self.restore(anchor, index);
        self.sync(ui, &frame);
        preserved
    }

    fn mutate(&mut self, ui: &mut FretTester, range: Range<usize>, insert: Option<Row>) -> bool {
        let anchor = self.anchor();
        let mut frame = self
            .axis
            .begin_frame(self.offset, LIST_HEIGHT, ScrollAnchor::Start);
        let sizes: Vec<_> = insert.iter().map(|row| row.size).collect();
        self.axis
            .splice(range.clone(), BandInsert::Variable(&sizes), &mut frame)
            .unwrap();
        let fallback = range.start;
        for leaving in self.model.splice(range, insert) {
            if self.pin == Some(leaving.id) {
                self.pin = None;
            }
        }
        let preserved = self.restore(anchor, fallback);
        self.sync(ui, &frame);
        preserved
    }

    pub(super) fn scroll(&mut self, ui: &mut FretTester, offset: u8) {
        let request = f64::from(offset) * 3.0;
        self.offset = request.min(self.limit());
        let frame = self
            .axis
            .begin_frame(request, LIST_HEIGHT, ScrollAnchor::Start);
        self.sync(ui, &frame);
    }

    pub(super) fn pin(&mut self, ui: &mut FretTester, at: u8) {
        self.pin = self.model.get(usize::from(at)).map(|row| row.id);
        let frame = self
            .axis
            .begin_frame(self.offset, LIST_HEIGHT, ScrollAnchor::Start);
        self.sync(ui, &frame);
    }

    pub(super) fn filter_cycle(
        &mut self,
        ui: &mut FretTester,
        mode: u8,
        observed: &mut Observations,
    ) {
        if self.model.is_empty() {
            let restored: Vec<Row> = (0..12)
                .map(|i| {
                    let id = self.next;
                    self.next += 1;
                    Row {
                        id,
                        size: 12.0 + f64::from(i % 5),
                    }
                })
                .collect();
            let sizes: Vec<f64> = restored.iter().map(|row| row.size).collect();
            let mut frame = self.axis.begin_frame(0.0, LIST_HEIGHT, ScrollAnchor::Start);
            self.axis
                .splice(0..0, BandInsert::Variable(&sizes), &mut frame)
                .unwrap();
            self.model = restored;
            self.offset = 0.0;
            self.sync(ui, &frame);
        }
        if self.pin.is_none() && self.model.len() >= 8 {
            // Pin an offscreen row when possible so persisted pins survive filter cycles.
            let visible = self.visible();
            self.pin = self
                .model
                .iter()
                .enumerate()
                .rev()
                .find(|(idx, _)| !visible.contains(idx))
                .map(|(_, row)| row.id)
                .or_else(|| self.model.last().map(|row| row.id));
        }

        if mode.is_multiple_of(2) {
            // Full A -> empty -> subset B -> full A cycle verifying anchor and pin stability.
            let saved_model = self.model.clone();
            let saved_offset = self.offset;
            let saved_pin = self.pin;
            let saved_visible = self.visible();

            let mut empty_frame =
                self.axis
                    .begin_frame(self.offset, LIST_HEIGHT, ScrollAnchor::Start);
            self.axis
                .splice(
                    0..self.model.len(),
                    BandInsert::Variable(&[]),
                    &mut empty_frame,
                )
                .unwrap();
            self.model.clear();
            self.offset = 0.0;
            self.pin = None;
            self.sync(ui, &empty_frame);
            assert_eq!(
                self.axis.total_size(),
                0.0,
                "empty filtered list kept non-zero extent"
            );
            assert_eq!(
                self.pool.slots().filter(|(k, _)| k.is_some()).count(),
                0,
                "empty filtered list kept bound slots"
            );
            ui.pump(std::time::Duration::from_millis(8)).unwrap();
            ui.assert_surface_invariants();

            let subset: Vec<Row> = saved_model
                .iter()
                .enumerate()
                .filter(|(idx, row)| idx % 2 == 0 || Some(row.id) == saved_pin)
                .map(|(_, row)| *row)
                .collect();
            let subset_sizes: Vec<f64> = subset.iter().map(|row| row.size).collect();
            let mut b_frame = self.axis.begin_frame(0.0, LIST_HEIGHT, ScrollAnchor::Start);
            self.axis
                .splice(0..0, BandInsert::Variable(&subset_sizes), &mut b_frame)
                .unwrap();
            self.model = subset;
            self.offset = 0.0;
            self.pin = saved_pin.filter(|id| self.model.iter().any(|row| row.id == *id));
            self.sync(ui, &b_frame);
            ui.pump(std::time::Duration::from_millis(8)).unwrap();
            ui.assert_surface_invariants();

            let full_sizes: Vec<f64> = saved_model.iter().map(|row| row.size).collect();
            let mut a_frame = self.axis.begin_frame(0.0, LIST_HEIGHT, ScrollAnchor::Start);
            self.axis
                .splice(
                    0..self.model.len(),
                    BandInsert::Variable(&full_sizes),
                    &mut a_frame,
                )
                .unwrap();
            self.model = saved_model;
            self.pin = saved_pin;
            self.offset = saved_offset.min(self.limit());
            let restore_frame =
                self.axis
                    .begin_frame(self.offset, LIST_HEIGHT, ScrollAnchor::Start);
            self.sync(ui, &restore_frame);
            assert_eq!(
                self.visible(),
                saved_visible,
                "A -> empty -> B -> A filter cycle drifted visible anchor rows"
            );
        } else if self.model.len() >= 8 {
            // Incremental filter keeping pinned row and restoring scroll anchor.
            let anchor = self.anchor();
            let filtered: Vec<Row> = self
                .model
                .iter()
                .enumerate()
                .filter(|(idx, row)| idx % 3 != 1 || Some(row.id) == self.pin)
                .map(|(_, row)| *row)
                .collect();
            let sizes: Vec<f64> = filtered.iter().map(|row| row.size).collect();
            let mut frame = self
                .axis
                .begin_frame(self.offset, LIST_HEIGHT, ScrollAnchor::Start);
            self.axis
                .splice(
                    0..self.model.len(),
                    BandInsert::Variable(&sizes),
                    &mut frame,
                )
                .unwrap();
            self.model = filtered;
            let _ = self.restore(anchor, 0);
            let settled_frame =
                self.axis
                    .begin_frame(self.offset, LIST_HEIGHT, ScrollAnchor::Start);
            self.sync(ui, &settled_frame);
        } else {
            let add_count = 12 - self.model.len();
            let added: Vec<Row> = (0..add_count)
                .map(|i| {
                    let id = self.next;
                    self.next += 1;
                    Row {
                        id,
                        size: 12.0 + ((i as u32) % 5) as f64,
                    }
                })
                .collect();
            let sizes: Vec<f64> = added.iter().map(|row| row.size).collect();
            let anchor = self.anchor();
            let mut frame = self
                .axis
                .begin_frame(self.offset, LIST_HEIGHT, ScrollAnchor::Start);
            let end = self.model.len();
            self.axis
                .splice(end..end, BandInsert::Variable(&sizes), &mut frame)
                .unwrap();
            self.model.extend(added);
            let _ = self.restore(anchor, end);
            let settled_frame =
                self.axis
                    .begin_frame(self.offset, LIST_HEIGHT, ScrollAnchor::Start);
            self.sync(ui, &settled_frame);
        }
        observed.virtual_filter_cycles += 1;
    }

    fn anchor(&self) -> Option<(u32, f64)> {
        let first = *self.visible().first()?;
        Some((self.model[first].id, self.offset - self.prefix(first)))
    }

    fn restore(&mut self, anchor: Option<(u32, f64)>, deleted_at: usize) -> bool {
        let previous = self.offset;
        self.offset = anchor
            .map_or(0.0, |(id, within)| {
                if let Some(index) = self.model.iter().position(|row| row.id == id) {
                    self.prefix(index) + within.min(self.model[index].size)
                } else {
                    self.prefix(deleted_at.min(self.model.len().saturating_sub(1)))
                }
            })
            .min(self.limit());
        self.offset != previous && anchor.is_some() && self.anchor() == anchor
    }

    fn prefix(&self, count: usize) -> f64 {
        self.model.iter().take(count).map(|row| row.size).sum()
    }

    fn limit(&self) -> f64 {
        (self.prefix(self.model.len()) - LIST_HEIGHT).max(0.0)
    }

    fn visible(&self) -> Vec<usize> {
        let mut start = 0.0;
        self.model
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                let visible = start < self.offset + LIST_HEIGHT && start + row.size > self.offset;
                start += row.size;
                visible.then_some(index)
            })
            .collect()
    }

    fn sync(&mut self, ui: &mut FretTester, frame: &fret_base::ScrollFrame) {
        let pins: Vec<_> = self
            .model
            .iter()
            .enumerate()
            .filter_map(|(i, row)| (Some(row.id) == self.pin).then_some(i))
            .collect();
        let plan = self.axis.plan(frame, OVERSCAN, &[], &pins);
        assert_eq!(
            plan.scroll_offset, self.offset,
            "variable row anchor jumped"
        );
        assert!(
            plan.visible.clone().eq(self.visible()),
            "axis visible slice disagrees with linear scan"
        );
        let window: Vec<_> = plan
            .indices()
            .map(|index| (index, [label("List", self.model[index].id).into()]))
            .collect();
        let content = node(ui, "list_content");
        let scroll = node(ui, "list");
        ui.tree
            .node_mut(content)
            .unwrap()
            .edit_style(|style| {
                style.width = Length::Px(164.0);
                style.height = Length::Px(self.axis.total_size() as f32);
                style.flex_shrink = 0.0;
            })
            .unwrap();
        self.pool
            .reconcile(
                &mut ui.tree,
                &mut ui.store,
                content,
                window
                    .iter()
                    .map(|(i, fields)| (self.model[*i].id, fields.as_slice())),
            )
            .unwrap();
        for (index, _) in window {
            let root = self.pool.row_mount(&self.model[index].id).unwrap().root();
            ui.tree
                .node_mut(root)
                .unwrap()
                .edit_style(|style| {
                    style.position = Position::Absolute;
                    style.inset.start = Length::Px(0.0);
                    style.inset.end = Length::Px(0.0);
                    style.overflow_anchor = OverflowAnchor::None;
                    style.inset.top = Length::Px(self.axis.prefix(index) as f32);
                    style.height = Length::Px(self.model[index].size as f32);
                })
                .unwrap();
        }
        ui.layout();
        let _ = ui
            .tree
            .set_scroll_offset(scroll, [0.0, plan.scroll_offset as f32]);
    }

    pub(super) fn check(&self, ui: &FretTester, observed: &mut Observations) {
        let visible = self.visible();
        let content = node(ui, "list_content");
        let scroll = node(ui, "list");
        assert_eq!(
            f64::from(ui.tree.scroll_offset(scroll)[1]),
            self.offset,
            "retained scroll offset lost its anchor"
        );
        let slots = pool_slots(ui, content, self.pool.slots());
        let resident = self.pool.resident_slots();
        assert_virtual_pool_bounds(
            slots.values().filter_map(|&key| key),
            visible.len(),
            OVERSCAN * 2,
            usize::from(self.pin.is_some()),
            resident,
            LIST_CAPACITY,
        );
        assert_eq!(slots.len(), resident, "list resident slot accounting");
        let window = visible
            .first()
            .zip(visible.last())
            .map_or(0..0, |(&first, &last)| {
                first.saturating_sub(OVERSCAN)..(last + 1 + OVERSCAN).min(self.model.len())
            });
        let offscreen_pin = self
            .pin
            .filter(|id| !self.model[window.clone()].iter().any(|row| row.id == *id));
        let expected = self.model[window]
            .iter()
            .map(|row| row.id)
            .chain(offscreen_pin);
        let scroll_rect = ui.tree.visual_bounds(scroll).unwrap();
        let mut bound = Vec::new();
        let mut slice = Vec::new();
        for &root in ui.tree.children(content) {
            if let Some(&id) = slots[&root] {
                bound.push(id);
                assert_eq!(
                    self.pool.row_mount(&id).unwrap().root(),
                    root,
                    "list key points at another slot"
                );
                assert!(
                    ui.tree.eligibility(root).is_painted(),
                    "bound list slot is parked"
                );
                let label_node = ui.tree.find_by_key(root, "list_label").unwrap();
                assert_eq!(
                    text(ui, label_node),
                    label("List", id),
                    "recycled list row label"
                );
                let bounds = ui.tree.visual_bounds(root).unwrap();
                if bounds.intersection(scroll_rect).is_some() {
                    let y = bounds.y - scroll_rect.y;
                    slice.push((id, y));
                }
            }
        }
        assert!(
            bound.iter().copied().eq(expected),
            "list bound keys differ from the window and pins: {bound:?}"
        );
        assert_eq!(slice.len(), visible.len(), "list visible rows: {slice:?}");
        for ((id, y), index) in slice.into_iter().zip(visible) {
            assert_eq!(id, self.model[index].id, "list visible row order");
            assert!(
                (f64::from(y) - (self.prefix(index) - self.offset)).abs() <= 0.001,
                "retained row moved relative to the anchor"
            );
        }
        observed.offscreen_list_pin |= offscreen_pin.is_some();
    }
}

fn pool_slots<'a, K>(
    ui: &FretTester,
    container: NodeId,
    slots: impl Iterator<Item = (Option<&'a K>, &'a MountedBlueprint)>,
) -> HashMap<NodeId, Option<&'a K>> {
    let mut roots = HashMap::new();
    for (key, mount) in slots {
        assert_mount_invariants(&ui.tree, mount);
        let root = mount.root();
        assert_eq!(
            ui.tree.parent(root),
            Some(container),
            "pool mount escaped its container"
        );
        assert!(
            roots.insert(root, key).is_none(),
            "duplicate resident pool root"
        );
        if key.is_none() {
            let eligibility = ui.tree.eligibility(root);
            assert!(
                !eligibility.is_painted()
                    && !eligibility.is_focus_eligible()
                    && !eligibility.is_a11y_projected(),
                "parked pool slot remained presented"
            );
        }
    }
    let children = ui.tree.children(container);
    assert_eq!(
        children.len(),
        roots.len(),
        "pool resident child accounting"
    );
    assert!(
        children.iter().all(|root| roots.contains_key(root)),
        "untracked child in a pool container"
    );
    roots
}

fn row_size(byte: u8) -> f64 {
    10.0 + f64::from(byte % 21)
}

struct InlineEditor {
    id: u32,
    node: NodeId,
    token: SlotToken,
    composing: bool,
}

#[derive(Clone, Copy)]
enum FocusResult {
    Revealed { id: u32, offscreen: bool },
    Cancelled(u32),
    Renamed,
}

pub(super) struct VirtualTree {
    control: ControlId,
    keys: Vec<u32>,
    next: u32,
    editor: Option<InlineEditor>,
    active_key: Option<u32>,
    focus_result: Option<FocusResult>,
}

impl VirtualTree {
    pub(super) fn new(ui: &mut FretTester) -> Self {
        let source = r#"@fret(1)

template TreeLine {
    state row_key: String = ""
    state label: String = ""
    box &tree_item @part(item) {
        key: "tree_item"
        width: 164px
        height: 20px
        text {
            key: "tree_label"
            text: label
            width: 90px
            font-size: 12px
        }
        text_input &tree_editor @part(input) {
            width: 70px
            height: 20px
            font-size: 12px
        }
    }
}
"#;
        let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
        let control = ui.base.control(node(ui, "outline")).unwrap();
        let outline = Self {
            control,
            keys: (0..18).collect(),
            next: 18,
            editor: None,
            active_key: None,
            focus_result: None,
        };
        outline.publish(ui, None);
        ui.with_mount(|tree, store, base, mount| {
            base.set_tree_view_skin(
                tree,
                store,
                mount,
                control,
                TreeViewSkin::new(module, "TreeLine", TREE_CAPACITY).with_overscan(OVERSCAN),
            )
            .unwrap();
        })
        .unwrap();
        ui.layout();
        outline.refresh(ui);
        outline
    }

    fn view<'a>(&self, ui: &'a FretTester) -> &'a TreeView {
        ui.base.tree_view(self.control).unwrap()
    }

    pub(super) fn editing(&self) -> bool {
        self.editor.is_some()
    }

    pub(super) fn sync_primary_focus(&mut self, ui: &FretTester) {
        let view = self.view(ui);
        let key = view.pending_focus_key(SeatId::PRIMARY).or_else(|| {
            let active = ui
                .tree
                .semantic_node(node(ui, "outline"))
                .and_then(|sem| sem.active_descendant);
            active
                .or_else(|| ui.tree.focused())
                .and_then(|target| view.row_key(target))
        });
        if let Some(key) = key
            && let Some(&id) = self.keys.iter().find(|&&id| row_key(id) == *key)
        {
            self.active_key = Some(id);
        }
    }

    fn publish(&self, ui: &mut FretTester, disabled: Option<u32>) {
        ui.base
            .set_tree_view_rows(
                &mut ui.tree,
                &mut ui.store,
                self.control,
                self.keys.iter().map(|&id| {
                    let mut row = TreeRow::new(row_key(id), label("Tree", id));
                    row.disabled = Some(id) == disabled;
                    row
                }),
            )
            .unwrap();
    }

    fn refresh(&self, ui: &mut FretTester) {
        ui.base
            .refresh_tree_view(&mut ui.tree, &mut ui.store, self.control)
            .unwrap();
    }

    pub(super) fn change(&mut self, ui: &mut FretTester, at: u8, insert: bool) {
        let index = usize::from(at) % self.keys.len();
        if insert && self.keys.len() < 32 {
            self.keys.insert(index, self.next);
            self.next += 1;
        } else if !insert
            && self.keys.len() > 9
            && !self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.id == self.keys[index])
        {
            let removed = self.keys.remove(index);
            if self.active_key == Some(removed) {
                self.active_key = Some(self.keys[index.saturating_sub(1)]);
            }
        } else {
            return;
        }
        self.publish(ui, None);
    }

    pub(super) fn scroll(&mut self, ui: &mut FretTester, offset: u8, observed: &mut Observations) {
        let view = self.view(ui);
        let previous: Vec<_> = view
            .mounted_rows()
            .map(|(key, item)| (key.clone(), item, view.slot_token(key).unwrap()))
            .collect();
        self.scroll_to(ui, f32::from(offset) * 5.0);
        let view = self.view(ui);
        let entered = view
            .mounted_rows()
            .filter(|(key, _)| !previous.iter().any(|(old, ..)| old == *key))
            .count();
        let mut reused = 0;
        for (key, node, token) in &previous {
            let current = view.row_key(*node);
            if current == Some(key) {
                assert_eq!(
                    view.slot_token(key),
                    Some(*token),
                    "surviving row was rebound"
                );
            } else {
                assert!(
                    !view.accepts_slot_token(*token),
                    "retired row token still resolves"
                );
                if let Some(current) = current {
                    assert_eq!(view.slot_token(current).unwrap().slot, token.slot);
                    reused += 1;
                }
            }
        }
        // When the new window cannot fit in spare slots, previously bound slots must be reused.
        assert!(
            reused >= entered.saturating_sub(TREE_CAPACITY - previous.len()),
            "tree row pool did not reuse its slots"
        );
        observed.ime_row_reuse |=
            reused > 0 && self.editor.as_ref().is_some_and(|editor| editor.composing);
    }

    fn scroll_to(&self, ui: &mut FretTester, offset: f32) {
        let viewport = node(ui, "outline_scroll");
        let offset = offset.min(self.keys.len() as f32 * ROW_HEIGHT - TREE_HEIGHT);
        let _ = ui.tree.set_scroll_offset(viewport, [0.0, offset]);
        self.refresh(ui);
        assert_eq!(
            ui.tree.scroll_offset(viewport)[1],
            offset,
            "tree viewport did not scroll to the requested offset"
        );
    }

    pub(super) fn focus(
        &mut self,
        ui: &mut FretTester,
        at: u8,
        cancel: bool,
        observed: &mut Observations,
    ) {
        if self.editing() {
            return;
        }
        let mut index = usize::from(at) % self.keys.len();
        if cancel {
            let active = self.active_key.unwrap_or(self.keys[0]);
            let view = self.view(ui);
            // Use a key that is offscreen and distinct from the existing active descendant.
            index = (index..self.keys.len())
                .chain(0..index)
                .find(|&index| {
                    let id = self.keys[index];
                    id != active && view.row_node(&row_key(id)).is_none()
                })
                .expect("an offscreen inactive key");
        }
        let id = self.keys[index];
        let key = row_key(id);
        let before = self.view(ui).row_node(&key);
        let surface = ui.root();
        if !ui
            .base
            .focus_tree_item(&mut ui.tree, surface, self.control, &key, SeatId::PRIMARY)
        {
            return;
        }
        assert_eq!(
            self.view(ui).row_node(&key),
            before,
            "focus request resolved before the slot was bound"
        );
        assert_eq!(
            self.view(ui).pending_focus_key(SeatId::PRIMARY),
            Some(&key),
            "tree focus request was never queued"
        );
        let offscreen = before.is_none();
        observed.pending_offscreen_focus += usize::from(offscreen);
        if cancel {
            assert!(offscreen, "cancellation requires an offscreen request");
            self.publish(ui, Some(id));
            assert_eq!(
                self.view(ui).pending_focus_key(SeatId::PRIMARY),
                None,
                "disabled row kept a pending focus request"
            );
            self.publish(ui, None);
            self.scroll_to(ui, index as f32 * ROW_HEIGHT);
        } else {
            self.refresh(ui);
            if offscreen {
                ui.layout();
                self.refresh(ui);
            }
            assert_eq!(
                self.view(ui).pending_focus_key(SeatId::PRIMARY),
                None,
                "bound row kept a pending focus request"
            );
            self.active_key = Some(id);
        }
        self.focus_result = Some(if cancel {
            FocusResult::Cancelled(id)
        } else {
            FocusResult::Revealed { id, offscreen }
        });
    }

    pub(super) fn rename(&mut self, ui: &mut FretTester, at: u8, observed: &mut Observations) {
        if self.editing() {
            return;
        }
        self.focus(ui, at, false, observed);
        let Some(FocusResult::Revealed { id, .. }) = self.focus_result.take() else {
            return;
        };
        // Reveal can bind a recycled slot whose layout still belongs to its old key.
        ui.layout();
        assert!(
            ui.dispatch(key(KeyCode::Function(2))).consumed,
            "tree inline rename shortcut"
        );
        let node = ui.tree.focused().unwrap();
        let token = self.view(ui).slot_token(&row_key(id)).unwrap();
        self.editor = Some(InlineEditor {
            id,
            node,
            token,
            composing: false,
        });
    }

    pub(super) fn preedit(&mut self, ui: &mut FretTester, observed: &mut Observations) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        assert!(
            ui.dispatch(InputEvent::ImePreedit {
                text: PREEDIT.into(),
                selection_utf16: None
            })
            .consumed,
            "Chinese preedit was dropped"
        );
        editor.composing = true;
        assert_preedit(ui, editor.node);
        observed.ime_preedit = true;
    }

    pub(super) fn cancel_ime(&mut self, ui: &mut FretTester, observed: &mut Observations) {
        let Some(editor) = self.editor.as_mut().filter(|editor| editor.composing) else {
            return;
        };
        assert!(
            ui.dispatch(key(KeyCode::Escape)).consumed,
            "IME cancellation was dropped"
        );
        assert!(
            ui.tree.marked_range_utf16(editor.node).is_none(),
            "cancelled IME mark survived"
        );
        editor.composing = false;
        observed.ime_cancelled = true;
    }

    pub(super) fn commit(&mut self, ui: &mut FretTester, observed: &mut Observations) {
        let Some(editor) = self.editor.take() else {
            return;
        };
        let length = ui
            .tree
            .text_edit(editor.node)
            .unwrap()
            .draft()
            .encode_utf16()
            .count();
        if !editor.composing {
            let _ = ui.tree.set_text_selection_utf16(editor.node, [0, length]);
        }
        assert!(
            ui.dispatch(InputEvent::TextCommit("树".into())).consumed,
            "IME commit was dropped"
        );
        assert!(
            ui.tree.marked_range_utf16(editor.node).is_none(),
            "committed IME mark survived"
        );
        if editor.composing {
            let stroke = KeyStroke::logical(KeyCode::Enter, Default::default());
            let confirm = ui.dispatch(InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            });
            assert!(confirm.ime_owned && confirm.consumed);
            assert_eq!(ui.tree.focused(), Some(editor.node));
            assert!(ui.dispatch(InputEvent::KeyUp { stroke }).ime_owned);
        }
        assert!(
            ui.dispatch(key(KeyCode::Enter)).consumed,
            "inline rename was not submitted"
        );
        let actions = ui.take_output().actions;
        let name = row_key(editor.id);
        assert!(actions.iter().any(|action| matches!(action, UiAction::Trigger {
            source, payload: Some(UiValue::Object(fields)), ..
        } if *source == editor.node && fields.get("key").and_then(UiValue::as_str) == Some(name.as_str())
            && fields.get("label").and_then(UiValue::as_str).is_some_and(|label| label.contains('树')))), "IME commit was routed to the wrong logical row");
        observed.ime_committed |= editor.composing;
        self.focus_result = Some(FocusResult::Renamed);
    }

    pub(super) fn check(&mut self, ui: &FretTester, observed: &mut Observations) {
        let root = node(ui, "outline");
        let viewport = node(ui, "outline_scroll");
        let offset = ui.tree.scroll_offset(viewport)[1];
        let viewport = ui.tree.visual_bounds(viewport).unwrap();
        assert_eq!(viewport.height, TREE_HEIGHT, "tree viewport height");
        let view = self.view(ui);
        let active = ui.tree.semantic_node(root).unwrap().active_descendant;
        let expected: Vec<_> = self.keys.iter().copied().map(row_key).collect();
        assert!(view.visible_keys().eq(&expected), "tree logical keys/order");
        let visible = (offset / ROW_HEIGHT).floor() as usize
            ..(((offset + TREE_HEIGHT) / ROW_HEIGHT).ceil() as usize).min(expected.len());
        let window =
            visible.start.saturating_sub(OVERSCAN)..(visible.end + OVERSCAN).min(expected.len());
        let pinned = self.editor.as_ref().map(|editor| row_key(editor.id));
        let [canvas] = ui.tree.children(node(ui, "outline_content")) else {
            panic!("tree rows must share one canvas");
        };
        let slots = pool_slots(ui, *canvas, view.row_slots());
        assert_virtual_pool_bounds(
            slots.values().filter_map(|&key| key),
            visible.len(),
            OVERSCAN * 2,
            usize::from(self.editing()),
            view.resident_slots(),
            TREE_CAPACITY,
        );
        assert_eq!(
            slots.len(),
            view.resident_slots(),
            "tree resident slot accounting"
        );
        assert_eq!(
            slots.values().flatten().count(),
            view.mounted_rows().count(),
            "tree part map does not match the bound slots"
        );
        let mut bound = Vec::new();
        let mut actual = Vec::new();
        for &slot in ui.tree.children(*canvas) {
            let Some(key) = slots[&slot] else { continue };
            bound.push(key);
            assert_eq!(
                view.row_mount(key).unwrap().root(),
                slot,
                "tree key points at another slot"
            );
            let item = view.row_node(key).expect("bound tree item");
            assert_eq!(
                ui.tree.find_by_key(slot, "tree_item"),
                Some(item),
                "tree item points at another slot"
            );
            assert_eq!(
                view.row_key(item),
                Some(key),
                "tree item has a stale reverse binding"
            );
            assert!(
                ui.tree.eligibility(slot).is_painted(),
                "bound tree slot is parked"
            );
            let bounds = ui.tree.local_bounds(slot).unwrap();
            let position = bounds.y;
            assert_eq!(bounds.width, 164.0, "tree slot collapsed horizontally");
            let label_node = ui.tree.find_by_key(item, "tree_label").unwrap();
            let index = expected
                .iter()
                .position(|expected| expected == key)
                .expect("bound unknown tree key");
            assert_eq!(
                position,
                index as f32 * ROW_HEIGHT,
                "tree slot at the wrong offset"
            );
            assert_eq!(
                text(ui, label_node),
                label("Tree", self.keys[index]),
                "stale tree row label"
            );
            let visual = ui.tree.visual_bounds(slot).unwrap();
            if visual.intersection(viewport).is_some() {
                actual.push(key);
            }
        }
        let expected_bound = expected.iter().enumerate().filter_map(|(index, key)| {
            (window.contains(&index) || pinned.as_ref() == Some(key)).then_some(key)
        });
        assert!(
            bound.iter().copied().eq(expected_bound),
            "tree bound keys differ from the window and pins: {bound:?}"
        );
        assert_eq!(
            actual,
            expected[visible].iter().collect::<Vec<_>>(),
            "tree visible rows and order"
        );
        let active_key = row_key(self.active_key.unwrap_or(self.keys[0]));
        assert_eq!(
            active,
            view.row_node(&active_key),
            "tree active descendant resolved the wrong row"
        );
        if let Some(editor) = &self.editor {
            let key = row_key(editor.id);
            assert_eq!(
                ui.tree.focused(),
                Some(editor.node),
                "inline editor lost focus"
            );
            assert_eq!(
                view.slot_token(&key),
                Some(editor.token),
                "inline editor's pinned slot was recycled"
            );
            assert_eq!(
                view.row_key(editor.node),
                Some(&key),
                "inline editor changed logical key"
            );
            assert!(ui.tree.is_text_editing(editor.node));
            if editor.composing {
                assert_preedit(ui, editor.node);
            } else {
                assert_eq!(
                    ui.tree.marked_range_utf16(editor.node),
                    None,
                    "unexpected IME mark"
                );
            }
            assert_eq!(
                active,
                view.row_node(&key),
                "inline editor lost its semantic active descendant"
            );
        }
        if let Some(result) = self.focus_result.take() {
            assert_eq!(
                ui.tree.focused(),
                Some(root),
                "expected keyboard focus on the tree container"
            );
            match result {
                FocusResult::Revealed { id, offscreen } => {
                    assert_eq!(
                        active,
                        Some(view.row_node(&row_key(id)).unwrap()),
                        "offscreen focus revealed the wrong key"
                    );
                    observed.revealed_offscreen_focus += usize::from(offscreen);
                }
                FocusResult::Cancelled(id) => {
                    assert_ne!(
                        active,
                        Some(view.row_node(&row_key(id)).unwrap()),
                        "cancelled focus reused a row slot"
                    );
                    observed.cancelled_offscreen_focus += 1;
                }
                FocusResult::Renamed => {}
            }
        }
    }
}

fn assert_preedit(ui: &FretTester, editor: NodeId) {
    let marked = ui
        .tree
        .marked_range_utf16(editor)
        .expect("preedit has no marked text");
    assert_eq!(
        ui.tree.text_for_range_utf16(editor, marked),
        Some(PREEDIT),
        "IME marked text changed"
    );
}

fn row_key(id: u32) -> RowKey {
    format!("row-{id}").into()
}

fn label(prefix: &str, id: u32) -> String {
    format!("{prefix} {id}")
}

fn text(ui: &FretTester, node: NodeId) -> &str {
    match ui.tree.kind(node) {
        Some(NodeKind::Text(text)) => text,
        _ => panic!("a bound row is missing its text node"),
    }
}
