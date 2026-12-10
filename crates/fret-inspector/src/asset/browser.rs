use std::{collections::HashMap, iter::successors, ops::Range, sync::Arc};

use fret_base::{ScrollAlign, ScrollAnchor, SizeModel, VirtualAxis};
use fret_core::{
    CollectionTopology, FocusMode, InputEvent, InputResponse, ItemEligibility, KeyCode, Modifiers,
    NavDirection, NodeId, OccupantId, PointerButton, PointerId, PseudoState, SeatId, SeatStamp,
    SelectionCore, SelectionDelta, UiTree,
    behaviors::{Interaction, SelectionMode, SelectionOp},
    input::{ControlKeys, InputDeviceId, InputRoutingVerdict, PointerCapture},
    layout::Length,
    semantics::{ControlSemantics, SemanticsActions, SemanticsRole},
};
use fret_data::{
    DataStore, UiValue, ValueKey,
    patch::{
        MountedBlueprint, VirtualAdapterError, VirtualAxis as AdapterAxis, VirtualAxisSize,
        VirtualAxisWindow, VirtualKeyOracle, VirtualRevision, VirtualWindowItem,
        VirtualWindowSnapshot,
    },
    reflect::SmolStr,
};
use fret_render::Rect;

use super::{AssetId, AssetPickerError};

#[derive(Debug)]
pub(super) struct Browser {
    pub(super) selection: SelectionCore<AssetId>,
    visible: Arc<AssetOrder>,
    delta: SelectionDelta<AssetId>,
    root: NodeId,
    content: NodeId,
    row_height: f32,
    revision: Option<VirtualRevision>,
    window: Option<BrowserWindow>,
    rows: Vec<(OccupantId, AssetId)>,
    active: HashMap<SeatStamp, AssetId>,
    pressed: HashMap<(InputDeviceId, PointerId), (SeatStamp, OccupantId)>,
    drag: Option<Marquee>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct BrowserWindow {
    visible: Range<usize>,
    realized: Range<usize>,
}

#[derive(Debug, Clone, Copy)]
struct Marquee {
    pointer: PointerId,
    seat: SeatId,
    start: [f32; 2],
    start_scroll_y: f32,
    point: [f32; 2],
    toggle: bool,
}

#[derive(Debug, Default)]
struct AssetOrder {
    keys: Vec<AssetId>,
    labels: Vec<SmolStr>,
    indices: HashMap<AssetId, usize>,
}

#[derive(Debug)]
struct WindowKeys {
    revision: VirtualRevision,
    order: Arc<AssetOrder>,
}

impl VirtualKeyOracle for WindowKeys {
    fn revision(&self) -> VirtualRevision {
        self.revision
    }

    fn key_at(
        &self,
        revision: VirtualRevision,
        axis: AdapterAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        if revision != self.revision {
            return Err(VirtualAdapterError::StaleRevision);
        }
        Ok((axis == AdapterAxis::Row)
            .then(|| self.order.keys.get(index))
            .flatten()
            .map(|id| ValueKey::U64(id.0)))
    }

    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: AdapterAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        if revision != self.revision {
            return Err(VirtualAdapterError::StaleRevision);
        }
        Ok(match (axis, key) {
            (AdapterAxis::Row, ValueKey::U64(id)) => self.order.indices.get(&AssetId(*id)).copied(),
            _ => None,
        })
    }
}

struct Assets<'a> {
    order: &'a AssetOrder,
    exists: Option<&'a dyn Fn(AssetId) -> bool>,
}

impl CollectionTopology<AssetId> for Assets<'_> {
    fn eligibility(&self, id: &AssetId) -> ItemEligibility {
        if self.exists.is_some_and(|exists| !exists(*id)) {
            ItemEligibility::empty()
        } else if self.order.indices.contains_key(id) {
            ItemEligibility::all()
        } else if self.exists.is_some() {
            ItemEligibility::EXISTS
        } else {
            ItemEligibility::empty()
        }
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a AssetId>
    where
        AssetId: 'a,
    {
        self.order.keys.iter()
    }

    fn presentation_index(&self, id: &AssetId) -> Option<usize> {
        self.order.indices.get(id).copied()
    }
}

impl Marquee {
    fn bounds(self) -> Rect {
        let [x0, y0] = self.start;
        let [x1, y1] = self.point;
        Rect::new(x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs())
    }
}

