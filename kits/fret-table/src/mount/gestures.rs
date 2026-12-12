use super::*;
use crate::{
    ColumnOrderChange, MarqueeTarget, TableColumnMove, TableMarquee,
    auto_fit::{AUTO_FIT_SAMPLE_LIMIT, AutoFitRequest, text_probes},
    marquee::MarqueeViewport,
};

/// The proposed insertion edge in viewport pixels. The skin may paint this projection.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnDropSlot {
    pub movement: TableColumnMove,
    pub pin: ColumnPin,
    pub x: f64,
}

#[derive(Debug)]
pub(super) struct PointerGesture {
    device: InputDeviceId,
    pointer: PointerId,
    seat: SeatStamp,
    owner: OccupantId,
    start: [f32; 2],
    point: [f32; 2],
    revision: u64,
    active: bool,
    kind: GestureKind,
}

#[derive(Debug)]
enum GestureKind {
    Column(ColumnKey),
    Marquee(TableMarquee),
}

impl PointerGesture {
    fn capture(&self) -> PointerCapture {
        edit_capture(self.pointer, self.owner.node)
    }

    fn captured(&self, tree: &UiTree) -> bool {
        self.owner.is_live_in(tree)
            && tree.pointer_capture_for_device(self.device, self.pointer) == Some(self.capture())
    }
}

pub(super) fn edit_capture(pointer: PointerId, target: NodeId) -> PointerCapture {
    PointerCapture {
        id: pointer,
        button: PointerButton::Primary,
        target,
        pointer_lock: false,
        cancel_on_escape: true,
    }
}

pub(super) fn beyond_slop(
    tree: &UiTree,
    pointer: PointerId,
    start: [f32; 2],
    point: [f32; 2],
) -> bool {
    (point[0] - start[0]).hypot(point[1] - start[1]) > tree.gesture_slop(pointer)
}

impl MountedTable {
    /// Current column drop slot while a header is being dragged.
    pub fn column_drop_slot(&self) -> Option<&ColumnDropSlot> {
        self.drop_slot.as_ref()
    }

    /// Takes the author-order update committed on the last header release.
    pub fn take_column_order_change(&mut self) -> Option<ColumnOrderChange> {
        self.column_order_change.take()
    }

    /// Takes a double-click's measurement request once. Apply it with the retained
    /// `TextLayoutCache`, then recompute and reconcile the window.
    pub fn take_auto_fit_request(&mut self) -> Option<AutoFitRequest> {
        self.auto_fit.take()
    }

    /// Active content-space marquee for painting by an external skin.
    pub fn marquee(&self) -> Option<TableMarquee> {
        let gesture = self.gesture.as_ref().filter(|gesture| gesture.active)?;
        match gesture.kind {
            GestureKind::Marquee(rect) => Some(rect),
            _ => None,
        }
    }

    /// Requests a deterministic edge-scroll step for the active marquee. The host
    /// supplies the edge margin and maximum scroll distance for this tick. Feed the
    /// offsets into the next window and reconcile to extend the selection in place.
    pub fn marquee_scroll_request(
        &self,
        tree: &UiTree,
        margin: f64,
        step: f64,
    ) -> Option<[f64; 2]> {
        if !margin.is_finite() || margin <= 0.0 || !step.is_finite() || step <= 0.0 {
            return None;
        }
        let gesture = self.gesture.as_ref().filter(|gesture| {
            gesture.active
                && gesture.captured(tree)
                && gesture.revision == self.table.geometry_revision
        })?;
        let GestureKind::Marquee(rect) = gesture.kind else {
            return None;
        };
        let viewport = self.gesture_viewport.as_ref()?;
        let mut direction =
            viewport.scroll_direction(local_point(tree, self.root, gesture.point)?, margin);
        if rect.target == MarqueeTarget::Rows {
            direction[0] = 0.0;
        }
        let limit = viewport.scroll_limit();
        let scroll = std::array::from_fn(|axis| {
            (viewport.scroll[axis] + step * direction[axis]).clamp(0.0, limit[axis])
        });
        (scroll != viewport.scroll).then_some(scroll)
    }

