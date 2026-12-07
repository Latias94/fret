use std::time::Duration;

use fret_base::{ControlEvent, ControlInput, WriteOutcome};
use fret_core::{
    ChangeSource, InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, NodeStyle, PointerButton,
    PointerId, SeatId, UiTree,
    input::{GamepadAxis, PointerPhase},
    layout::{Length, ViewportMetrics},
};
use fret_data::{
    BlueprintDraft, NodeAddress, PatchOp, SandboxPolicy, ValidationKind, parse_blueprint,
};

use super::{
    Observations, UiOp,
    collections::{VariableList, VirtualTree},
    fixture::{self, FIXTURE, node, spawn_drag_handle},
    number::NumberEditor,
    overlay::Overlay,
};
use crate::{
    FretTester,
    invariants::{ReplayAudit, assert_retired_identity},
};

#[cfg(test)]
mod properties;

const MAX_FOLLOW_UP_FRAMES: usize = 4;
const STEP: Duration = Duration::from_millis(16);
const STORM_STEP: Duration = Duration::from_millis(8);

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
    for op in std::iter::once(None).chain(ops.into_iter().map(Some)) {
        if let Some(op) = op {
            checking(Some(op), "operation");
            oracle.apply(op);
        }
        // Editor caret reveal can move a virtual viewport during layout. The runtime
        // requests a follow-up frame to reconcile the new window before it settles.
        let mut elapsed = STEP;
        for follow_up in 0..=MAX_FOLLOW_UP_FRAMES {
            checking(op, "present");
            oracle.ui.pump(elapsed).expect("present the oracle surface");
            checking(op, "topology and AccessKit replay");
            oracle.ui.assert_surface_invariants();
            if !oracle.ui.tree.take_anim_frame_request() {
                break;
            }
            checking(op, "frame scheduling");
            assert!(
                follow_up < MAX_FOLLOW_UP_FRAMES,
                "oracle surface kept requesting follow-up frames"
            );
            elapsed = Duration::ZERO;
        }
        checking(op, "clean-cache layout");
        oracle.ui.assert_layout_equivalent();
        checking(op, "variable list");
        oracle.list.check(&oracle.ui, &mut oracle.observed);
        checking(op, "virtual tree");
        oracle.outline.check(&oracle.ui, &mut oracle.observed);
        checking(op, "controlled write");
        oracle.number.check(&oracle.ui, &mut oracle.observed);
        checking(op, "overlay");
        if let Some(layer) = &mut oracle.overlay {
            layer.check(&oracle.ui, &mut oracle.observed);
        }
        checking(op, "edit output");
        let _ = oracle.ui.take_output();
        oracle.check_replay(op, &mut checking);
    }
    checking(None, "edit teardown");
    oracle
        .ui
        .with_mount(|tree, _, base, mount| base.cancel_mount_edits(tree, mount))
        .unwrap();
    let _ = oracle.ui.take_output();
    oracle.check_replay(None, &mut checking);
    checking(None, "edit terminal count");
    oracle
        .ui
        .replay_audit
        .as_ref()
        .unwrap()
        .finish(&mut oracle.observed);
    oracle.observed
}

