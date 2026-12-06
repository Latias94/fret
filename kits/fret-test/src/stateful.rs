//! One bounded operation stream for deterministic properties, corpus replay, and libFuzzer.

mod collections;
mod number;

use std::time::Duration;

use arbitrary::{Arbitrary, Result, Unstructured};
use fret_base::{CONTROL_TAGS, ControlEvent, ControlInput, WriteOutcome};
use fret_core::{
    ChangeSource, FocusMode, InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, NodeStyle,
    PointerButton, PointerId, SeatId, Transform2d, UiTree,
    behaviors::{Layer, LayerKind, Placement, PlacementSize},
    input::{DragKindId, DragPayload, GamepadAxis, PointerPhase},
    layout::{Length, Position, ViewportMetrics},
};
use fret_data::{
    BlueprintDraft, DataStore, NodeAddress, PatchOp, SandboxPolicy, ValidationKind, parse_blueprint,
};

use crate::{
    FretTester,
    invariants::{ReplayAudit, assert_retired_identity},
};
use collections::{VariableList, VirtualTree};
use number::NumberEditor;

const MAX_OPS: usize = 64;
const MAX_FOLLOW_UP_FRAMES: usize = 4;
const STEP: Duration = Duration::from_millis(16);
const STORM_STEP: Duration = Duration::from_millis(8);
const FIXTURE: &str = r#"@fret(1)

extern amount: Number
extern readonly caption: String
action rename(Object)
template Oracle {
    box &surface {
        key: "surface"
        width: 100%
        height: 100%
        flex-direction: "column"
        drag_number &number {
            key: "number"
            value <=> amount
            min: 0
            max: 100
            step: 1
            flex-direction: "row"
            text_input &editor @part(input) {
                key: "editor"
                width: 100px
                height: 24px
                aria-label: "Amount"
            }
            box &grip @part(handle) {
                key: "grip"
                width: 48px
                height: 24px
            }
        }
        tree_view &outline {
            key: "outline"
            row-height: 20
            on rename(request) => emit rename(request)
            width: 164px
            height: 60px
            scroll_view &outline_scroll {
                key: "outline_scroll"
                width: 164px
                height: 60px
                scroll-axis: "vertical"
                host_slot &outline_content @part(content) {
                    key: "outline_content"
                    width: 164px
                }
            }
        }
        scroll_view &list {
            key: "list"
            width: 164px
            height: 55px
            scroll-axis: "vertical"
            host_slot &list_content { key: "list_content" }
        }
        box &panel {
            key: "panel"
            width: 70%
            flex-direction: "row"
            align-items: "baseline"
            text &caption {
                key: "caption"
                text: caption
                width: 65%
                font-size: 14px
            }
            text &unit {
                key: "unit"
                value: "units"
                font-size: 10px
            }
        }
        box &churn {
            key: "churn"
            width: 164px
            height: 24px
        }
    }
}
"#;

/// Operations use small integer domains so arbitrary byte streams stay fast to replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiOp {
    Frame,
    WriteNumber(u8),
    TypeNumber(u8),
    SubmitNumber,
    SubmitAndAck(u8),
    AckNumber(u8),
    RejectNumber {
        keep_draft: bool,
    },
    EchoNumber,
    StaleReceipt,
    Reload(u8),
    Patch {
        width: u8,
        reject: bool,
    },
    LayoutStyle(u8),
    ResizeViewport(u8),
    ListInsert {
        at: u8,
        height: u8,
    },
    ListRemove(u8),
    ListResize {
        at: u8,
        height: u8,
    },
    ListScroll(u8),
    ListPin(u8),
    TreeScroll(u8),
    TreeChange {
        at: u8,
        insert: bool,
    },
    TreeFocus {
        at: u8,
        cancel: bool,
    },
    RenameRow(u8),
    ImePreedit,
    ImeCommit,
    ImeCancel,
    Pointer(u8),
    Key(u8),
    Gamepad(i8),
    OpenLayer {
        hide_when_detached: bool,
        autofocus: bool,
    },
    ClipAnchor,
    DetachAnchor,
    DeleteAnchor,
    RemovalStorm(u8),
    WriteCaption(u8),
    CancelNumber,
    OpenMatchedLayer,
    ResizeAnchor(u8),
    GestureStorm(u8),
}