impl Browser {
    pub(super) fn attach(
        tree: &mut UiTree,
        mount: &MountedBlueprint,
        root: NodeId,
        row_height: f32,
    ) -> Result<Self, AssetPickerError> {
        if !tree.scroll_axes(root)[1] || !row_height.is_finite() || row_height <= 0.0 {
            return Err(AssetPickerError::Part {
                part: "results",
                requirement: "must be a vertical scroll viewport with positive row height",
            });
        }
        let mut contents = tree
            .children(root)
            .iter()
            .copied()
            .filter(|&node| mount.part(node) == Some("result_rows"));
        let content = contents
            .next()
            .filter(|_| contents.next().is_none())
            .ok_or(AssetPickerError::Part {
                part: "results",
                requirement: "must contain one result_rows part",
            })?;
        tree.set_control_focus_mode(root, Some(FocusMode::All));
        tree.set_control_keys(
            root,
            ControlKeys::VERTICAL
                | ControlKeys::EDGES
                | ControlKeys::PAGE
                | ControlKeys::ENTER
                | ControlKeys::SPACE,
        );
        Ok(Self {
            selection: SelectionCore::new(SelectionMode::Multiple),
            visible: Arc::default(),
            delta: SelectionDelta::default(),
            root,
            content,
            row_height,
            revision: None,
            window: None,
            rows: Vec::new(),
            active: HashMap::new(),
            pressed: HashMap::new(),
            drag: None,
        })
    }

    pub(super) fn is_live(&self, tree: &UiTree, mount: &MountedBlueprint) -> bool {
        mount.part(self.content) == Some("result_rows")
            && tree.parent(self.content) == Some(self.root)
    }

    fn axis(&self) -> VirtualAxis {
        VirtualAxis::new(
            self.count(),
            1,
            SizeModel::Uniform(f64::from(self.row_height)),
        )
        .expect("positive, finite browser row height")
    }

    pub(super) fn row_height(&self) -> f32 {
        self.row_height
    }

    pub(super) fn count(&self) -> usize {
        self.visible.keys.len()
    }

    pub(super) fn row(&self, tree: &UiTree, id: AssetId) -> Option<NodeId> {
        self.rows(tree)
            .find_map(|(node, key)| (key == id).then_some(node))
    }