    pub(super) fn queue_auto_fit(&mut self, tree: &UiTree, column: &ColumnKey, divider: NodeId) {
        let mut probes = self
            .header_targets
            .iter()
            .find(|(_, target)| &target.column == column)
            .map_or_else(Vec::new, |(&header, _)| text_probes(tree, header));
        let mut template = None;
        let mut seen = std::collections::HashSet::new();
        // Use stable projected order for measurements and sample selection.
        let mut resident: Vec<_> = self
            .cells
            .slots()
            .filter(|(key, _)| key.column == *column)
            .collect();
        resident.sort_by_key(|(key, _)| {
            self.table
                .order
                .positions
                .get(&key.row)
                .map(|&(index, _)| index)
        });
        for (key, node) in resident {
            if let Some(occupant) = self.cells.slot_token(key).map(NodeSlotToken::occupant)
                && occupant.is_live_in(tree)
                && within(tree, node, self.root)
            {
                let cell = text_probes(tree, node);
                if !cell.is_empty() {
                    seen.insert(key.row.clone());
                    if template.is_none() {
                        template = cell.first().cloned();
                    }
                    probes.extend(cell);
                }
            }
        }
        let template = template
            .or_else(|| probes.first().cloned())
            .unwrap_or_else(|| crate::auto_fit::FitProbe::fallback(tree, divider));
        self.table.prepare_rows();
        let rows = &self.table.order.selectable;
        let count = rows.len().min(AUTO_FIT_SAMPLE_LIMIT);
        for sample in 0..count {
            let index = if count == 1 {
                0
            } else {
                sample * (rows.len() - 1) / (count - 1)
            };
            let key = &rows[index];
            if !seen.contains(key)
                && let Some(value) = self.table.row(key).and_then(|row| row.cell(column))
            {
                probes.push(template.sample(value));
            }
        }
        self.auto_fit = Some(AutoFitRequest::new(
            tree,
            column.clone(),
            &self.table,
            probes,
        ));
    }

    pub(super) fn refresh_gesture_window(
        &mut self,
        tree: &mut UiTree,
        window: &TableWindow,
        columns: &[VisibleColumn],
    ) {
        let mut viewport = MarqueeViewport::from(window);
        viewport.direction = self.table.direction;
        let changed =
            self.gesture_viewport.as_ref() != Some(&viewport) || self.gesture_columns != columns;
        self.gesture_viewport = Some(viewport);
        if changed {
            self.gesture_columns.clear();
            self.gesture_columns.extend_from_slice(columns);
        }
        if let Some(mut gesture) = self.gesture.take() {
            if !self.gesture_current(tree, &gesture) || (gesture.active && !gesture.captured(tree))
            {
                self.end_pointer_gesture(tree, gesture, false);
            } else {
                if changed && gesture.active {
                    self.update_pointer_gesture(tree, &mut gesture);
                }
                self.gesture = Some(gesture);
            }
        }
    }