impl<'a> Arbitrary<'a> for UiOp {
    fn arbitrary(input: &mut Unstructured<'a>) -> Result<Self> {
        use UiOp::*;
        let byte = |input: &mut Unstructured<'_>| Ok(input.bytes(1)?[0]);
        let flag = |input: &mut Unstructured<'_>| Ok(byte(input)? & 1 != 0);
        let opcode = byte(input)?;
        // Preserve the original byte aliases for the pinned corpus.
        match opcode {
            35 => return Ok(OpenMatchedLayer),
            36 => return Ok(ResizeAnchor(byte(input)?)),
            37 => return Ok(GestureStorm(byte(input)?)),
            _ => {}
        }
        Ok(match opcode % 35 {
            0 => Frame,
            1 => WriteNumber(byte(input)?),
            2 => TypeNumber(byte(input)?),
            3 => SubmitNumber,
            4 => SubmitAndAck(byte(input)?),
            5 => AckNumber(byte(input)?),
            6 => RejectNumber {
                keep_draft: flag(input)?,
            },
            7 => EchoNumber,
            8 => StaleReceipt,
            9 => Reload(byte(input)?),
            10 => Patch {
                width: byte(input)?,
                reject: flag(input)?,
            },
            11 => LayoutStyle(byte(input)?),
            12 => ResizeViewport(byte(input)?),
            13 => ListInsert {
                at: byte(input)?,
                height: byte(input)?,
            },
            14 => ListRemove(byte(input)?),
            15 => ListResize {
                at: byte(input)?,
                height: byte(input)?,
            },
            16 => ListScroll(byte(input)?),
            17 => ListPin(byte(input)?),
            18 => TreeScroll(byte(input)?),
            19 => TreeChange {
                at: byte(input)?,
                insert: flag(input)?,
            },
            20 => TreeFocus {
                at: byte(input)?,
                cancel: flag(input)?,
            },
            21 => RenameRow(byte(input)?),
            22 => ImePreedit,
            23 => ImeCommit,
            24 => ImeCancel,
            25 => Pointer(byte(input)?),
            26 => Key(byte(input)?),
            27 => Gamepad(byte(input)? as i8),
            28 => OpenLayer {
                hide_when_detached: flag(input)?,
                autofocus: flag(input)?,
            },
            29 => ClipAnchor,
            30 => DetachAnchor,
            31 => DeleteAnchor,
            32 => RemovalStorm(byte(input)?),
            33 => WriteCaption(byte(input)?),
            _ => CancelNumber,
        })
    }
}

/// Decodes the same operation stream used by corpus replay. Trailing incomplete operations
/// are ignored. Each operation consumes at least one byte.
pub fn decode_ops(bytes: &[u8]) -> Vec<UiOp> {
    decoded_ops(bytes).map(|(op, _)| op).collect()
}

type DecodedOp<'a> = (UiOp, &'a [u8]);

fn decoded_ops(bytes: &[u8]) -> impl Iterator<Item = DecodedOp<'_>> {
    let mut input = Unstructured::new(bytes);
    std::iter::from_fn(move || {
        let start = bytes.len() - input.len();
        let op = UiOp::arbitrary(&mut input).ok()?;
        Some((op, &bytes[start..bytes.len() - input.len()]))
    })
    .take(MAX_OPS)
}

/// Transitions that actually occurred and passed their oracle checks during a replay.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Observations {
    pub preserved_list_anchors: usize,
    pub offscreen_list_pin: bool,
    pub pending_offscreen_focus: usize,
    pub cancelled_offscreen_focus: usize,
    pub revealed_offscreen_focus: usize,
    pub ime_preedit: bool,
    pub ime_row_reuse: bool,
    pub ime_cancelled: bool,
    pub ime_committed: bool,
    pub awaiting_receipt: bool,
    pub immediate_receipts: usize,
    pub delayed_receipts: usize,
    pub rejected_receipts: usize,
    pub stale_receipt_during_edit: bool,
    pub rejected_patches: usize,
    pub rejected_patch_with_preedit: bool,
    pub overlay_anchor_retirements: usize,
    pub overlay_anchor_width_resizes: usize,
    pub clipped_anchors: usize,
    pub detached_anchors: usize,
    pub removal_storm: bool,
    pub gesture_storms: usize,
    pub gesture_winners: usize,
    pub edit_begins: usize,
    pub edit_commits: usize,
    pub edit_cancels: usize,
    pub retired_edit_occupants: usize,
}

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
        let mut store = DataStore::new();
        let amount = store.path("amount");
        let caption = store.path("caption");
        let _ = store.set(amount, 10.0.into());
        let _ = store.set(caption, "Retained layout".into());
        let mut ui = FretTester::mount_with_store(
            parse_blueprint(FIXTURE).unwrap(),
            "Oracle",
            (240.0, 215.0),
            CONTROL_TAGS,
            store,
        )
        .unwrap();
        ui.layout();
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