    pub(super) fn rows<'a>(
        &'a self,
        tree: &'a UiTree,
    ) -> impl Iterator<Item = (NodeId, AssetId)> + 'a {
        self.rows.iter().filter_map(|&(occupant, id)| {
            (occupant.is_live_in(tree) && tree.parent(occupant.node) == Some(self.content))
                .then_some((occupant.node, id))
        })
    }

    fn row_id(&self, tree: &UiTree, node: NodeId) -> Option<AssetId> {
        self.rows(tree)
            .find_map(|(row, id)| (row == node).then_some(id))
    }

    fn extent(&self, tree: &UiTree) -> f64 {
        tree.scroll_viewport_rect(self.root)
            .map(|rect| rect.height)
            .filter(|&size| size > 0.0)
            .or_else(|| match tree.style(self.root)?.height {
                Length::Px(height) if height > 0.0 => Some(height),
                _ => None,
            })
            .map_or(f64::from(self.row_height), f64::from)
    }

    pub(super) fn stage_window(
        &mut self,
        tree: &UiTree,
        mount: &mut MountedBlueprint,
        adapter: &str,
    ) -> Result<Option<BrowserWindow>, VirtualAdapterError> {
        let axis = self.axis();
        let frame = axis.begin_frame(
            f64::from(tree.scroll_offset(self.root)[1]),
            self.extent(tree),
            ScrollAnchor::Start,
        );
        let (capacity, overscan) = mount
            .virtual_row_budget(self.content, adapter)
            .ok_or(VirtualAdapterError::InvalidWindow)?;
        let plan = axis
            .plan_budgeted(&frame, overscan, &[], &[], capacity)
            .map_err(|_| VirtualAdapterError::Capacity)?;
        let window = BrowserWindow {
            visible: plan.visible,
            realized: plan.window,
        };
        if self.window.as_ref() == Some(&window) {
            return Ok(None);
        }
        let revision = if let Some(previous) = self.revision {
            VirtualRevision {
                generation: previous.generation,
                revision: previous
                    .revision
                    .checked_add(1)
                    .ok_or(VirtualAdapterError::StaleRevision)?,
            }
        } else {
            let last = mount
                .virtual_adapter_revision(adapter)
                .map_or(0, |stamp| stamp.generation);
            VirtualRevision {
                generation: last
                    .checked_add(1)
                    .ok_or(VirtualAdapterError::StaleRevision)?,
                revision: 1,
            }
        };
        let keys = Arc::new(WindowKeys {
            revision,
            order: Arc::clone(&self.visible),
        });
        let rows = VirtualAxisWindow {
            count: self.count(),
            visible: window.visible.clone(),
            sticky: Vec::new(),
            pinned: Vec::new(),
            sizes: VirtualAxisSize::Fixed(self.row_height),
        };
        let values = window.realized.clone().map(|index| VirtualWindowItem {
            row: index,
            column: None,
            value: UiValue::Object(Arc::new(
                [
                    ("id".into(), self.visible.keys[index].0.into()),
                    ("label".into(), self.visible.labels[index].clone().into()),
                    (
                        "offset".into(),
                        UiValue::Length(Length::Px(axis.prefix(index) as f32)),
                    ),
                    (
                        "height".into(),
                        UiValue::Length(Length::Px(self.row_height)),
                    ),
                ]
                .into(),
            )),
            fields: Vec::new(),
        });
        mount.set_virtual_adapter(
            adapter,
            VirtualWindowSnapshot::new(revision, keys, rows, None, values)?,
        )?;
        self.revision = Some(revision);
        Ok(Some(window))
    }

    pub(super) fn retain_window(
        &mut self,
        tree: &UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        window: BrowserWindow,
    ) -> Result<(), AssetPickerError> {
        self.rows.clear();
        for &node in tree.children(self.content) {
            if mount.part(node) != Some("item") {
                continue;
            }
            let Some((id, occupant)) = mount
                .active_prop(store, node, "item-key")
                .as_ref()
                .and_then(UiValue::as_str)
                .and_then(AssetId::from_key)
                .zip(tree.occupant_id(node))
            else {
                self.rows.clear();
                return Err(VirtualAdapterError::InvalidKey.into());
            };
            self.rows.push((occupant, id));
        }
        if !self
            .rows
            .iter()
            .map(|&(_, id)| id)
            .eq(self.visible.keys[window.realized.clone()].iter().copied())
        {
            self.rows.clear();
            return Err(VirtualAdapterError::MissingItem.into());
        }
        self.window = Some(window);
        Ok(())
    }

    pub(super) fn update_inventory(
        &mut self,
        tree: &mut UiTree,
        entries: Vec<(AssetId, SmolStr)>,
        exists: impl Fn(AssetId) -> bool,
    ) {
        let unchanged = self
            .visible
            .keys
            .iter()
            .copied()
            .zip(&self.visible.labels)
            .eq(entries.iter().map(|(id, label)| (*id, label)));
        let previous = if !unchanged {
            self.pressed.clear();
            self.cancel_marquee(tree);
            let (keys, labels): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
            let indices = keys
                .iter()
                .enumerate()
                .map(|(index, &id)| (id, index))
                .collect();
            self.window = None;
            Some(std::mem::replace(
                &mut self.visible,
                Arc::new(AssetOrder {
                    keys,
                    labels,
                    indices,
                }),
            ))
        } else {
            None
        };
        self.active.retain(|stamp, id| {
            tree.is_seat_stamp_live(*stamp) && self.visible.indices.contains_key(id)
        });
        self.selection.retain_with_topology(
            &Assets {
                order: previous.as_deref().unwrap_or(&self.visible),
                exists: None,
            },
            &Assets {
                order: &self.visible,
                exists: Some(&exists),
            },
            &mut self.delta,
            |_, _| true,
        );
    }

    pub(super) fn click(&mut self, id: AssetId, seat: SeatId, modifiers: Modifiers) {
        let visible = Assets {
            order: &self.visible,
            exists: None,
        };
        if modifiers.shift
            && let Some(cursor) = self
                .selection
                .reanchor_with_topology(seat, &visible, &visible)
        {
            self.selection.set_cursor(seat, cursor);
        }
        self.selection
            .select_with_modifiers(seat, &id, modifiers, &visible, &mut self.delta);
    }

    pub(super) fn activate(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        seat: SeatId,
        node: NodeId,
    ) -> Option<AssetId> {
        let id = self.row_id(tree, node)?;
        if !tree.can_interact_for_seat(surface, seat, node, Interaction::Activate) {
            return None;
        }
        self.active.insert(tree.seat_stamp(seat), id);
        Some(id)
    }

    pub(super) fn route(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> Option<AssetId> {
        let seat = response.seat;
        let stamp = tree.seat_stamp(seat);
        let row = |tree: &UiTree| {
            response.target.and_then(|node| {
                ancestors(tree, node)
                    .take_while(|&node| node != self.root)
                    .find(|&node| self.row_id(tree, node).is_some())
            })
        };
        let handled = match event {
            InputEvent::PointerDown {
                id,
                button: PointerButton::Primary,
                ..
            } => {
                let pointer = (response.pointer_device, *id);
                let target = row(tree)
                    .filter(|&node| {
                        tree.can_interact_for_seat(surface, seat, node, Interaction::Pointer)
                    })
                    .and_then(|node| tree.occupant_id(node));
                self.pressed.remove(&pointer);
                if let Some(occupant) = target {
                    self.pressed.insert(pointer, (stamp, occupant));
                    let _ = tree.set_focus_for_seat(surface, seat, self.root);
                }
                target.is_some()
            }
            InputEvent::PointerUp {
                id,
                button: PointerButton::Primary,
                ..
            } => {
                let target = row(tree);
                let pressed = self.pressed.remove(&(response.pointer_device, *id));
                if let Some((owner, occupant)) = pressed
                    && owner == stamp
                    && occupant.is_live_in(tree)
                    && target == Some(occupant.node)
                    && let Some(id) = self.activate(tree, surface, seat, occupant.node)
                {
                    self.click(id, seat, tree.input_modifiers());
                }
                pressed.is_some()
            }
            InputEvent::PointerCancel { id } => self
                .pressed
                .remove(&(response.pointer_device, *id))
                .is_some(),
            InputEvent::WindowFocus(false) | InputEvent::Cancel { .. } => {
                self.pressed.clear();
                false
            }
            _ if !response.ime_owned
                && tree.focused_for_seat(seat) == Some(self.root)
                && tree.can_interact_for_seat(surface, seat, self.root, Interaction::Activate) =>
            {
                let (key, modifiers, repeat) = match event {
                    InputEvent::KeyDown { stroke, repeat } if !stroke.modifiers.shortcut() => {
                        (stroke.key.clone(), stroke.modifiers, *repeat)
                    }
                    InputEvent::Navigate { direction, .. } => {
                        (KeyCode::Arrow(*direction), Modifiers::default(), false)
                    }
                    InputEvent::Confirm { .. }
                    | InputEvent::GamepadButton {
                        button: KeyCode::GamepadSouth,
                        pressed: true,
                        repeat: false,
                        ..
                    } => (KeyCode::GamepadSouth, Modifiers::default(), false),
                    _ => return None,
                };
                let current = self
                    .active
                    .get(&stamp)
                    .and_then(|id| self.visible.indices.get(id).copied());
                let count = self.count();
                if count == 0 {
                    return None;
                }
                let page = (self.extent(tree) / f64::from(self.row_height))
                    .floor()
                    .max(1.0) as usize;
                let index = match key {
                    KeyCode::Enter
                    | KeyCode::NumpadEnter
                    | KeyCode::Space
                    | KeyCode::GamepadSouth
                        if !repeat =>
                    {
                        let pick = self.visible.keys[current.unwrap_or(0)];
                        if self.row(tree, pick).is_some_and(|node| {
                            tree.can_interact_for_seat(surface, seat, node, Interaction::Activate)
                        }) {
                            response.consumed = true;
                            response.verdict = InputRoutingVerdict::ConsumedByUi;
                            return Some(pick);
                        }
                        return None;
                    }
                    KeyCode::Home => 0,
                    KeyCode::End => count - 1,
                    KeyCode::Arrow(NavDirection::Up) => {
                        current.map_or(0, |index| index.saturating_sub(1))
                    }
                    KeyCode::Arrow(NavDirection::Down) => {
                        current.map_or(0, |index| index + 1).min(count - 1)
                    }
                    KeyCode::PageUp => current.unwrap_or(0).saturating_sub(page),
                    KeyCode::PageDown => current.unwrap_or(0).saturating_add(page).min(count - 1),
                    _ => return None,
                };
                let id = self.visible.keys[index];
                self.active.insert(stamp, id);
                if modifiers.shift {
                    self.click(id, seat, modifiers);
                }
                let [x, y] = tree.scroll_offset(self.root);
                if let Some(offset) = self.axis().scroll_to_index(
                    index,
                    ScrollAlign::Nearest,
                    f64::from(y),
                    self.extent(tree),
                ) {
                    let _ = tree.set_scroll_offset_for_reveal(self.root, [x, offset as f32]);
                }
                true
            }
            _ => false,
        };
        if handled {
            response.consumed = true;
            response.verdict = InputRoutingVerdict::ConsumedByUi;
        }
        None
    }

    pub(super) fn marquee(&self) -> Option<Rect> {
        self.drag.map(Marquee::bounds)
    }

    pub(super) fn has_capture(&self, tree: &UiTree) -> bool {
        self.drag.is_some_and(|drag| {
            tree.pointer_capture(drag.pointer)
                .is_some_and(|capture| capture.target == self.root)
        })
    }

    pub(super) fn cancel_marquee(&mut self, tree: &mut UiTree) {
        if let Some(drag) = self.drag.take() {
            let _ = tree.release_pointer_capture(drag.pointer, self.root);
        }
    }

    pub(super) fn route_marquee(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        event: &InputEvent,
        target: Option<NodeId>,
        captured: bool,
    ) -> bool {
        if let Some(mut drag) = self.drag {
            let matches_pointer = |id| drag.pointer == id;
            return match *event {
                InputEvent::PointerUp {
                    id,
                    point,
                    button: PointerButton::Primary,
                } if captured && matches_pointer(id) => {
                    drag.point = point;
                    self.cancel_marquee(tree);
                    self.finish_marquee(tree, surface, drag);
                    true
                }
                _ if !self.has_capture(tree) => {
                    self.drag = None;
                    captured
                }
                InputEvent::PointerMove { id, point, .. } if matches_pointer(id) => {
                    drag.point = point;
                    self.drag = Some(drag);
                    true
                }
                _ => false,
            };
        }

        let InputEvent::PointerDown {
            id,
            point,
            button: PointerButton::Primary,
        } = *event
        else {
            return false;
        };
        if !matches!(id, PointerId::Mouse | PointerId::Pen(_))
            || !self
                .viewport_bounds(tree)
                .is_some_and(|bounds| bounds.contains(point[0], point[1]))
            || !target.is_some_and(|node| self.is_blank(tree, node))
            || !tree.capture_pointer(PointerCapture {
                id,
                target: self.root,
                button: PointerButton::Primary,
                pointer_lock: false,
                cancel_on_escape: true,
            })
        {
            return false;
        }
        let seat = tree.seat_for_input(event, fret_core::InputDeviceId::DEFAULT);
        let _ = tree.set_focus_for_seat(surface, seat, self.root);
        self.drag = Some(Marquee {
            pointer: id,
            seat,
            start: point,
            start_scroll_y: tree.scroll_offset(self.root)[1],
            point,
            toggle: toggle_modifier(tree.input_modifiers()),
        });
        true
    }

    fn is_blank(&self, tree: &UiTree, node: NodeId) -> bool {
        for part in ancestors(tree, node) {
            if self.row_id(tree, part).is_some() {
                return false;
            }
            if part == self.root {
                return true;
            }
        }
        false
    }

    fn viewport_bounds(&self, tree: &UiTree) -> Option<Rect> {
        tree.world_homography(self.root)?
            .bounds(tree.scroll_viewport_rect(self.root)?)
    }

    fn finish_marquee(&mut self, tree: &UiTree, surface: NodeId, drag: Marquee) {
        if !tree.can_interact_in(surface, self.root, Interaction::Pointer)
            || !drag.point.into_iter().all(f32::is_finite)
        {
            return;
        }
        if !drag.toggle {
            self.selection.clear(&mut self.delta);
        }
        let distance = drag.bounds();
        if distance.width.hypot(distance.height) < tree.gesture_slop(drag.pointer) {
            return;
        }
        let Some(viewport) = self.viewport_bounds(tree) else {
            return;
        };
        let Some(bounds) = viewport.intersection(distance) else {
            return;
        };
        let visible = Assets {
            order: &self.visible,
            exists: None,
        };
        let current_scroll_y = tree.scroll_offset(self.root)[1];
        let start_y = f64::from(drag.start[1] - viewport.y) + f64::from(drag.start_scroll_y);
        let end_y = f64::from(drag.point[1] - viewport.y) + f64::from(current_scroll_y);
        let axis = self.axis();
        let start = axis.lookup(start_y.min(end_y));
        let end = axis
            .lookup(start_y.max(end_y))
            .saturating_add(1)
            .min(self.count());
        for &id in &self.visible.keys[start..end] {
            if let Some(node) = self.row(tree, id)
                && (!tree.can_interact_in(surface, node, Interaction::Pointer)
                    || tree.visual_bounds(node).is_some_and(|row| {
                        row.x + row.width <= bounds.x || row.x >= bounds.x + bounds.width
                    }))
            {
                continue;
            }
            self.selection.select(
                drag.seat,
                &id,
                SelectionOp::Toggle,
                &visible,
                &mut self.delta,
            );
        }
    }

    pub(super) fn project(&self, tree: &mut UiTree) {
        let focused = tree
            .focused_seats()
            .filter(|&(_, node)| node == self.root)
            .max_by_key(|&(seat, _)| tree.focus_revision_for_seat(seat))
            .map(|(seat, _)| tree.seat_stamp(seat));
        let active = focused
            .and_then(|stamp| {
                self.active
                    .get(&stamp)
                    .or_else(|| self.visible.keys.first())
            })
            .and_then(|&id| self.row(tree, id));
        tree.set_control_semantics(
            self.root,
            Some(ControlSemantics {
                role: SemanticsRole::Tree,
                active_descendant: active,
                multiselectable: true,
                ..Default::default()
            }),
        );
        for &(occupant, id) in &self.rows {
            let node = occupant.node;
            let Some(&index) =
                self.visible.indices.get(&id).filter(|_| {
                    occupant.is_live_in(tree) && tree.parent(node) == Some(self.content)
                })
            else {
                continue;
            };
            tree.set_control_pointer_focus(node, Some(self.root));
            tree.set_control_focus_mode(node, Some(FocusMode::Accessibility));
            tree.set_control_semantics(
                node,
                Some(ControlSemantics {
                    role: SemanticsRole::TreeItem,
                    actions: SemanticsActions::ACTIVATE,
                    owned: PseudoState::SELECTED,
                    state: if self.selection.contains(&id) {
                        PseudoState::SELECTED
                    } else {
                        PseudoState::empty()
                    },
                    label: Some(self.visible.labels[index].clone()),
                    level: Some(0),
                    position_in_set: Some(index + 1),
                    size_of_set: Some(self.count()),
                    ..Default::default()
                }),
            );
        }
    }
}