    pub(super) fn handle_pointer_gesture(
        &mut self,
        tree: &mut UiTree,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> bool {
        if let Some(mut gesture) = self.gesture.take() {
            let owns_seat = response.seat == gesture.seat.seat && !response.suppressed;
            let owns_pointer = owns_seat && response.pointer_device == gesture.device;
            let up = owns_pointer
                && matches!(*event, InputEvent::PointerUp { id, button: PointerButton::Primary, .. } if id == gesture.pointer);
            let cancelled = (owns_pointer
                && matches!(*event, InputEvent::PointerCancel { id } if id == gesture.pointer))
                || owns_seat
                    && (matches!(event, InputEvent::KeyDown { stroke, .. } if stroke.key == KeyCode::Escape)
                        || matches!(event, InputEvent::Cancel { .. }))
                || matches!(event, InputEvent::WindowFocus(false));
            if cancelled || !self.gesture_current(tree, &gesture) {
                let active = gesture.active;
                self.end_pointer_gesture(tree, gesture, false);
                response.consumed |= active && cancelled;
                return active;
            }
            if up {
                if gesture.active {
                    let commit = response.target == Some(gesture.owner.node)
                        && tree
                            .pointer_capture_for_device(gesture.device, gesture.pointer)
                            .is_none();
                    if commit && let InputEvent::PointerUp { point, .. } = *event {
                        gesture.point = point;
                        self.update_pointer_gesture(tree, &mut gesture);
                    }
                    self.end_pointer_gesture(tree, gesture, commit);
                    response.consumed = true;
                    return true;
                }
                return false;
            }
            if gesture.active && !gesture.captured(tree) {
                response.consumed |= owns_pointer
                    && matches!(*event, InputEvent::PointerMove { id, .. } if id == gesture.pointer);
                self.end_pointer_gesture(tree, gesture, false);
                return true;
            }
            if let InputEvent::PointerMove { id, point, .. } = *event
                && owns_pointer
                && id == gesture.pointer
            {
                gesture.point = point;
                if !gesture.active
                    && beyond_slop(tree, id, gesture.start, point)
                    && !self.capture_gesture(tree, &mut gesture)
                {
                    return false;
                }
                if gesture.active {
                    self.update_pointer_gesture(tree, &mut gesture);
                    response.consumed = true;
                }
                let active = gesture.active;
                self.gesture = Some(gesture);
                return active;
            }
            self.gesture = Some(gesture);
            return false;
        }
        let InputEvent::PointerDown {
            id,
            button: PointerButton::Primary,
            point,
            ..
        } = *event
        else {
            return false;
        };
        if response.suppressed || self.resize.is_some() || matches!(id, PointerId::Touch(_)) {
            return false;
        }
        let Some(node) = response.target else {
            return false;
        };
        let header = successors(Some(node), |&node| tree.parent(node))
            .find_map(|node| Some((node, self.header_targets.get(&node)?.column.clone())));
        let (owner, kind) = if let Some((header, column)) = header {
            (header, GestureKind::Column(column))
        } else {
            let Some(target) = self.table.marquee_target() else {
                return false;
            };
            // Body taps and interactive descendants retain their ordinary activation.
            if node != self.root
                && !self.row_targets.contains_key(&node)
                && !self.cell_targets.contains_key(&node)
            {
                return false;
            }
            if tree.is_text_editing(node) {
                return false;
            }
            let Some(start) = self.gesture_viewport.as_ref().and_then(|viewport| {
                Some(viewport.content_point(local_point(tree, self.root, point)?))
            }) else {
                return false;
            };
            (
                node,
                GestureKind::Marquee(TableMarquee {
                    target,
                    start,
                    end: start,
                }),
            )
        };
        let Some(owner) = tree.occupant_id(owner) else {
            return false;
        };
        self.gesture = Some(PointerGesture {
            device: response.pointer_device,
            pointer: id,
            seat: tree.seat_stamp(response.seat),
            owner,
            start: point,
            point,
            revision: self.table.geometry_revision,
            active: false,
            kind,
        });
        false
    }

    fn gesture_current(&self, tree: &UiTree, gesture: &PointerGesture) -> bool {
        if gesture.revision != self.table.geometry_revision
            || !tree.is_seat_stamp_live(gesture.seat)
            || tree.pointer_device_seat(gesture.device) != gesture.seat.seat
            || !gesture.owner.is_live_in(tree)
            || !tree.window_has_focus(tree.interaction_root(gesture.owner.node))
        {
            return false;
        }
        match &gesture.kind {
            GestureKind::Column(column) => self
                .header_targets
                .get(&gesture.owner.node)
                .is_some_and(|target| target.column == *column),
            GestureKind::Marquee(_) => within(tree, gesture.owner.node, self.root),
        }
    }

    fn capture_gesture(&self, tree: &mut UiTree, gesture: &mut PointerGesture) -> bool {
        let device = gesture.device;
        if tree.active_transfer_drags().any(|transfer| {
            transfer.key.device == device && transfer.key.pointer == gesture.pointer
        }) || tree
            .pointer_capture_for_device(device, gesture.pointer)
            .is_some_and(|capture| {
                capture.cancel_on_escape
                    || capture.pointer_lock
                    || capture.button != PointerButton::Primary
            })
        {
            return false;
        }
        let owner = match gesture.kind {
            GestureKind::Column(_) => gesture.owner.node,
            GestureKind::Marquee(_) => self.root,
        };
        let Some(occupant) = tree.occupant_id(owner) else {
            return false;
        };
        let spec = edit_capture(gesture.pointer, owner);
        if !tree.capture_edit_pointer_for_device(device, spec)
            && (!tree
                .pointer_capture_for_device(device, gesture.pointer)
                .is_some_and(|capture| capture.target == gesture.owner.node)
                || !tree.transfer_pointer_capture_for_device(device, gesture.pointer, owner)
                || !tree.capture_edit_pointer_for_device(device, spec))
        {
            return false;
        }
        gesture.owner = occupant;
        gesture.active = true;
        true
    }

    fn update_pointer_gesture(&mut self, tree: &mut UiTree, gesture: &mut PointerGesture) {
        let Some(point) = local_point(tree, self.root, gesture.point) else {
            return;
        };
        match &mut gesture.kind {
            GestureKind::Column(column) => {
                self.drop_slot = self.drop_slot_at(column, point[0]);
                self.paint_drop_slot(tree, gesture.owner.node);
            }
            GestureKind::Marquee(rect) => {
                let Some(viewport) = &self.gesture_viewport else {
                    return;
                };
                rect.end = viewport.content_point(point);
                let seat = gesture.seat.seat;
                let access = self.interaction(tree, tree.interaction_root(self.root), seat);
                let (rows, cells, disabled_rows, disabled_cells) = (
                    &self.rows,
                    &self.cells,
                    &self.disabled_rows,
                    &self.disabled_cells,
                );
                self.table.preview_marquee_with(
                    seat,
                    *rect,
                    |key| {
                        access.allows(
                            rows,
                            disabled_rows,
                            &TableRowKey::Data(key.clone()),
                            Interaction::Activate,
                        )
                    },
                    |key| access.allows(cells, disabled_cells, key, Interaction::Activate),
                );
            }
        }
    }

    fn drop_slot_at(&self, source: &ColumnKey, x: f64) -> Option<ColumnDropSlot> {
        let pin = self.table.column(source)?.pin;
        let viewport = self.gesture_viewport.as_ref()?;
        let clip = match pin {
            ColumnPin::Left => 0.0..viewport.center_clip.start,
            ColumnPin::None => viewport.center_clip.clone(),
            ColumnPin::Right => viewport.center_clip.end..viewport.size[0],
        };
        if x < clip.start || x > clip.end || clip.is_empty() {
            return None;
        }
        let mut visible = self
            .gesture_columns
            .iter()
            .filter(|column| column.pin == pin && column.visible);
        let rtl = pin == ColumnPin::None && viewport.direction.is_rtl();
        let mut next = || {
            if rtl {
                visible.next_back()
            } else {
                visible.next()
            }
        };
        let mut last = next()?;
        let (target, zone, edge) = loop {
            let start = last.x.max(clip.start);
            let end = (last.x + last.width).min(clip.end);
            if x < (start + end) * 0.5 {
                break (
                    last,
                    if rtl {
                        DropZone::After
                    } else {
                        DropZone::Before
                    },
                    start,
                );
            }
            if let Some(column) = next() {
                last = column;
            } else {
                break (
                    last,
                    if rtl {
                        DropZone::Before
                    } else {
                        DropZone::After
                    },
                    end,
                );
            }
        };
        let movement = TableColumnMove {
            source: source.clone(),
            target: target.key.clone(),
            zone,
        };
        self.table.columns.relative_move_indices(&movement)?;
        Some(ColumnDropSlot {
            movement,
            pin,
            x: edge,
        })
    }

    fn paint_drop_slot(&mut self, tree: &mut UiTree, heading: NodeId) {
        let Some(slot) = &self.drop_slot else {
            self.clear_drop_indicator(tree);
            return;
        };
        let Some(header) = tree.parent(heading).and_then(|clip| tree.parent(clip)) else {
            return;
        };
        let Some(height) = tree.bounds(header).map(|bounds| f64::from(bounds.height)) else {
            return;
        };
        let Some(color) = tree
            .children(heading)
            .iter()
            .find_map(|&child| tree.style(child).map(|style| style.text_color))
        else {
            return;
        };
        let node = if let Some(node) = self
            .drop_indicator
            .filter(|&node| tree.kind(node).is_some())
        {
            node
        } else {
            let Ok(node) = tree.spawn_child(
                header,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.pointer_filter = PointerFilter::IgnoreTree;
                    style.background = color;
                    style.z_index = 2;
                }),
            ) else {
                return;
            };
            self.drop_indicator = Some(node);
            node
        };
        let x = slot.x.clamp(
            0.0,
            (self.gesture_viewport.as_ref().map_or(0.0, |v| v.size[0]) - 2.0).max(0.0),
        );
        let _ = position(tree, node, [x, 0.0, 2.0, height]);
    }

    fn clear_drop_indicator(&mut self, tree: &mut UiTree) {
        if let Some(node) = self.drop_indicator.take() {
            let _ = tree.remove_subtree(node);
        }
    }

    fn end_pointer_gesture(&mut self, tree: &mut UiTree, gesture: PointerGesture, commit: bool) {
        if gesture.active {
            match gesture.kind {
                GestureKind::Column(_) => {
                    if commit && let Some(slot) = &self.drop_slot {
                        self.column_order_change = self.table.apply_column_move(&slot.movement);
                    }
                }
                GestureKind::Marquee(rect) => {
                    if commit {
                        self.table.finish_marquee(gesture.seat.seat, rect.target);
                    } else {
                        self.table.cancel_marquee(gesture.seat.seat, rect.target);
                    }
                }
            }
            if gesture.captured(tree) {
                let _ = tree.release_pointer_capture_for_device(
                    gesture.device,
                    gesture.pointer,
                    gesture.owner.node,
                );
            }
        }
        self.drop_slot = None;
        self.clear_drop_indicator(tree);
    }

    pub(super) fn cancel_pointer_gesture(&mut self, tree: &mut UiTree) {
        if let Some(gesture) = self.gesture.take() {
            self.end_pointer_gesture(tree, gesture, false);
        }
    }
}

fn local_point(tree: &UiTree, node: NodeId, point: [f32; 2]) -> Option<[f64; 2]> {
    let [x, y] = tree.layout_point(node, point)?;
    let bounds = tree.bounds(node)?;
    let point = [f64::from(x - bounds.x), f64::from(y - bounds.y)];
    point.into_iter().all(f64::is_finite).then_some(point)
}