struct Overlay {
    anchor: NodeId,
    popup: NodeId,
    hide: bool,
    at_anchor: bool,
    open: bool,
    matched_width: Option<f32>,
    resized: bool,
}

impl Overlay {
    fn open(ui: &mut FretTester, hide: bool, autofocus: bool, match_width: bool) -> Self {
        let root = ui.root();
        let style = NodeStyle::default().with(|style| {
            style.position = Position::Absolute;
            style.inset.start = Length::Px(168.0);
            style.inset.top = Length::Px(8.0);
            style.width = Length::Px(16.0);
            style.height = Length::Px(16.0);
            style.focus_mode = FocusMode::All;
        });
        let anchor = ui
            .tree
            .spawn_child(root, NodeKind::Box, style.clone())
            .unwrap();
        let popup = ui.tree.spawn(
            NodeKind::Text("Menu".into()),
            style.with(|style| {
                if match_width {
                    style.width = Length::Px(32.0);
                }
            }),
        );
        ui.layout();
        if autofocus {
            assert!(ui.tree.set_focus_in(root, anchor));
        }
        let kind = if autofocus {
            LayerKind::Menu
        } else {
            LayerKind::HoverCard
        };
        ui.tree
            .open_layer(
                root,
                Layer::new(popup, kind).with(|layer| {
                    layer.anchor = Some(anchor);
                    layer.placement = Some(Placement::default());
                    layer
                        .placement_size
                        .set(PlacementSize::MATCH_ANCHOR_WIDTH, match_width);
                    layer.hide_when_detached = hide;
                    layer.initial_focus = autofocus.then_some(popup);
                }),
            )
            .unwrap();
        if autofocus {
            assert_eq!(ui.tree.focused(), Some(popup), "menu initial focus");
        }
        Self {
            anchor,
            popup,
            hide,
            at_anchor: true,
            open: true,
            matched_width: match_width.then_some(16.0),
            resized: false,
        }
    }

    fn resize_anchor(&mut self, ui: &mut FretTester, width: u8) {
        let width = 24.0 + f32::from(width % 40);
        if self.at_anchor && self.matched_width.is_some_and(|current| current != width) {
            ui.tree
                .node_mut(self.anchor)
                .unwrap()
                .edit_style(|style| {
                    style.width = Length::Px(width);
                })
                .unwrap();
            self.matched_width = Some(width);
            self.resized = true;
        }
    }

    fn displace(&mut self, ui: &mut FretTester, detach: bool) -> bool {
        if !self.at_anchor {
            return false;
        }
        self.at_anchor = false;
        if detach {
            ui.tree.detach_subtree(self.anchor).unwrap();
        } else {
            ui.tree
                .node_mut(self.anchor)
                .unwrap()
                .set_transform(Transform2d {
                    translate: [1_000.0, 0.0],
                    ..Default::default()
                })
                .unwrap();
        }
        self.open = !self.hide;
        assert!(
            ui.tree.kind(self.anchor).is_some(),
            "clipped or detached anchor must stay live"
        );
        true
    }

    fn delete(&mut self, ui: &mut FretTester) -> bool {
        let focused = ui.tree.focused();
        let was_open = ui.tree.layers().contains(self.popup);
        if !ui.tree.remove_subtree(self.anchor) {
            return false;
        }
        self.open = false;
        self.at_anchor = false;
        assert!(
            !ui.tree.layers().contains(self.popup),
            "deleted anchor left its overlay open"
        );
        if [Some(self.anchor), Some(self.popup)].contains(&focused) {
            let fallback = ui.tree.focused().expect("eligible overlay focus recovery");
            assert_ne!(fallback, self.popup, "focus stayed in retired overlay");
        } else {
            assert_eq!(
                ui.tree.focused(),
                focused,
                "non-focusing layer stole focus on deletion"
            );
        }
        was_open
    }

