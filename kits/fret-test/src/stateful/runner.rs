use fret_base::{EditKey, WriteOutcome};
use fret_core::{
    ActiveInputDevice, ChangeSource, EditPhase, InputEvent, KeyCode, KeyStroke, NavDirection,
    NodeId, NodeKind, NodeStyle, PointerButton, PointerId, SeatId, UiAction, UiTree,
    input::{GamepadAxis, PointerPhase},
    layout::{Length, ViewportMetrics},
};
use fret_data::{
    BlueprintDraft, NodeAddress, PatchOp, SandboxPolicy, SurfaceEnvironment, ValidationKind,
    i18n::document_direction, parse_blueprint,
};

use super::{
    Observations, UiOp,
    collections::{VariableList, VirtualTree},
    controls,
    fixture::{self, FIXTURE, node, spawn_drag_handle},
    form_range, game_seat, gesture_nest, hover_toast, menu,
    number::NumberEditor,
    overlay::Overlay,
    palette::Palette,
    tree_drag, virtual_a11y,
};
use crate::{
    FretTester,
    invariants::{ReplayAudit, assert_retired_identity},
};

mod frame;
#[cfg(test)]
mod properties;

pub(super) use frame::{FrameAudit, STEP, STORM_STEP};

/// Runs each operation through the real surface frame and checks all settled oracles.
/// Panics on the first violated contract.
pub fn run_ops(ops: &[UiOp]) -> Observations {
    run(ops.iter().copied(), |_, _| {})
}

