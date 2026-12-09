use std::ops::Range;

use fret_core::{
    InputDeviceId, InputEvent, InputResponse, KeyCode, NodeId, NodeKind, NodeStyle, OccupantId,
    PointerButton, PointerFilter, PointerId, SeatStamp, TransactionId, UiTree,
    input::{PointerCapture, PointerLockCursor},
    layout::{Overflow, OverscrollBehavior},
};

use crate::{Grid, GridRect, RowKey, interaction::set_slot_geometry};

const EDGE_ZONE: f64 = 24.0;
const NATIVE_SCROLL_SPAN: f64 = 65_536.0;

#[derive(Debug)]
pub(super) struct MarqueeDrag {
    device: InputDeviceId,
    pointer: PointerId,
    seat: SeatStamp,
    owner: OccupantId,
    start: [f64; 2],
    down: [f32; 2],
    point: [f32; 2],
    additive: bool,
    scroll: Option<MarqueeScroll>,
    bands: Option<[Range<usize>; 2]>,
    first: Option<RowKey>,
}

#[derive(Debug)]
struct MarqueeScroll {
    owner: OccupantId,
    token: TransactionId,
    offset: Option<[f64; 2]>,
    time: f64,
}

impl MarqueeDrag {
    fn is_live(&self, tree: &UiTree) -> bool {
        self.owner.is_live_in(tree)
            && tree.is_seat_stamp_live(self.seat)
            && tree.pointer_device_seat(self.device) == self.seat.seat
    }

    fn captures(&self, tree: &UiTree) -> bool {
        self.scroll.as_ref().is_some_and(|scroll| {
            scroll.owner.is_live_in(tree)
                && tree.controller_capture_token_for_device(self.device, self.pointer)
                    == Some(scroll.token)
                && tree
                    .pointer_capture_for_device(self.device, self.pointer)
                    .is_some_and(|capture| capture.target == scroll.owner.node)
        })
    }
}