    fn check(&mut self, ui: &FretTester, observed: &mut Observations) {
        assert_eq!(
            ui.tree.layer_surface(self.popup),
            self.open.then_some(ui.root()),
            "overlay anchor policy"
        );
        assert_eq!(
            ui.tree.layer_placement(self.popup).is_some(),
            self.open,
            "settled overlay placement"
        );
        if let Some(width) = self.matched_width.filter(|_| self.open) {
            assert_eq!(
                ui.tree.visual_bounds(self.anchor).unwrap().width,
                width,
                "overlay anchor width"
            );
            assert_eq!(
                ui.tree.local_bounds(self.popup).unwrap().width,
                width,
                "overlay did not match its anchor width"
            );
            observed.overlay_anchor_width_resizes += usize::from(std::mem::take(&mut self.resized));
        }
    }
}

fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree.find_by_key(ui.root(), key).expect(key)
}

fn key(key: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, Default::default()),
        repeat: false,
    }
}

fn spawn_drag_handle(ui: &mut FretTester) -> NodeId {
    let parent = node(ui, "churn");
    let id = ui
        .tree
        .spawn_child(
            parent,
            NodeKind::Text("Drag".into()),
            NodeStyle::default().with(|style| {
                style.width = Length::Px(32.0);
                style.height = Length::Px(20.0);
                style.focus_mode = FocusMode::All;
            }),
        )
        .unwrap();
    ui.tree.set_drag_source(
        id,
        Some(DragPayload {
            kind: DragKindId(1),
            handles: [1].into_iter().collect(),
            effect: Default::default(),
            text: None,
        }),
    );
    id
}

#[cfg(test)]
mod properties {
    use std::{
        cell::RefCell,
        mem,
        panic::{self, AssertUnwindSafe},
        sync::Once,
    };

    use super::*;
    use crate::ddmin;
    use fret_core::{EditPhase, UiAction};

    fn start_number_edit() -> (Oracle, UiAction) {
        let mut oracle = Oracle::new();
        oracle.ui.pump(STEP).unwrap();
        oracle.number.edit(&mut oracle.ui, 42);
        let begin = oracle
            .ui
            .take_output()
            .actions
            .into_iter()
            .find(|action| {
                matches!(
                    action,
                    UiAction::SetPath {
                        phase: EditPhase::Begin,
                        ..
                    }
                )
            })
            .expect("published numeric Begin");
        oracle.check_replay(None, &mut |_, _| {});
        (oracle, begin)
    }

    #[test]
    #[should_panic(expected = "multiple edit terminals")]
    fn a_cancel_after_a_published_commit_fails_the_lifecycle_oracle() {
        let (mut oracle, mut begin) = start_number_edit();
        oracle.number.submit(&mut oracle.ui);
        let UiAction::SetPath { phase, .. } = &mut begin else {
            unreachable!()
        };
        *phase = EditPhase::Cancel;
        oracle.ui.tree.emit_action(begin);
        let _ = oracle.ui.take_output();
    }

    #[test]
    #[should_panic(expected = "missing edit terminal")]
    fn a_dropped_cancel_fails_the_lifecycle_oracle() {
        let (mut oracle, _) = start_number_edit();
        oracle.number.cancel(&mut oracle.ui);
        let drained: Vec<_> = oracle.ui.tree.drain_actions().collect();
        assert!(matches!(
            drained.as_slice(),
            [UiAction::SetPath {
                phase: EditPhase::Cancel,
                ..
            }]
        ));
        oracle
            .ui
            .replay_audit
            .as_ref()
            .unwrap()
            .finish(&mut oracle.observed);
    }

    #[test]
    #[should_panic(expected = "edit lease refers to a retired occupant")]
    fn an_edit_lease_left_live_after_editor_rebinding_fails() {
        let (mut oracle, _) = start_number_edit();
        let editor = node(&oracle.ui, "editor");
        let edit = oracle.number.edit_key(&oracle.ui).unwrap();
        oracle.ui.tree.retire_occupant(editor).unwrap();
        // Omit the Base retirement pass to simulate a surviving controller lease.
        assert_eq!(oracle.number.edit_key(&oracle.ui), Some(edit));
        oracle.check_replay(None, &mut |_, _| {});
    }

    #[derive(Debug, PartialEq, Eq)]
    struct AssertionTag {
        oracle: &'static str,
        operation: Option<mem::Discriminant<UiOp>>,
        site: Option<(String, u32, u32)>,
    }

    struct Failure {
        tag: AssertionTag,
        message: String,
    }

    enum CaptureSite {
        Idle,
        Armed,
        Recorded(Option<(String, u32, u32)>),
    }

    thread_local! {
        static ASSERTION_SITE: RefCell<CaptureSite> = const { RefCell::new(CaptureSite::Idle) };
    }