fn toggle_modifier(modifiers: Modifiers) -> bool {
    modifiers.ctrl || modifiers.meta
}

fn ancestors(tree: &UiTree, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    successors(Some(node), |&node| tree.parent(node))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::{NodeKind, NodeStyle};

    #[test]
    fn seats_extend_from_their_own_anchor_and_recover_by_presentation_order() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let mut browser = Browser {
            selection: SelectionCore::new(SelectionMode::Multiple),
            visible: Arc::default(),
            delta: SelectionDelta::default(),
            root,
            content: root,
            row_height: 24.0,
            revision: None,
            window: None,
            rows: Vec::new(),
            active: HashMap::new(),
            pressed: HashMap::new(),
            drag: None,
        };
        let [first, before, removed, after] = [1, 7, 9, 5].map(AssetId);
        let primary = SeatId::PRIMARY;
        let other = SeatId(1);
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        browser.update_inventory(
            &mut tree,
            [first, before, removed, after]
                .map(|id| (id, id.0.to_string().into()))
                .into(),
            |_| true,
        );
        browser.click(removed, primary, Modifiers::default());
        browser.click(
            after,
            other,
            Modifiers {
                ctrl: true,
                ..Default::default()
            },
        );
        browser.click(before, primary, shift);
        assert_eq!(browser.selection.len(), 2);
        assert!(browser.selection.contains(&before));
        assert!(browser.selection.contains(&removed));
        assert_eq!(browser.selection.cursor(other).unwrap().anchor, Some(after));

        browser.update_inventory(
            &mut tree,
            [first, before, after]
                .map(|id| (id, id.0.to_string().into()))
                .into(),
            |id| id != removed,
        );
        assert_eq!(
            browser.selection.cursor(primary).unwrap().anchor,
            Some(after)
        );
        assert!(browser.selection.contains(&before));
        assert!(!browser.selection.contains(&removed));
        assert!(!browser.selection.contains(&after));
        browser.click(first, primary, shift);
        assert_eq!(browser.selection.len(), 3);
    }
}