impl Grid {
    pub(super) fn route_marquee(
        &mut self,
        tree: &mut UiTree,
        parent: NodeId,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> Option<bool> {
        let device = response.pointer_device;
        if let InputEvent::PointerDown {
            id,
            point,
            button: PointerButton::Primary,
        } = *event
        {
            if self
                .marquee_drag
                .as_ref()
                .is_some_and(|drag| !drag.is_live(tree))
            {
                self.reset_marquee_drag(tree);
                self.publish_selection(tree, parent);
            }
            if self.marquee_drag.is_none()
                && !response.suppressed
                && !matches!(id, PointerId::Touch(_))
                && response.target.is_some_and(|target| {
                    !tree.is_text_editing(target)
                        && std::iter::successors(Some(target), |&node| tree.parent(node))
                            .any(|node| node == parent)
                })
                && let Some(owner) = tree.occupant_id(parent)
                && let Some(start) = self.marquee_point(tree, parent, point)
            {
                let modifiers = tree.input_modifiers();
                self.marquee_drag = Some(MarqueeDrag {
                    device,
                    pointer: id,
                    seat: tree.seat_stamp(response.seat),
                    owner,
                    start,
                    down: point,
                    point,
                    additive: modifiers.ctrl || modifiers.meta || modifiers.shift,
                    scroll: None,
                    bands: None,
                    first: None,
                });
            }
            return None;
        }
        let mut drag = self.marquee_drag.take()?;
        let active = drag.scroll.is_some();
        let owns_pointer =
            device == drag.device && response.seat == drag.seat.seat && !response.suppressed;
        let cancel = !drag.is_live(tree)
            || drag.owner.node != parent
            || matches!(event, InputEvent::WindowFocus(false))
            || response.seat == drag.seat.seat
                && (matches!(event, InputEvent::Cancel { .. })
                    || matches!(event, InputEvent::KeyDown { stroke, .. } if stroke.key == KeyCode::Escape))
            || owns_pointer
                && matches!(event, InputEvent::PointerCancel { id } if *id == drag.pointer);
        if cancel {
            self.release_marquee(tree, drag);
            if active {
                response.consumed = true;
                return Some(true);
            }
            return None;
        }
        match *event {
            InputEvent::PointerMove { id, point, .. } if owns_pointer && id == drag.pointer => {
                if !active {
                    let distance = (point[0] - drag.down[0]).hypot(point[1] - drag.down[1]);
                    if distance < tree.gesture_slop(id) {
                        self.marquee_drag = Some(drag);
                        return None;
                    }
                    if !self.capture_marquee(tree, &mut drag) {
                        return None;
                    }
                    self.take_selection_press(device, id);
                } else if !drag.captures(tree) {
                    self.release_marquee(tree, drag);
                    response.consumed = true;
                    return Some(true);
                }
                drag.point = point;
                self.update_marquee(tree, &mut drag);
                self.marquee_drag = Some(drag);
            }
            InputEvent::PointerUp {
                id,
                point,
                button: PointerButton::Primary,
            } if owns_pointer && id == drag.pointer => {
                let capture = drag.scroll.as_ref()?.owner;
                // Core removes the capture before returning. This private, non-hittable
                // node is unique to the capture and only receives pointer-up via capture.
                if capture.is_live_in(tree)
                    && response.target == Some(capture.node)
                    && tree.pointer_capture_for_device(device, id).is_none()
                {
                    self.read_marquee_scroll(tree, &mut drag);
                    if let Some(end) = self.marquee_point(tree, parent, point) {
                        self.commit_marquee(
                            Some(tree),
                            drag.seat.seat,
                            drag.start,
                            end,
                            drag.additive,
                        );
                    }
                }
                self.release_marquee(tree, drag);
            }
            _ => {
                self.marquee_drag = Some(drag);
                return None;
            }
        }
        response.consumed = true;
        Some(true)
    }

    fn capture_marquee(&self, tree: &mut UiTree, drag: &mut MarqueeDrag) -> bool {
        if tree.active_transfer_drags().any(|transfer| {
            transfer.key.device == drag.device && transfer.key.pointer == drag.pointer
        }) || tree
            .pointer_capture_for_device(drag.device, drag.pointer)
            .is_some_and(|capture| {
                capture.cancel_on_escape
                    || capture.pointer_lock
                    || capture.button != PointerButton::Primary
            })
        {
            return false;
        }
        // The scroll node gives Core an ordinary capture and scroll range while grid slots
        // remain positioned against the f64 virtual offset (including sticky headers).
        let Ok(node) = tree.spawn_child(
            drag.owner.node,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.overflow_x = Overflow::Scroll;
                style.overflow_y = Overflow::Scroll;
                style.overscroll_behavior = OverscrollBehavior::Contain;
                style.pointer_filter = PointerFilter::IgnoreSelf;
            }),
        ) else {
            return false;
        };
        let Ok(content) = tree.spawn_child(
            node,
            NodeKind::Box,
            NodeStyle::default().with(|style| style.pointer_filter = PointerFilter::IgnoreTree),
        ) else {
            let _ = tree.remove_subtree(node);
            return false;
        };
        let [width, height] = self.viewport;
        let [content_width, content_height] = self.content_size();
        if set_slot_geometry(
            tree,
            node,
            GridRect {
                x: 0.0,
                y: 0.0,
                width,
                height,
            },
        )
        .is_err()
            || set_slot_geometry(
                tree,
                content,
                GridRect {
                    width: content_width.min(width + NATIVE_SCROLL_SPAN),
                    height: content_height.min(height + NATIVE_SCROLL_SPAN),
                    x: 0.0,
                    y: 0.0,
                },
            )
            .is_err()
            || !tree.capture_controller_edit_pointer_for_device(
                drag.device,
                PointerCapture {
                    id: drag.pointer,
                    button: PointerButton::Primary,
                    target: node,
                    pointer_lock: false,
                    cancel_on_escape: true,
                },
                PointerLockCursor::Hidden,
            )
        {
            let _ = tree.remove_subtree(node);
            return false;
        }
        let (Some(owner), Some(token)) = (
            tree.occupant_id(node),
            tree.controller_capture_token_for_device(drag.device, drag.pointer),
        ) else {
            let _ = tree.remove_subtree(node);
            return false;
        };
        drag.scroll = Some(MarqueeScroll {
            owner,
            token,
            offset: None,
            time: tree.input_time(),
        });
        true
    }

    pub(super) fn refresh_marquee(&mut self, tree: &mut UiTree) {
        let Some(mut drag) = self.marquee_drag.take() else {
            return;
        };
        if !drag.is_live(tree) || drag.scroll.is_some() && !drag.captures(tree) {
            self.release_marquee(tree, drag);
            return;
        }
        if drag.scroll.is_some() {
            self.update_marquee(tree, &mut drag);
        }
        self.marquee_drag = Some(drag);
    }

    fn read_marquee_scroll(&mut self, tree: &mut UiTree, drag: &mut MarqueeDrag) {
        let Some(scroll) = &mut drag.scroll else {
            return;
        };
        let Some(view) = tree.scroll_viewport_rect(scroll.owner.node) else {
            tree.request_anim_frame(drag.owner.node);
            return;
        };
        let offset = tree.scroll_offset(scroll.owner.node).map(f64::from);
        let Some(previous) = scroll.offset else {
            self.align_marquee_scroll(tree, scroll);
            scroll.time = tree.input_time();
            tree.request_anim_frame(drag.owner.node);
            return;
        };
        let core_next =
            std::array::from_fn(|axis| self.scroll[axis] + (offset[axis] - previous[axis]));
        let mut next = core_next;
        scroll.offset = Some(offset);
        let now = tree.input_time();
        let elapsed = (now - scroll.time).max(0.0);
        scroll.time = now;
        let extent = [f64::from(view.width), f64::from(view.height)];
        if let Some(point) = viewport_point(tree, drag.owner.node, drag.point)
            && (0..2).any(|axis| point[axis] < -EDGE_ZONE || point[axis] > extent[axis] + EDGE_ZONE)
        {
            // Core uses a bounded hit corridor for pointer captures. Continue the
            // marquee outside that corridor with the same injected frame clock.
            let speed =
                std::array::from_fn::<_, 2, _>(|axis| edge_speed(point[axis], extent[axis]));
            for axis in 0..2 {
                next[axis] += speed[axis] * elapsed;
            }
            let limits = self.scroll_limits();
            if (0..2).any(|axis| {
                (speed[axis] < 0.0 && next[axis] > 0.0)
                    || (speed[axis] > 0.0 && next[axis] < limits[axis])
            }) {
                tree.request_anim_frame(drag.owner.node);
            }
        }
        self.scroll_to(next);
        // A short native range preserves subpixel steps even at large logical offsets.
        // Rebase if an edge of that range would interrupt an otherwise movable marquee.
        let limits = self.scroll_limits();
        let native = tree.scroll_limit(scroll.owner.node).map(f64::from);
        if self.scroll != core_next
            || (0..2).any(|axis| {
                (offset[axis] == 0.0 && self.scroll[axis] > 0.0)
                    || (offset[axis] == native[axis] && self.scroll[axis] < limits[axis])
            })
        {
            self.align_marquee_scroll(tree, scroll);
        }
    }

    fn align_marquee_scroll(&self, tree: &mut UiTree, scroll: &mut MarqueeScroll) {
        let native = tree.scroll_limit(scroll.owner.node).map(f64::from);
        let limits = self.scroll_limits();
        let offset = std::array::from_fn(|axis| {
            self.scroll[axis]
                .min(native[axis] / 2.0)
                .max(native[axis] - (limits[axis] - self.scroll[axis])) as f32
        });
        let _ = tree.set_scroll_offset(scroll.owner.node, offset);
        scroll.offset = Some(tree.scroll_offset(scroll.owner.node).map(f64::from));
    }

    fn update_marquee(&mut self, tree: &mut UiTree, drag: &mut MarqueeDrag) {
        self.read_marquee_scroll(tree, drag);
        drag.bands = self
            .marquee_point(tree, drag.owner.node, drag.point)
            .and_then(|end| self.marquee_bands(drag.start, end));
        drag.first = drag
            .bands
            .clone()
            .and_then(|bands| self.single_marquee_key(tree, drag.seat.seat, bands));
    }

    fn marquee_point(&self, tree: &UiTree, owner: NodeId, point: [f32; 2]) -> Option<[f64; 2]> {
        let point = viewport_point(tree, owner, point)?;
        Some(std::array::from_fn(|axis| {
            self.scroll[axis] + point[axis].clamp(0.0, self.viewport[axis])
        }))
    }

    pub(super) fn marquee_selected(&self, tree: &UiTree, key: &RowKey) -> bool {
        let selected = self.selected().contains(key);
        let Some(drag) = self
            .marquee_drag
            .as_ref()
            .filter(|drag| drag.scroll.is_some())
        else {
            return selected;
        };
        (drag.additive && selected)
            || if self.selected().mode() == fret_core::behaviors::SelectionMode::Single {
                drag.first.as_ref() == Some(key) && (!drag.additive || self.selected().is_empty())
            } else {
                drag.bands.as_ref().is_some_and(|[columns, rows]| {
                    self.cell_of(key).is_some_and(|cell| {
                        columns.contains(&cell.column) && rows.contains(&cell.row)
                    })
                }) && self.item_eligible(tree, drag.seat.seat, None, key)
            }
    }

    pub(super) fn reset_marquee_drag(&mut self, tree: &mut UiTree) {
        if let Some(drag) = self.marquee_drag.take() {
            self.release_marquee(tree, drag);
        }
    }

    fn release_marquee(&mut self, tree: &mut UiTree, drag: MarqueeDrag) {
        self.take_selection_press(drag.device, drag.pointer);
        if let Some(scroll) = &drag.scroll
            && scroll.owner.is_live_in(tree)
        {
            if drag.captures(tree) {
                let _ = tree.release_pointer_capture_for_device(
                    drag.device,
                    drag.pointer,
                    scroll.owner.node,
                );
            }
            let _ = tree.remove_subtree(scroll.owner.node);
        }
    }
}

fn viewport_point(tree: &UiTree, owner: NodeId, point: [f32; 2]) -> Option<[f64; 2]> {
    let [x, y] = tree.layout_point(owner, point)?;
    let bounds = tree.bounds(owner)?;
    let point = [f64::from(x - bounds.x), f64::from(y - bounds.y)];
    point.into_iter().all(f64::is_finite).then_some(point)
}

fn edge_speed(position: f64, extent: f64) -> f64 {
    let zone = EDGE_ZONE.min(extent / 2.0);
    if zone <= 0.0 {
        return 0.0;
    }
    let leading = (1.0 - position / zone).clamp(0.0, 1.0);
    let trailing = (1.0 - (extent - position) / zone).clamp(0.0, 1.0);
    (trailing - leading) * 720.0
}