    fn failure(replay: impl FnOnce(&mut dyn FnMut(Option<UiOp>, &'static str))) -> Option<Failure> {
        // Preserve the panic hook for threads outside a replay. The assertion location is
        // stable when shrinking changes the IDs or geometry in the panic message.
        static INSTALL_HOOK: Once = Once::new();
        INSTALL_HOOK.call_once(|| {
            let previous = panic::take_hook();
            panic::set_hook(Box::new(move |info| {
                let captured = ASSERTION_SITE.with_borrow_mut(|state| {
                    if matches!(state, CaptureSite::Idle) {
                        return false;
                    }
                    *state = CaptureSite::Recorded(
                        info.location()
                            .map(|site| (site.file().to_owned(), site.line(), site.column())),
                    );
                    true
                });
                if !captured {
                    previous(info);
                }
            }));
        });
        ASSERTION_SITE.replace(CaptureSite::Armed);
        let (mut operation, mut oracle) = (None, "fixture");
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            replay(&mut |op, check| {
                operation = op.as_ref().map(mem::discriminant);
                oracle = check;
            });
        }));
        let capture = ASSERTION_SITE.replace(CaptureSite::Idle);
        let payload = result.err()?;
        let site = match capture {
            CaptureSite::Recorded(site) => site,
            _ => None,
        };
        let message = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("non-string panic payload");
        Some(Failure {
            tag: AssertionTag {
                oracle,
                operation,
                site,
            },
            message: message.to_owned(),
        })
    }

    fn shrink<'a>(
        program: &[DecodedOp<'a>],
        tag: &AssertionTag,
        replay: impl Fn(&[DecodedOp<'_>]) -> Option<Failure>,
    ) -> Vec<DecodedOp<'a>> {
        ddmin(program, |candidate| {
            replay(candidate).is_some_and(|failure| failure.tag == *tag)
        })
        .expect("the original assertion must reproduce")
    }

    fn corpus_bytes(program: &[DecodedOp<'_>]) -> Vec<u8> {
        program
            .iter()
            .flat_map(|(_, bytes)| bytes.iter().copied())
            .collect()
    }

    #[test]
    fn shrink_preserves_the_assertion_when_prefix_operations_change_its_values() {
        let program: Vec<_> = decoded_ops(&[0, 11, 1, 46, 2, 11]).collect();
        let replay = |program: &[DecodedOp<'_>]| {
            failure(|checking| {
                let mut x = 0;
                for &(op, _) in program {
                    checking(Some(op), "layout");
                    match op {
                        UiOp::Frame => x += 8,
                        UiOp::LayoutStyle(1) => {
                            assert!(x > 0, "unrelated assertion at coordinate {x}")
                        }
                        UiOp::LayoutStyle(2) => panic!("layout drift at coordinate {x}"),
                        _ => unreachable!(),
                    }
                }
            })
        };
        let original = replay(&program).unwrap();
        let different = replay(&program[1..]).unwrap();
        assert_ne!(different.tag, original.tag);
        let minimized = shrink(&program, &original.tag, replay);
        let shrunk = replay(&minimized).unwrap();
        assert_eq!(shrunk.tag, original.tag);
        assert_ne!(shrunk.message, original.message);
        assert_eq!(corpus_bytes(&minimized), [46, 2]);
        assert_eq!(
            decode_ops(&corpus_bytes(&minimized)),
            [UiOp::LayoutStyle(2)]
        );
    }

    #[test]
    fn arbitrary_programs_preserve_the_surface() {
        // SplitMix64 gives a repeatable stream with coverage across the entire byte domain.
        let mut state = 0x945c_608b_f8c3_178au64;
        for case in 0..24 {
            let bytes: [u8; 32] = std::array::from_fn(|_| {
                state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let mut word = state;
                word = (word ^ (word >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                word = (word ^ (word >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                (word ^ (word >> 31)) as u8
            });
            let program: Vec<_> = decoded_ops(&bytes).collect();
            let replay = |program: &[DecodedOp<'_>]| {
                failure(|checking| {
                    run(program.iter().map(|&(op, _)| op), checking);
                })
            };
            if let Some(original) = replay(&program) {
                let minimized = shrink(&program, &original.tag, replay);
                let ops: Vec<_> = minimized.iter().map(|&(op, _)| op).collect();
                panic!(
                    "case {case} failed {:?}\n{}\nminimized operations: {ops:#?}\nshrunk corpus bytes: {:?}\noriginal input bytes: {bytes:?}",
                    original.tag,
                    original.message,
                    corpus_bytes(&minimized),
                );
            }
        }
    }
}