fn run(
    ops: impl IntoIterator<Item = UiOp>,
    mut checking: impl FnMut(Option<UiOp>, &'static str),
) -> Observations {
    checking(None, "fixture");
    let mut oracle = Oracle::new();
    let mut frames = FrameAudit {
        operation: None,
        checked_frames: 0,
        checking: &mut checking,
    };
    for op in std::iter::once(None).chain(ops.into_iter().map(Some)) {
        frames.operation = op;
        if let Some(op) = op {
            frames.at("operation");
            oracle.apply(op, &mut frames);
        }
        frames.settle(&mut oracle.ui);
        oracle.number.reconcile_gamepad_commits(&mut oracle.ui);
        frames.at("variable list");
        oracle.list.check(&oracle.ui, &mut oracle.observed);
        frames.at("virtual tree");
        oracle.outline.check(&oracle.ui, &mut oracle.observed);
        frames.at("controlled write");
        oracle.number.check(&oracle.ui, &mut oracle.observed);
        frames.at("overlay");
        if let Some(layer) = &mut oracle.overlay {
            layer.check(&oracle.ui, &mut oracle.observed);
        }
        frames.at("edit output");
        let _ = oracle.ui.take_output();
        frames.check_edits(&mut oracle.ui);
    }
    frames.operation = None;
    frames.at("edit teardown");
    oracle
        .ui
        .with_mount(|tree, _, base, mount| base.cancel_mount_edits(tree, mount))
        .unwrap();
    let _ = oracle.ui.take_output();
    frames.check_edits(&mut oracle.ui);
    frames.at("edit terminal count");
    oracle
        .ui
        .replay_audit
        .as_ref()
        .unwrap()
        .finish(&mut oracle.observed);
    oracle.observed.checked_frames = frames.checked_frames;
    oracle.observed
}

struct Oracle {
    ui: FretTester,
    number: NumberEditor,
    list: VariableList,
    outline: VirtualTree,
    overlay: Option<Overlay>,
    palette: Option<Palette>,
    drag_handle: NodeId,
    high_contrast: bool,
    rtl: bool,
    reduced_motion: bool,
    observed: Observations,
}

impl Oracle {
    fn new() -> Self {
        let (mut ui, amount) = fixture::mount();
        let outline = VirtualTree::new(&mut ui);
        let list = VariableList::new(&mut ui);
        let number = NumberEditor::new(amount);
        let drag_handle = spawn_drag_handle(&mut ui);
        ui.replay_audit = Some(ReplayAudit::start(&mut ui.tree));
        Self {
            ui,
            number,
            list,
            outline,
            overlay: None,
            palette: None,
            drag_handle,
            high_contrast: false,
            rtl: false,
            reduced_motion: false,
            observed: Observations::default(),
        }
    }

    fn apply(&mut self, op: UiOp, frames: &mut FrameAudit<'_>) {
        use UiOp::*;
        match op {
            Frame => {}
            WriteNumber(value) => self.number.write(&mut self.ui, value % 101),
            TypeNumber(value) if !self.outline.editing() => {
                self.number.edit(&mut self.ui, value % 101)
            }
            TypeNumber(_) => {}
            SubmitNumber if !self.outline.editing() => self.number.submit(&mut self.ui),
            SubmitAndAck(value) if !self.outline.editing() => {
                self.number.submit(&mut self.ui);
                self.number
                    .accept(&mut self.ui, value % 101, &mut self.observed);
            }
            SubmitNumber | SubmitAndAck(_) => {}
            AckNumber(value) => self
                .number
                .accept(&mut self.ui, value % 101, &mut self.observed),
            RejectNumber { keep_draft } => {
                self.number
                    .reject(&mut self.ui, keep_draft, &mut self.observed)
            }
            EchoNumber => self.number.echo(&mut self.ui),
            StaleReceipt => self.number.stale(&mut self.ui, &mut self.observed),
            CancelNumber => self.number.cancel(&mut self.ui),
            Reload(value) => {
                let width = 44 + value % 43;
                let source = FIXTURE.replace("70%", &format!("{width}%"));
                let panel = node(&self.ui, "panel");
                self.ui.reload(parse_blueprint(&source).unwrap()).unwrap();
                assert_eq!(
                    node(&self.ui, "panel"),
                    panel,
                    "keyed reload changed identity"
                );
            }
            Patch { width, reject } => self.patch(width, reject),
            LayoutStyle(value) => {
                let panel = node(&self.ui, "panel");
                self.ui
                    .tree
                    .node_mut(panel)
                    .unwrap()
                    .edit_style(|style| {
                        style.width = Length::Px(40.0 + f32::from(value % 150));
                        style.gap = Length::Px(f32::from(value % 8));
                    })
                    .unwrap();
            }
            ResizeViewport(value) => {
                self.ui.set_viewport(ViewportMetrics::new([
                    186.0 + f32::from(value % 105),
                    200.0 + f32::from(value / 4),
                ]));
                self.sync_preferences();
            }
            ListInsert { at, height } => {
                self.observed.preserved_list_anchors +=
                    usize::from(self.list.insert(&mut self.ui, at, height))
            }
            ListRemove(at) => {
                self.observed.preserved_list_anchors +=
                    usize::from(self.list.remove(&mut self.ui, at))
            }
            ListResize { at, height } => {
                self.observed.preserved_list_anchors +=
                    usize::from(self.list.resize(&mut self.ui, at, height))
            }
            ListScroll(offset) => self.list.scroll(&mut self.ui, offset),
            ListPin(at) => self.list.pin(&mut self.ui, at),
            TreeScroll(offset) => self
                .outline
                .scroll(&mut self.ui, offset, &mut self.observed),
            TreeChange { at, insert } => self.outline.change(&mut self.ui, at, insert),
            TreeFocus { at, cancel } => {
                self.outline
                    .focus(&mut self.ui, at, cancel, &mut self.observed);
                self.number.on_programmatic_blur(&self.ui);
            }
            RenameRow(at) => {
                self.outline.rename(&mut self.ui, at, &mut self.observed);
                self.number.on_programmatic_blur(&self.ui);
            }
            ImePreedit => self.outline.preedit(&mut self.ui, &mut self.observed),
            ImeCommit => self.outline.commit(&mut self.ui, &mut self.observed),
            ImeCancel => self.outline.cancel_ime(&mut self.ui, &mut self.observed),
            Pointer(value) if !self.outline.editing() || value % 4 == 1 => {
                let was_focused = self.ui.tree.focused() == Some(node(&self.ui, "editor"));
                self.pointer(value);
                self.number.on_dispatch_blur(&self.ui, was_focused);
            }
            Key(value) if !self.outline.editing() => {
                let _ = self.ui.tree.set_focus_in(self.ui.root(), self.drag_handle);
                self.number.on_programmatic_blur(&self.ui);
                let key_code = match value % 3 {
                    0 => KeyCode::Tab,
                    1 => KeyCode::Arrow(fret_core::NavDirection::Down),
                    _ => KeyCode::Space,
                };
                let stroke = KeyStroke::logical(key_code, Default::default());
                let was_focused = self.ui.tree.focused() == Some(node(&self.ui, "editor"));
                let _ = self.ui.dispatch(InputEvent::KeyDown {
                    stroke: stroke.clone(),
                    repeat: false,
                });
                let _ = self.ui.dispatch(InputEvent::KeyUp { stroke });
                self.number.on_dispatch_blur(&self.ui, was_focused);
            }
            Pointer(_) | Key(_) => {}
            Gamepad(value) => {
                let _ = self.ui.dispatch(InputEvent::GamepadAxis {
                    seat: SeatId(1),
                    axis: GamepadAxis::LeftStickY,
                    value: f32::from(value) / 128.0,
                });
            }
            OpenLayer {
                hide_when_detached,
                autofocus,
            } => {
                if autofocus && self.outline.editing() {
                    return;
                }
                self.open_overlay(hide_when_detached, autofocus, false);
                self.number.on_programmatic_blur(&self.ui);
            }
            OpenMatchedLayer => {
                self.open_overlay(true, false, true);
                self.number.on_programmatic_blur(&self.ui);
            }
            ResizeAnchor(width) => {
                if let Some(layer) = &mut self.overlay {
                    layer.resize_anchor(&mut self.ui, width);
                }
            }
            ClipAnchor | DetachAnchor => {
                let detach = op == DetachAnchor;
                if let Some(layer) = &mut self.overlay
                    && layer.displace(&mut self.ui, detach)
                {
                    if detach {
                        self.observed.detached_anchors += 1;
                    } else {
                        self.observed.clipped_anchors += 1;
                    }
                }
            }
            DeleteAnchor => {
                if let Some(layer) = &mut self.overlay {
                    self.observed.overlay_anchor_retirements +=
                        usize::from(layer.delete(&mut self.ui));
                }
            }
            RemovalStorm(count) => self.churn(count),
            GestureStorm(mode) => self.gesture_storm(mode, frames),
            SeatStorm(mode) => self.seat_storm(mode, frames),
            DragReloadEscape(mode) => self.drag_reload_escape(mode, frames),
            VirtualFilterCycle(mode) => {
                self.list
                    .filter_cycle(&mut self.ui, mode, &mut self.observed, frames)
            }
            TogglePreferences(mask) => self.toggle_preferences(mask, frames),
            ImeExternalReplace(value) if !self.outline.editing() => self
                .number
                .ime_external_replace(&mut self.ui, value, &mut self.observed, frames),
            ImeExternalReplace(_) => {}
            AccessKitAction(mode) if !self.outline.editing() => self.accesskit_action(mode),
            AccessKitAction(_) => {}
            PinInput(mode) => controls::pin_input(mode, frames, &mut self.observed),
            Tabs(mode) => controls::tabs(mode, frames, &mut self.observed),
            HoldButton(mode) => controls::hold_button(mode, frames, &mut self.observed),
            VirtualAccessKit(mode) => virtual_a11y::replay(mode, frames, &mut self.observed),
            Palette(mode) => self
                .palette
                .get_or_insert_with(super::palette::Palette::new)
                .step(mode, frames, &mut self.observed),
            TreeRowDrag(mode) => tree_drag::replay(mode, frames, &mut self.observed),
            MenuChaos(mode) => menu::replay(mode, frames, &mut self.observed),
            HoverToastChaos(mode) => hover_toast::replay(mode, frames, &mut self.observed),
            GestureNestChaos(mode) => gesture_nest::replay(mode, frames, &mut self.observed),
            FormRangeChaos(mode) => form_range::replay(mode, frames, &mut self.observed),
            GameSeatChaos(mode) => game_seat::replay(mode, frames, &mut self.observed),
            WriteCaption(value) => {
                let path = self.ui.store.path("caption");
                let caption = [
                    "A",
                    "Intrinsic text measurement",
                    "Words wrap at the new width",
                ][usize::from(value % 3)];
                let changed = self.ui.store.set(path, caption.into());
                frames.settle(&mut self.ui);
                assert!(matches!(
                    self.ui.tree.kind(node(&self.ui, "caption")),
                    Some(NodeKind::Text(text)) if text.as_str() == caption
                ));
                self.observed.caption_updates += usize::from(changed);
            }
        }
    }

    fn patch(&mut self, width: u8, reject: bool) {
        let editor = node(&self.ui, "editor");
        let edited_nodes = [editor, self.ui.tree.focused().unwrap_or(editor)];
        let drafts = |tree: &UiTree| {
            edited_nodes.map(|node| {
                tree.text_edit(node)
                    .map(|edit| (edit.draft().to_owned(), tree.marked_range_utf16(node)))
            })
        };
        let before = reject.then(|| {
            (
                self.ui.snapshot(),
                self.number.edit_key(&self.ui),
                drafts(&self.ui.tree),
            )
        });
        let source = parse_blueprint(&format!(
            "@fret(1)\ntemplate Draft {{ box {{ width: {}px }} }}",
            40 + width % 110
        ))
        .unwrap();
        let mut ops = vec![PatchOp::UpdateProps {
            target: NodeAddress::Key("panel".into()),
            props: source.declarations[0].children[0].entries.to_vec(),
        }];
        if reject {
            ops.push(PatchOp::RemoveNode {
                target: NodeAddress::Key("editor".into()),
            });
        }
        let result = self
            .ui
            .with_mount(|tree, store, _, mount| {
                BlueprintDraft::from_mounted(mount).apply(
                    tree,
                    store,
                    mount,
                    &SandboxPolicy::trusted(),
                    ops,
                )
            })
            .unwrap();
        if let Some((snapshot, before_key, before_drafts)) = before {
            assert!(
                matches!(
                    result.unwrap_err()[0].kind,
                    ValidationKind::ControlAttachment(_)
                ),
                "invalid control patch was published"
            );
            assert_eq!(
                self.ui.snapshot(),
                snapshot,
                "rejected patch changed focus or semantics"
            );
            assert_eq!(
                self.number.edit_key(&self.ui),
                before_key,
                "rejected patch changed the edit session"
            );
            assert_eq!(
                drafts(&self.ui.tree),
                before_drafts,
                "rejected patch changed a draft or IME composition"
            );
            self.observed.rejected_patches += 1;
            self.observed.rejected_patch_with_preedit |= before_drafts
                .iter()
                .flatten()
                .any(|(_, mark)| mark.is_some());
        } else {
            result.expect("apply a valid width patch");
        }
    }

    fn open_overlay(&mut self, hide: bool, autofocus: bool, match_width: bool) {
        if let Some(layer) = self.overlay.take() {
            let _ = self.ui.tree.remove_subtree(layer.anchor);
            let _ = self.ui.tree.remove_subtree(layer.popup);
        }
        self.overlay = Some(Overlay::open(&mut self.ui, hide, autofocus, match_width));
    }

    fn pointer(&mut self, value: u8) {
        let bounds = self.ui.tree.visual_bounds(self.drag_handle).unwrap();
        let point = [bounds.x + 8.0, bounds.y + 8.0];
        let phase = match value % 4 {
            0 => PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point),
            1 => PointerPhase::Move([12.0, 0.0]).at(PointerId::Mouse, [point[0] + 12.0, point[1]]),
            2 => PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point),
            _ => InputEvent::PointerCancel {
                id: PointerId::Mouse,
            },
        };
        let _ = self.ui.dispatch(phase);
    }

    fn gesture_storm(&mut self, mode: u8, frames: &mut FrameAudit<'_>) {
        let ui = &mut self.ui;
        if self.outline.editing() || self.number.edit_key(ui).is_some() {
            return;
        }
        let root = ui.root();
        let grip = node(ui, "grip");
        let bounds = ui.tree.visual_bounds(grip).unwrap();
        let down = [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ];
        if ui.tree.hit_test(root, down) != Some(grip) {
            return;
        }
        let pointer = PointerId::Touch(7);
        let button = PointerButton::Primary;
        let end = [down[0] + 16.0, down[1]];
        let _ = ui.dispatch(PointerPhase::Down(button).at(pointer, down));
        frames.present(ui, STORM_STEP, "gesture press");
        let _ = ui.dispatch(PointerPhase::Move([1.0, 0.0]).at(pointer, [down[0] + 1.0, down[1]]));
        frames.present(ui, STORM_STEP, "gesture below slop");
        let _ = ui.dispatch(PointerPhase::Move([15.0, 0.0]).at(pointer, end));
        let edit = self.number.edit_key(ui).expect("storm crossed scrub slop");
        frames.present(ui, STORM_STEP, "gesture won");

        let up = PointerPhase::Up(button).at(pointer, end);
        let mode = mode % 4;
        let outcome = match mode {
            0 | 3 => {
                let _ = ui.dispatch(up.clone());
                EditPhase::Commit
            }
            1 => {
                let _ = ui.dispatch(InputEvent::PointerCancel { id: pointer });
                EditPhase::Cancel
            }
            _ => EditPhase::Cancel,
        };
        if mode != 2 {
            frames.present(ui, STORM_STEP, "gesture terminal");
            let source = check_scrub_terminal(ui, edit, pointer, outcome);
            if mode == 0 {
                self.number.accept_scrub(ui, edit, source);
                frames.present(ui, STORM_STEP, "gesture receipt");
            }
        }
        if mode >= 2 {
            let occupant = ui.tree.occupant_id(grip).unwrap();
            let semantic = ui.tree.semantics_id(grip);
            ui.tree.retire_occupant(grip).unwrap();
            assert_retired_identity(&ui.tree, occupant, semantic);
            frames.present(ui, STORM_STEP, "gesture occupant retirement");
            if mode == 2 {
                check_scrub_terminal(ui, edit, pointer, outcome);
            }
            assert!(
                !ui.base.acknowledge_write(
                    &mut ui.tree,
                    &mut ui.store,
                    edit,
                    WriteOutcome::Accepted {
                        canonical: 99.0.into(),
                        revision: 10_000,
                    }
                ),
                "retired occupant accepted an edit receipt"
            );
            self.observed.retired_edit_occupants += 1;
        }
        let _ = ui.dispatch(up);
        frames.present(ui, STORM_STEP, "gesture stale release");
        assert!(
            self.number.edit_key(ui).is_none(),
            "storm left a live draft"
        );
        self.number.on_scrub_cancelled();
        self.observed.gesture_storms += 1;
    }

    fn churn(&mut self, count: u8) {
        let root = node(&self.ui, "churn");
        let count = if count == 255 {
            4_100
        } else {
            2 + usize::from(count % 24)
        };
        for _ in 0..count {
            self.ui
                .tree
                .spawn_child(root, NodeKind::Box, NodeStyle::default())
                .unwrap();
        }
        assert_eq!(
            self.ui.tree.remove_children(root),
            Ok(count + 1),
            "bulk node retirement"
        );
        assert!(
            self.ui.tree.kind(self.drag_handle).is_none(),
            "removed drag source is live"
        );
        self.drag_handle = spawn_drag_handle(&mut self.ui);
        self.observed.removal_storm |= count > 4096;
    }

    fn seat_storm(&mut self, mode: u8, frames: &mut FrameAudit<'_>) {
        let root = self.ui.root();
        let all_seats = [SeatId(0), SeatId(1), SeatId(2), SeatId(3)];
        let seat = if self.outline.editing()
            || self.number.edit_key(&self.ui).is_some()
            || self.number.has_pending()
        {
            SeatId(1 + u32::from(mode % 3))
        } else {
            all_seats[usize::from(mode % 4)]
        };
        let before: [Option<NodeId>; 4] = all_seats.map(|id| self.ui.tree.focused_for_seat(id));

        let candidates = [
            self.drag_handle,
            node(&self.ui, "outline"),
            self.overlay
                .as_ref()
                .map_or(self.drag_handle, |layer| layer.anchor),
            self.overlay
                .as_ref()
                .map_or(node(&self.ui, "outline"), |layer| layer.popup),
        ];
        let target = candidates[usize::from((mode >> 2) % 4)];
        let target = if self.ui.tree.kind(target).is_some()
            && self.ui.tree.eligibility(target).is_focus_eligible()
        {
            target
        } else {
            self.drag_handle
        };
        if self.ui.tree.kind(target).is_some()
            && self.ui.tree.eligibility(target).is_focus_eligible()
        {
            let _ = self.ui.tree.set_focus_for_seat(root, seat, target);
            self.number.on_programmatic_blur(&self.ui);
        }
        let direction = match (mode >> 4) % 4 {
            0 => NavDirection::Down,
            1 => NavDirection::Up,
            2 => NavDirection::Right,
            _ => NavDirection::Left,
        };
        let was_focused = self.ui.tree.focused() == Some(node(&self.ui, "editor"));
        let _ = self.ui.dispatch(InputEvent::Navigate {
            direction,
            device: ActiveInputDevice::Gamepad,
            seat,
        });
        self.number.on_dispatch_blur(&self.ui, was_focused);
        let was_focused = self.ui.tree.focused() == Some(node(&self.ui, "editor"));
        let _ = self.ui.dispatch(InputEvent::GamepadAxis {
            seat,
            axis: GamepadAxis::LeftStickY,
            value: if mode & 1 == 0 { 0.85 } else { -0.85 },
        });
        self.number.on_dispatch_blur(&self.ui, was_focused);
        for (idx, other) in all_seats.into_iter().enumerate() {
            if other != seat {
                assert_eq!(
                    self.ui.tree.focused_for_seat(other),
                    before[idx],
                    "seat {seat:?} disturbed independent seat {other:?} focus"
                );
            }
        }
        if (mode / 4) % 2 == 1 {
            let pre_disconnect: [Option<NodeId>; 4] =
                all_seats.map(|id| self.ui.tree.focused_for_seat(id));
            self.ui.tree.clear_focus_for_seat(seat);
            self.number.on_programmatic_blur(&self.ui);
            assert_eq!(
                self.ui.tree.focused_for_seat(seat),
                None,
                "disconnected seat {seat:?} retained focus"
            );
            for (idx, other) in all_seats.into_iter().enumerate() {
                if other != seat {
                    assert_eq!(
                        self.ui.tree.focused_for_seat(other),
                        pre_disconnect[idx],
                        "disconnecting {seat:?} disturbed seat {other:?}"
                    );
                }
            }
            self.observed.seat_disconnects += 1;
            if (mode / 8) % 2 == 1 {
                let _ = self.ui.dispatch(InputEvent::Navigate {
                    direction: NavDirection::Down,
                    device: ActiveInputDevice::Gamepad,
                    seat,
                });
            }
        }
        if seat == SeatId::PRIMARY {
            let was_focused = self.ui.tree.focused() == Some(node(&self.ui, "editor"));
            frames.present(&mut self.ui, STORM_STEP, "seat focus");
            self.number.on_dispatch_blur(&self.ui, was_focused);
            self.outline.sync_primary_focus(&self.ui);
        }
        self.observed.seat_storms += 1;
    }

    fn drag_reload_escape(&mut self, mode: u8, frames: &mut FrameAudit<'_>) {
        if self.outline.editing()
            || self.number.edit_key(&self.ui).is_some()
            || self.number.has_pending()
        {
            return;
        }
        let root = self.ui.root();
        let grip = node(&self.ui, "grip");
        let panel = node(&self.ui, "panel");
        let bounds = self.ui.tree.visual_bounds(grip).unwrap();
        let down = [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ];
        if self.ui.tree.hit_test(root, down) != Some(grip) {
            return;
        }
        let pointer = if mode & 1 == 0 {
            PointerId::Mouse
        } else {
            PointerId::Touch(9)
        };
        if self.ui.tree.pointer_capture(pointer).is_some() || self.ui.tree.drag_session().is_some()
        {
            return;
        }
        let slop = self.ui.tree.gesture_slop(pointer);
        let travel = slop + 14.0;
        let moved = [down[0] + travel, down[1]];

        let _ = self
            .ui
            .dispatch(PointerPhase::Down(PointerButton::Primary).at(pointer, down));
        frames.present(&mut self.ui, STORM_STEP, "drag press");
        let _ = self
            .ui
            .dispatch(PointerPhase::Move([travel, 0.0]).at(pointer, moved));
        let edit = self
            .number
            .edit_key(&self.ui)
            .expect("drag_reload_escape crossed scrub slop");
        assert!(
            self.ui.tree.pointer_capture(pointer).is_some(),
            "active drag lost pointer capture before reload"
        );
        frames.present(&mut self.ui, STORM_STEP, "drag active");

        let width = 44 + mode % 43;
        let source = FIXTURE.replace("70%", &format!("{width}%"));
        self.ui.reload(parse_blueprint(&source).unwrap()).unwrap();
        assert_eq!(
            node(&self.ui, "panel"),
            panel,
            "mid-drag reload changed keyed identity"
        );
        assert_eq!(
            self.number.edit_key(&self.ui),
            Some(edit),
            "mid-drag compatible reload dropped active edit lease"
        );
        frames.present(&mut self.ui, STORM_STEP, "drag after reload");

        if (mode >> 1) & 1 == 0 {
            let stroke = KeyStroke::logical(KeyCode::Escape, Default::default());
            let _ = self.ui.dispatch(InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            });
            let _ = self.ui.dispatch(InputEvent::KeyUp { stroke });
        } else {
            let _ = self.ui.dispatch(InputEvent::PointerCancel { id: pointer });
        }
        frames.present(&mut self.ui, STORM_STEP, "drag cancel");
        check_scrub_terminal(&mut self.ui, edit, pointer, EditPhase::Cancel);
        let _ = self
            .ui
            .dispatch(PointerPhase::Up(PointerButton::Primary).at(pointer, moved));
        frames.present(&mut self.ui, STORM_STEP, "drag stale release");

        assert!(
            self.number.edit_key(&self.ui).is_none(),
            "drag_reload_escape left a live draft after cancel"
        );
        self.number.on_scrub_cancelled();
        assert!(
            self.ui.tree.pointer_capture(pointer).is_none(),
            "drag_reload_escape leaked pointer capture after cancel"
        );
        self.observed.drag_reload_escapes += 1;
    }

    fn toggle_preferences(&mut self, mask: u8, frames: &mut FrameAudit<'_>) {
        let bits = if mask & 0b111 == 0 {
            0b111
        } else {
            mask & 0b111
        };
        if bits & 1 != 0 {
            self.high_contrast = !self.high_contrast;
        }
        if bits & 2 != 0 {
            self.rtl = !self.rtl;
        }
        if bits & 4 != 0 {
            self.reduced_motion = !self.reduced_motion;
        }
        self.sync_preferences();
        frames.present(&mut self.ui, STORM_STEP, "preferences");
        assert_eq!(
            self.ui.tree.root_direction().is_rtl(),
            self.rtl,
            "live RTL preference toggle failed"
        );
        assert_eq!(
            self.ui.tree.reduced_motion(),
            self.reduced_motion,
            "live reduced-motion preference toggle failed"
        );
        self.observed.preference_toggles += 1;
        if self
            .overlay
            .as_ref()
            .is_some_and(|layer| self.ui.tree.layers().contains(layer.popup))
        {
            self.observed.preference_toggles_with_overlay += 1;
        }
    }

    fn sync_preferences(&mut self) {
        let locale = if self.rtl { Some("ar") } else { Some("en") };
        self.ui
            .store
            .set_system_locale(locale, document_direction(locale));
        let mut env = SurfaceEnvironment::new(
            self.ui.viewport(),
            self.ui.scale_factor(),
            self.ui.scale_factor(),
        );
        env.high_contrast = self.high_contrast;
        env.reduced_motion = Some(self.reduced_motion);
        self.ui
            .store
            .set_surface_metrics(&self.ui.tree, self.ui.root(), env);
        self.ui.tree.set_reduced_motion(self.reduced_motion);
    }

    fn accesskit_action(&mut self, mode: u8) {
        use fret_a11y::accesskit::Action;

        match mode % 5 {
            0 => {
                let target = if mode & 8 == 0 {
                    node(&self.ui, "editor")
                } else {
                    self.drag_handle
                };
                if self
                    .ui
                    .dispatch_surface_audit_accesskit_action(target, Action::Focus, None)
                    == Some(true)
                {
                    assert_eq!(
                        self.ui.tree.focused(),
                        Some(target),
                        "AccessKit Focus did not focus target"
                    );
                    self.observed.accesskit_actions += 1;
                }
                self.number.on_programmatic_blur(&self.ui);
            }
            1 => {
                let target = self
                    .overlay
                    .as_ref()
                    .filter(|layer| self.ui.tree.layers().contains(layer.popup))
                    .map_or(self.drag_handle, |layer| layer.popup);
                if self
                    .ui
                    .dispatch_surface_audit_accesskit_action(target, Action::Click, None)
                    == Some(true)
                {
                    self.observed.accesskit_actions += 1;
                }
                self.number.on_programmatic_blur(&self.ui);
            }
            step => {
                let _ =
                    self.number
                        .apply_accesskit_action(&mut self.ui, step - 2, &mut self.observed);
            }
        }
    }
}

fn check_scrub_terminal(
    ui: &mut FretTester,
    edit: EditKey,
    pointer: PointerId,
    expected: EditPhase,
) -> ChangeSource {
    let actions = ui.take_output().actions;
    let mut terminals = actions.iter().filter_map(|action| match action {
        UiAction::SetPath {
            tx,
            phase: phase @ (EditPhase::Cancel | EditPhase::Commit),
            source_kind,
            ..
        } if tx.0 == edit.tx => Some((*phase, *source_kind)),
        _ => None,
    });
    let (actual, source) = terminals
        .next()
        .unwrap_or_else(|| panic!("missing scrub terminal before cleanup for {edit:?}"));
    assert_eq!(actual, expected, "scrub terminal for {edit:?}");
    assert_eq!(
        terminals.next(),
        None,
        "duplicate scrub terminal for {edit:?}"
    );
    assert_eq!(
        ui.base.state(edit.control).unwrap().edit_key(),
        (expected == EditPhase::Commit).then_some(edit),
        "scrub receipt identity after {expected:?}"
    );
    assert!(
        ui.tree.pointer_capture(pointer).is_none(),
        "captured pointer after {expected:?}"
    );
    source
}