struct Oracle {
    ui: FretTester,
    number: NumberEditor,
    list: VariableList,
    outline: VirtualTree,
    overlay: Option<Overlay>,
    drag_handle: NodeId,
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
            drag_handle,
            observed: Observations::default(),
        }
    }

    fn apply(&mut self, op: UiOp) {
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
            ResizeViewport(value) => self.ui.set_viewport(ViewportMetrics::new([
                186.0 + f32::from(value % 105),
                200.0 + f32::from(value / 4),
            ])),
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
                    .focus(&mut self.ui, at, cancel, &mut self.observed)
            }
            RenameRow(at) => self.outline.rename(&mut self.ui, at, &mut self.observed),
            ImePreedit => self.outline.preedit(&mut self.ui, &mut self.observed),
            ImeCommit => self.outline.commit(&mut self.ui, &mut self.observed),
            ImeCancel => self.outline.cancel_ime(&mut self.ui, &mut self.observed),
            Pointer(value) if !self.outline.editing() || value % 4 == 1 => self.pointer(value),
            Key(value) if !self.outline.editing() => {
                let _ = self.ui.tree.set_focus_in(self.ui.root(), self.drag_handle);
                let key_code = match value % 3 {
                    0 => KeyCode::Tab,
                    1 => KeyCode::Arrow(fret_core::NavDirection::Down),
                    _ => KeyCode::Space,
                };
                let stroke = KeyStroke::logical(key_code, Default::default());
                let _ = self.ui.dispatch(InputEvent::KeyDown {
                    stroke: stroke.clone(),
                    repeat: false,
                });
                let _ = self.ui.dispatch(InputEvent::KeyUp { stroke });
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
            }
            OpenMatchedLayer => self.open_overlay(true, false, true),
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
            GestureStorm(mode) => self.gesture_storm(mode),
            WriteCaption(value) => {
                let path = self.ui.store.path("caption");
                let text = [
                    "A",
                    "Intrinsic text measurement",
                    "Words wrap at the new width",
                ];
                let _ = self.ui.store.set(path, text[usize::from(value % 3)].into());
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

    fn check_replay(
        &mut self,
        op: Option<UiOp>,
        checking: &mut impl FnMut(Option<UiOp>, &'static str),
    ) {
        let audit = self.ui.replay_audit.as_mut().unwrap();
        checking(op, "gesture winner count");
        audit.assert_gesture_claims(&self.ui.tree);
        checking(op, "edit lease");
        audit.assert_edit_leases(&self.ui.tree, &self.ui.base);
    }

    fn gesture_storm(&mut self, mode: u8) {
        let ui = &mut self.ui;
        if self.outline.editing() || self.number.edit_key(ui).is_some() {
            return;
        }
        let root = ui.root();
        let grip = node(ui, "grip");
        let editor = node(ui, "editor");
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
        ui.pump(STORM_STEP).unwrap();
        let _ = ui.dispatch(PointerPhase::Move([1.0, 0.0]).at(pointer, [down[0] + 1.0, down[1]]));
        ui.pump(STORM_STEP).unwrap();
        let _ = ui.dispatch(PointerPhase::Move([15.0, 0.0]).at(pointer, end));
        let edit = self.number.edit_key(ui).expect("storm crossed scrub slop");
        ui.pump(STORM_STEP).unwrap();

        let up = PointerPhase::Up(button).at(pointer, end);
        match mode % 4 {
            0 | 3 => {
                let _ = ui.dispatch(up.clone());
            }
            1 => {
                let _ = ui.dispatch(InputEvent::PointerCancel { id: pointer });
            }
            _ => {}
        }
        if mode % 4 >= 2 {
            let occupant = ui.tree.occupant_id(grip).unwrap();
            let semantic = ui.tree.semantics_id(grip);
            ui.tree.retire_occupant(grip).unwrap();
            assert_retired_identity(&ui.tree, occupant, semantic);
            assert!(
                ui.tree.pointer_capture(pointer).is_none(),
                "retired scrub capture is live"
            );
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
        ui.pump(STORM_STEP).unwrap();
        let _ = ui.dispatch(up);
        if self.number.edit_key(ui) == Some(edit) {
            assert_eq!(
                ui.base.handle(
                    &mut ui.tree,
                    &mut ui.store,
                    root,
                    ControlInput {
                        target: editor,
                        source: ChangeSource::Touch,
                        seat: SeatId::PRIMARY,
                        event: ControlEvent::Cancel,
                    }
                ),
                Some(edit)
            );
        }
        ui.pump(STORM_STEP).unwrap();
        assert!(
            self.number.edit_key(ui).is_none(),
            "storm left a live draft"
        );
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
}
