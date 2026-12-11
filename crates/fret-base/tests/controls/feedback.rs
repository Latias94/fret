use crate::fixture::find_by_key;

use crate::common::key_down as key;

use std::time::Duration;

use fret_base::{
    BaseRuntime, ControlAttachErrorKind, ControlEvent, ControlId, ControlInput, PartId, Toast,
    ToastId, ToastTimer, UiSurfaceRuntime, WriteOutcome, WriteRejection,
};
use fret_core::{
    ChangeSource, InputEvent, KeyCode, NodeId, PointerButton, PointerId, PseudoState, SeatId,
    UiAction, UiTree,
    behaviors::PlacementTarget,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    frame::{SurfaceFrame, SurfaceFrameInput, SurfaceFrameResult},
    parse_blueprint,
    patch::MountedBlueprint,
};

const QUARRY: &str = r#"
@fret(1)
action request_gate(Bool) = "request_gate"
action seal_record() = "seal_record"
extern gate_open: Bool
extern level: Int
skin GateSkin {
    when .open { opacity: 0.9 }
}
component ControlledGate() wraps headless::Dialog {
    event open_change(Bool)
    dialog &gate(key: "gate", open: gate_open) {
        row &lever(key: "lever", w: 40px, h: 24px, a11y_label: "Open gate") as export part trigger
        row &alcove(key: "alcove", w: 120px, h: 74px, skin: GateSkin) as export part content {
            row(w: 50px, h: 24px, a11y_label: "Close gate") as export part close
        }
    }
}
export component Quarry() {
    col(w: 420px, h: 340px) {
        ControlledGate &gate {
            on open_change(open) => emit request_gate(open)
        }
        alert_dialog &warning(key: "warning", dismiss_on_backdrop: true) {
            row(w: 40px, h: 24px) as export part trigger
            row(w: 120px, h: 72px) as export part content {
                button &seal(key: "seal", value: "Apply", w: 42px, h: 24px) {
                    on click => emit seal_record()
                }
                row(w: 50px, h: 24px, a11y_label: "Keep record") as export part safe_action
            }
        }
        sheet &docket(key: "docket", side: "left") {
            row(w: 40px, h: 24px) as export part trigger
            row(w: 90px, h: 64px) as export part content {
                row(w: 32px, h: 20px) as export part close
            }
        }
        drawer &trough(key: "trough", side: "bottom") {
            row(w: 40px, h: 24px) as export part trigger
            row(w: 130px, h: 65px) as export part content {
                row(w: 84px, h: 28px) as export part handle
            }
        }
        popover &sample(key: "sample") {
            row(w: 40px, h: 24px) as export part trigger
            row(w: 110px, h: 44px) as export part content {
                row(w: 36px, h: 24px) as export part close
            }
        }
        row(h: 32px) {
            tooltip &grain(key: "grain", w: 100px, follow_cursor: true) {
                row(w: 42px, h: 26px, a11y_label: "Grain") as export part trigger
                row(w: 80px, h: 28px) as export part content {
                    text("Grain detail")
                }
            }
            hover_card &vein(key: "vein", w: 110px, placement_gap: 24) {
                row(w: 46px, h: 26px, a11y_label: "Vein") as export part trigger
                row(w: 90px, h: 32px) as export part content {
                    text("Vein detail")
                }
            }
        }
        toast_viewport &ledger(key: "ledger", w: 160px, queue_capacity: 4, peek_size: 6) {
            row(w: 70px, h: 22px, a11y_label: "All notices") as export part trigger
            row(w: 140px, h: 28px) as export part item {
                text("") as export part message
                row(w: 28px, h: 20px, a11y_label: "Review") as export part toast_action
                row(w: 28px, h: 20px, a11y_label: "Dismiss") as export part toast_dismiss
            }
            row(w: 140px, h: 28px) as export part item {
                text("") as export part message
                row(w: 28px, h: 20px, a11y_label: "Review") as export part toast_action
                row(w: 28px, h: 20px, a11y_label: "Dismiss") as export part toast_dismiss
            }
            row(w: 140px, h: 28px) as export part item {
                text("") as export part message
                row(w: 28px, h: 20px, a11y_label: "Review") as export part toast_action
                row(w: 28px, h: 20px, a11y_label: "Dismiss") as export part toast_dismiss
            }
        }
        meter &grade(
            key: "grade",
            value: level,
            w: 90px,
            h: 12px,
            minimum: 0,
            maximum: 100,
            low: 20,
            high: 85,
            optimum: 10,
        )
    }
}
"#;

const TIDEPOOL: &str = r#"
@fret(1)
action steer_hatch(Bool) = "steer_hatch"
action confirm_marker() = "confirm_marker"
extern gate_open: Bool
extern level: Int
skin HatchSkin {
    when .open { opacity: 0.85 }
}
component ControlledHatch() wraps headless::Dialog {
    event open_change(Bool)
    dialog &hatch(key: "hatch", open: gate_open) {
        row {
            row &rope(
                key: "rope",
                w: 48px,
                h: 22px,
                a11y_label: "Open hatch",
            ) as export part trigger
        }
        row {
            row &cabin(key: "cabin", w: 132px, h: 72px, skin: HatchSkin) as export part content {
                row {
                    row(w: 44px, h: 22px, a11y_label: "Close hatch") as export part close
                }
            }
        }
    }
}
export component Tidepool() {
    col(w: 420px, h: 340px) {
        col(h: 124px) {
            ControlledHatch &hatch {
                on open_change(open) => emit steer_hatch(open)
            }
            alert_dialog &buoy(key: "buoy", dismiss_on_backdrop: true) {
                row {
                    row(w: 48px, h: 22px) as export part trigger
                }
                col(w: 116px, h: 70px) as export part content {
                    button &marker(key: "marker", value: "Mark", w: 48px, h: 24px) {
                        on click => emit confirm_marker()
                    }
                    row {
                        row(w: 52px, h: 22px, a11y_label: "Leave marker") as export part safe_action
                    }
                }
            }
            sheet &sail(key: "sail", side: "left") {
                row {
                    row(w: 48px, h: 22px) as export part trigger
                }
                row(w: 92px, h: 66px) as export part content {
                    row {
                        row(w: 40px, h: 22px) as export part close
                    }
                }
            }
            drawer &locker(key: "locker", side: "bottom") {
                row {
                    row(w: 48px, h: 22px) as export part trigger
                }
                row(w: 132px, h: 66px) as export part content {
                    row {
                        row(w: 86px, h: 28px) as export part handle
                    }
                }
            }
            popover &kelp(key: "kelp") {
                row {
                    row(w: 48px, h: 22px) as export part trigger
                }
                row(w: 108px, h: 44px) as export part content {
                    row {
                        row(w: 38px, h: 24px) as export part close
                    }
                }
            }
        }
        row(h: 34px) {
            row(w: 102px) {
                tooltip &shell(key: "shell", w: 98px, follow_cursor: true) {
                    text("Shell", selectable: false, hit: .opaque, w: 52px, h: 24px) as export part trigger
                    row {
                        row(w: 84px, h: 28px) as export part content {
                            text("Shell detail")
                        }
                    }
                }
            }
            hover_card &coral(key: "coral", w: 110px, placement_gap: 24) {
                row {
                    text("Coral", selectable: false, hit: .opaque, w: 50px, h: 24px) as export part trigger
                }
                row {
                    row(w: 94px, h: 32px) as export part content {
                        text("Coral detail")
                    }
                }
            }
        }
        toast_viewport &rack(key: "rack", w: 166px, queue_capacity: 4, peek_size: 6) {
            row {
                row(w: 68px, h: 20px, a11y_label: "Notifications") as export part trigger
            }
            col(w: 150px) {
                row(w: 150px, h: 26px) as export part item {
                    row {
                        text("") as export part message
                    }
                    row(w: 68px) {
                        row(w: 28px, h: 20px, a11y_label: "Remove") as export part toast_dismiss
                        row(w: 30px, h: 20px, a11y_label: "Read") as export part toast_action
                    }
                }
                row(w: 150px, h: 26px) as export part item {
                    row {
                        text("") as export part message
                    }
                    row(w: 68px) {
                        row(w: 28px, h: 20px, a11y_label: "Remove") as export part toast_dismiss
                        row(w: 30px, h: 20px, a11y_label: "Read") as export part toast_action
                    }
                }
                row(w: 150px, h: 26px) as export part item {
                    row {
                        text("") as export part message
                    }
                    row(w: 68px) {
                        row(w: 28px, h: 20px, a11y_label: "Remove") as export part toast_dismiss
                        row(w: 30px, h: 20px, a11y_label: "Read") as export part toast_action
                    }
                }
            }
        }
        row {
            meter &depth(
                key: "depth",
                value: level,
                w: 94px,
                h: 14px,
                minimum: 0,
                maximum: 100,
                low: 20,
                high: 85,
                optimum: 10,
            )
        }
    }
}
"#;

struct Skin {
    source: &'static str,
    template: &'static str,
    dialog: &'static str,
    alert: &'static str,
    sheet: &'static str,
    drawer: &'static str,
    popover: &'static str,
    tooltip: &'static str,
    hover: &'static str,
    toasts: &'static str,
    meter: &'static str,
    request: &'static str,
}

const SKINS: [Skin; 2] = [
    Skin {
        source: QUARRY,
        template: "Quarry",
        dialog: "gate",
        alert: "warning",
        sheet: "docket",
        drawer: "trough",
        popover: "sample",
        tooltip: "grain",
        hover: "vein",
        toasts: "ledger",
        meter: "grade",
        request: "request_gate",
    },
    Skin {
        source: TIDEPOOL,
        template: "Tidepool",
        dialog: "hatch",
        alert: "buoy",
        sheet: "sail",
        drawer: "locker",
        popover: "kelp",
        tooltip: "shell",
        hover: "coral",
        toasts: "rack",
        meter: "depth",
        request: "steer_hatch",
    },
];

struct Harness {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
    text: TextLayoutCache,
    frame: u64,
}

impl Harness {
    fn new(skin: &Skin) -> Self {
        Self::from_source(skin.source, skin.template)
    }

    fn from_source(source: &str, template: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (path, value) in [
            ("gate_open", UiValue::Bool(false)),
            ("level", UiValue::I64(10)),
            ("shifted", UiValue::Bool(false)),
        ] {
            let path = store.path(path);
            let _ = store.set(path, value);
        }
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                template,
                Default::default(),
            )
            .unwrap();
        let mut harness = Self {
            tree,
            store,
            runtime,
            mount,
            text: TextLayoutCache::new(),
            frame: 0,
        };
        harness.layout();
        harness
    }

    fn root(&self) -> NodeId {
        self.mount.root()
    }

    fn control(&self, name: &str) -> ControlId {
        self.runtime
            .control(
                self.mount
                    .live_nodes()
                    .find(|&node| {
                        crate::fixture::matches_key(
                            &self.tree,
                            &self.store,
                            &self.mount,
                            node,
                            name,
                        )
                    })
                    .unwrap(),
            )
            .unwrap()
    }

    fn part(&self, control: ControlId, part: &'static str) -> NodeId {
        self.runtime
            .state(control)
            .unwrap()
            .part(PartId(part))
            .unwrap()
    }

    fn card_part(&self, control: ControlId, card: NodeId, part: &'static str) -> NodeId {
        self.runtime
            .state(control)
            .unwrap()
            .parts()
            .iter()
            .find(|binding| {
                binding.owner.part == PartId(part)
                    && std::iter::successors(Some(binding.node), |&node| self.tree.parent(node))
                        .any(|node| node == card)
            })
            .unwrap()
            .node
    }

    fn focus(&mut self, node: NodeId) {
        let root = self.root();
        assert!(self.tree.set_focus_for_seat(root, SeatId::PRIMARY, node));
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([420.0, 340.0])).with_text(&mut self.text, 1.0),
        );
    }

    fn advance(&mut self, millis: u64) {
        self.frame += 1;
        self.runtime.advance(
            &mut self.tree,
            &mut self.store,
            self.frame,
            Duration::from_millis(millis),
        );
        self.layout();
    }

    fn surface_frame(&mut self, millis: u64) -> SurfaceFrameResult {
        let input = SurfaceFrameInput::new(
            self.root(),
            ViewportMetrics::new([420.0, 340.0]),
            1.0,
            Duration::from_millis(millis).as_secs_f32(),
        );
        UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text: &mut self.text,
                paint_cache: &mut Default::default(),
                draw_list: &mut Default::default(),
            },
            &mut self.runtime,
        )
        .step(input, [&mut self.mount])
        .unwrap()
    }

    fn dispatch(&mut self, event: InputEvent) -> bool {
        let root = self.root();
        self.runtime
            .dispatch(
                &mut self.tree,
                &mut self.store,
                root,
                event,
                Default::default(),
            )
            .consumed
    }

    fn activate(&mut self, node: NodeId) -> fret_base::EditKey {
        let root = self.root();
        let edit = self
            .runtime
            .handle(
                &mut self.tree,
                &mut self.store,
                root,
                ControlInput {
                    target: node,
                    source: ChangeSource::Keyboard,
                    seat: SeatId::PRIMARY,
                    event: ControlEvent::Activate,
                },
            )
            .unwrap();
        self.layout();
        edit
    }

    fn open(&self, control: ControlId) -> bool {
        self.runtime
            .overlay_state(&self.tree, control)
            .unwrap()
            .presented
    }

    fn point(&self, node: NodeId) -> [f32; 2] {
        crate::common::center(&self.tree, node)
    }

    fn move_pointer(&mut self, point: [f32; 2]) {
        let _ = self.dispatch(InputEvent::PointerMove {
            id: PointerId::Mouse,
            point,
            delta: [0.0; 2],
        });
    }

    fn press(&mut self, point: [f32; 2]) -> bool {
        self.dispatch(InputEvent::PointerDown {
            id: PointerId::Mouse,
            point,
            button: PointerButton::Primary,
        })
    }

    fn release(&mut self, point: [f32; 2]) -> bool {
        self.dispatch(InputEvent::PointerUp {
            id: PointerId::Mouse,
            point,
            button: PointerButton::Primary,
        })
    }

    fn actions(&mut self) -> Vec<UiAction> {
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>()
    }

    fn acknowledge(&mut self, key: fret_base::EditKey, outcome: WriteOutcome) {
        assert!(
            self.runtime
                .acknowledge_write(&mut self.tree, &mut self.store, key, outcome)
        );
        self.layout();
    }

    fn toast(&self, viewport: ControlId, id: ToastId) -> fret_base::ToastPresentation<'_> {
        self.runtime
            .toast_presentations(viewport)
            .find(|entry| entry.id == id)
            .unwrap()
    }

    fn assert_toast_wake(&self, after_ms: Option<u64>) {
        const NOW: u64 = 9_000_000_000;
        let root = self.root();
        let expected = after_ms.map_or(fret_core::WakeDemand::Parked, |ms| {
            fret_core::WakeDemand::OneShotDeadline {
                deadline_ns: NOW + ms * 1_000_000,
            }
        });
        assert_eq!(self.tree.surface_wake_demand(root, NOW).demand, expected);
        assert_eq!(
            self.runtime
                .surface_timer_wake_demand(&self.tree, root, NOW)
                .demand,
            expected
        );
    }

    fn push(&mut self, viewport: ControlId, toast: Toast) -> ToastId {
        let id = self
            .runtime
            .push_toast(&mut self.tree, viewport, toast)
            .unwrap();
        self.layout();
        id
    }
}

fn accept(open: bool, revision: u64) -> WriteOutcome {
    WriteOutcome::Accepted {
        canonical: UiValue::Bool(open),
        revision,
    }
}

#[test]
fn overlay_receipts_and_safe_focus_work_in_replacement_skins() {
    for skin in &SKINS {
        let mut ui = Harness::new(skin);
        let dialog = ui.control(skin.dialog);
        let trigger = ui.part(dialog, "trigger");
        let content = ui.part(dialog, "content");
        let close = ui.part(dialog, "close");
        ui.focus(trigger);
        let open = ui.activate(trigger);
        assert!(!ui.open(dialog));
        let action = ui.actions().pop().unwrap();
        assert_eq!(ui.runtime.edit_key_for_action(&action), Some(open));
        assert!(
            matches!(action, UiAction::Trigger { action, payload: Some(UiValue::Bool(true)), .. }
            if ui.store.action_interner().resolve(action) == Some(skin.request))
        );
        ui.acknowledge(open, accept(true, 1));
        assert!(ui.open(dialog));
        assert_eq!(ui.tree.focused(), Some(close));
        let modal = ui.tree.semantic_node(content).unwrap();
        assert_eq!(modal.role, SemanticsRole::Dialog);
        assert!(modal.flags.contains(SemanticsFlags::MODAL));

        assert!(ui.dispatch(key(KeyCode::Escape)));
        assert!(ui.open(dialog));
        let attempted = ui.actions().pop().unwrap();
        let dismissal = ui.runtime.edit_key_for_action(&attempted).unwrap();
        assert!(matches!(
            attempted,
            UiAction::Trigger {
                payload: Some(UiValue::Bool(false)),
                ..
            }
        ));
        ui.acknowledge(
            dismissal,
            WriteOutcome::Rejected(WriteRejection {
                code: "busy".into(),
                message: "Wait for save".into(),
            }),
        );
        assert!(ui.open(dialog));
        assert_eq!(ui.tree.focused(), Some(close));

        let backdrop = [410.0, 329.0];
        assert!(ui.press(backdrop));
        assert!(ui.release(backdrop));
        let attempted = ui.actions().pop().unwrap();
        let dismissal = ui.runtime.edit_key_for_action(&attempted).unwrap();
        ui.acknowledge(dismissal, accept(false, 2));
        assert!(!ui.open(dialog));
        assert_eq!(ui.tree.focused(), Some(trigger));

        let alert = ui.control(skin.alert);
        let opener = ui.part(alert, "trigger");
        let safe = ui.part(alert, "safe_action");
        ui.focus(opener);
        ui.activate(opener);
        assert_eq!(ui.tree.focused(), Some(safe));
        assert_eq!(
            ui.tree
                .semantic_node(ui.part(alert, "content"))
                .unwrap()
                .role,
            SemanticsRole::AlertDialog
        );
        assert!(ui.press(backdrop));
        assert!(ui.release(backdrop));
        assert!(ui.open(alert));
        assert!(ui.actions().is_empty());
        ui.activate(safe);
        assert!(!ui.open(alert));
        assert_eq!(ui.tree.focused(), Some(opener));

        let sheet = ui.control(skin.sheet);
        ui.activate(ui.part(sheet, "trigger"));
        assert_eq!(
            ui.tree.visual_bounds(ui.part(sheet, "content")).unwrap().x,
            0.0
        );
        assert!(ui.dispatch(key(KeyCode::Escape)));
        assert!(!ui.open(sheet));

        let popover = ui.control(skin.popover);
        let popover_trigger = ui.part(popover, "trigger");
        ui.activate(popover_trigger);
        let popup = ui.part(popover, "content");
        assert_eq!(
            ui.tree.layer_placement(popup).unwrap().target,
            PlacementTarget::Anchor(popover_trigger)
        );
        ui.tree
            .node_mut(popover_trigger)
            .unwrap()
            .edit_style(|style| style.display = fret_core::layout::Display::None)
            .unwrap();
        ui.layout();
        ui.advance(0);
        let state = ui.runtime.overlay_state(&ui.tree, popover).unwrap();
        assert!(state.requested_open && !state.presented);
        assert!(ui.actions().is_empty());
    }
}

#[test]
fn drawer_swipe_cancel_and_capture_loss_preserve_open_intent() {
    for skin in &SKINS {
        let mut ui = Harness::new(skin);
        let drawer = ui.control(skin.drawer);
        let trigger = ui.part(drawer, "trigger");
        let handle = ui.part(drawer, "handle");
        let content = ui.part(drawer, "content");
        ui.focus(trigger);
        ui.activate(trigger);
        let original = ui.tree.visual_bounds(content).unwrap();
        let point = ui.point(handle);
        let displaced = [point[0], point[1] + 54.0];
        let _ = ui.press(point);
        ui.move_pointer(displaced);
        ui.layout();
        assert_eq!(ui.tree.state_attr(content, "data-swiping"), Some("true"));
        assert!(ui.tree.visual_bounds(content).unwrap().y > original.y);
        let _ = ui.dispatch(InputEvent::PointerCancel {
            id: PointerId::Mouse,
        });
        assert!(ui.open(drawer));
        assert_eq!(ui.tree.state_attr(content, "data-swiping"), None);
        assert_eq!(
            ui.tree.state_attr(content, "data-swipe-recovering"),
            Some("true")
        );
        ui.advance(600);
        assert_eq!(ui.tree.state_attr(content, "data-swipe-offset"), None);
        assert_eq!(ui.tree.visual_bounds(content).unwrap(), original);

        let _ = ui.press(point);
        ui.move_pointer(displaced);
        assert!(ui.tree.release_pointer_capture(PointerId::Mouse, handle));
        let _ = ui.release(displaced);
        assert!(ui.open(drawer));
        assert_eq!(ui.tree.state_attr(content, "data-swiping"), None);
        assert_eq!(
            ui.tree.state_attr(content, "data-swipe-recovering"),
            Some("true")
        );
        ui.advance(600);

        let _ = ui.press(point);
        ui.move_pointer(displaced);
        assert!(ui.release(displaced));
        assert!(!ui.open(drawer));
        assert_eq!(
            ui.runtime.state(drawer).unwrap().reason(),
            fret_core::ChangeReason::Drag
        );

        ui.activate(trigger);
        let point = ui.point(handle);
        let flick = [point[0], point[1] + 20.0];
        let id = PointerId::Touch(1);
        let _ = ui.dispatch(InputEvent::PointerDown {
            id,
            point,
            button: PointerButton::Primary,
        });
        ui.advance(16);
        assert!(ui.dispatch(InputEvent::PointerMove {
            id,
            point: flick,
            delta: [0.0, 20.0],
        }));
        assert!(ui.dispatch(InputEvent::PointerUp {
            id,
            point: flick,
            button: PointerButton::Primary,
        }));
        assert!(!ui.open(drawer));
    }
}

#[test]
fn tooltip_description_composes_with_authored_description() {
    let mut ui = Harness::from_source(
        r##"
@fret(1)
export component Main() {
    text &hint("Persistent description", key: "hint")
    tooltip &tip(key: "tip") {
        row &trigger(key: "trigger", w: 60px, h: 24px, described_by: &hint) as export part trigger
        text("More detail", w: 80px, h: 24px) as export part content
    }
}
"##,
        "Main",
    );
    let tooltip = ui.control("tip");
    let trigger = ui.part(tooltip, "trigger");
    let content = ui.part(tooltip, "content");
    let hint = find_by_key(&ui.tree, &ui.store, &ui.mount, ui.root(), "hint").unwrap();
    let point = ui.point(trigger);
    ui.move_pointer(point);
    ui.advance(500);
    assert!(ui.open(tooltip));
    assert!(
        ui.tree
            .semantic_node(trigger)
            .unwrap()
            .described_by_targets()
            .eq([hint, content])
    );
}

#[test]
fn rich_hover_layers_keep_kind_local_warmth_follow_cursor_and_preserve_a_safe_path() {
    for skin in &SKINS {
        let mut ui = Harness::new(skin);
        let tooltip = ui.control(skin.tooltip);
        let hover = ui.control(skin.hover);
        let trigger = ui.part(tooltip, "trigger");
        let tip = ui.part(tooltip, "content");
        let hover_trigger = ui.part(hover, "trigger");
        let hover_content = ui.part(hover, "content");
        let point = ui.point(trigger);
        ui.move_pointer(point);
        ui.advance(499);
        assert!(!ui.open(tooltip));
        ui.advance(1);
        assert!(ui.open(tooltip));
        assert_eq!(ui.tree.state_attr(tip, "data-instant"), None);
        assert_eq!(
            ui.tree.semantic_node(tip).unwrap().role,
            SemanticsRole::Tooltip
        );
        assert_eq!(
            ui.tree.semantic_node(trigger).unwrap().described_by,
            Some(tip)
        );
        let next = [point[0] + 2.0, point[1]];
        ui.move_pointer(next);
        ui.layout();
        assert_eq!(
            ui.tree.layer_placement(tip).unwrap().target,
            PlacementTarget::Point(next)
        );

        let _ = ui.press(next);
        let _ = ui.release(next);
        assert!(!ui.open(tooltip));
        ui.advance(500);
        assert!(!ui.open(tooltip));
        ui.move_pointer([402.0, 320.0]);
        ui.move_pointer(point);
        ui.advance(500);
        assert!(ui.open(tooltip));
        ui.move_pointer([402.0, 320.0]);
        ui.move_pointer(point);
        assert!(ui.open(tooltip));
        assert_eq!(ui.tree.state_attr(tip, "data-instant"), Some("group"));
        ui.move_pointer([402.0, 320.0]);
        ui.advance(401);
        ui.move_pointer(point);
        assert!(!ui.open(tooltip));
        ui.advance(500);
        assert!(ui.open(tooltip));
        assert_eq!(ui.tree.state_attr(tip, "data-instant"), None);
        ui.move_pointer([402.0, 320.0]);
        ui.advance(399);
        let bounds = ui.tree.visual_bounds(hover_trigger).unwrap();
        let exit = [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height - 1.0,
        ];
        ui.move_pointer(exit);
        assert!(!ui.open(hover));
        ui.advance(500);
        ui.layout();
        assert!(ui.open(hover));
        let destination = ui.point(hover_content);
        ui.move_pointer([exit[0], (exit[1] + destination[1]) * 0.5]);
        ui.advance(100);
        assert!(ui.open(hover));
        ui.move_pointer(destination);
        ui.advance(300);
        assert!(ui.open(hover));
        ui.move_pointer([402.0, 320.0]);
        assert!(!ui.open(hover));

        ui.advance(401);
        ui.move_pointer(exit);
        assert!(!ui.open(hover));
        ui.move_pointer([402.0, 320.0]);
        ui.focus(trigger);
        let _ = ui.dispatch(key(KeyCode::Character("a".into())));
        assert!(ui.open(tooltip));
    }
}

#[test]
fn nested_hover_cards_keep_ancestors_open_while_the_deepest_card_scrolls() {
    let mut ui = Harness::from_source(
        r#"
@fret(1)
export component Main() {
    row(w: 420px, h: 340px) {
        hover_card &outer(key: "outer", delay_ms: 0, side: "right", placement_gap: 16) {
            row(w: 35px, h: 28px) as export part trigger
            row(w: 65px, h: 54px) as export part content {
                hover_card &middle(key: "middle", delay_ms: 0, side: "right", placement_gap: 16) {
                    row(w: 42px, h: 28px) as export part trigger
                    row(w: 65px, h: 54px) as export part content {
                        hover_card &inner(key: "inner", delay_ms: 0, side: "right", placement_gap: 16) {
                            row(w: 42px, h: 28px) as export part trigger
                            row(w: 85px, h: 64px) as export part content {
                                scroll_view &scroller(key: "scroller", axis: .y, w: 80px, h: 60px) {
                                    row(w: 72px, h: 260px)
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
"#,
        "Main",
    );
    let cards = ["outer", "middle", "inner"].map(|name| ui.control(name));
    let contents = cards.map(|card| ui.part(card, "content"));
    for card in cards {
        ui.move_pointer(ui.point(ui.part(card, "trigger")));
        ui.advance(20);
        assert!(ui.open(card));
    }
    let scroller = ui
        .mount
        .live_nodes()
        .find(|&node| crate::fixture::matches_key(&ui.tree, &ui.store, &ui.mount, node, "scroller"))
        .unwrap();
    let point = ui.point(scroller);
    ui.move_pointer(point);
    assert!(ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point,
        delta: [0.0, 48.0],
        modifiers: Default::default(),
    }));
    assert_eq!(ui.tree.scroll_offset(scroller), [0.0, 48.0]);
    ui.advance(1000);
    assert!(cards.into_iter().all(|card| ui.open(card)));
    assert!(
        contents[..2]
            .iter()
            .all(|&content| ui.tree.layers().active_descendant_lock(content))
    );

    ui.move_pointer([400.0, 320.0]);
    ui.advance(1000);
    assert!(cards.into_iter().all(|card| !ui.open(card)));
    assert!(
        contents
            .into_iter()
            .all(|content| ui.tree.layer_surface(content).is_none())
    );
}

#[test]
fn outside_wheel_dismisses_layer_before_editing_drag_number() {
    let mut ui = Harness::from_source(
        r#"
@fret(1)
export component Main() {
    col(w: 420px, h: 340px) {
        popover &popover(key: "popover", dismiss_on_wheel: true) {
            row(w: 40px, h: 24px) as export part trigger
            row(w: 60px, h: 30px) as export part content
        }
        drag_number &number(key: "number", default_value: 4, step: 2, w: 160px, h: 24px) {
            row {
            row(w: 80px, h: 24px) as export part handle
            text_input(w: 60px, h: 24px) as export part input
            }
        }
    }
}
"#,
        "Main",
    );
    let popover = ui.control("popover");
    let number = ui.control("number");
    ui.activate(ui.part(popover, "trigger"));
    ui.layout();
    let bounds = ui.tree.visual_bounds(ui.part(number, "input")).unwrap();
    let wheel = InputEvent::Wheel {
        id: PointerId::Mouse,
        point: [bounds.x + bounds.width - 3.0, bounds.y + 8.0],
        delta: [0.0, -40.0],
        modifiers: fret_core::Modifiers {
            shift: true,
            ..Default::default()
        },
    };
    assert!(ui.open(popover));
    assert!(ui.dispatch(wheel.clone()));
    assert!(!ui.open(popover));
    assert_eq!(
        ui.runtime.state(popover).unwrap().reason(),
        fret_core::ChangeReason::Wheel
    );
    assert_eq!(
        ui.runtime.state(number).unwrap().accepted_value(),
        &UiValue::I64(4)
    );
    assert!(ui.dispatch(wheel));
    assert_ne!(
        ui.runtime.state(number).unwrap().accepted_value(),
        &UiValue::I64(4)
    );
}

#[test]
fn toast_deck_is_bounded_and_resumes_timers_without_reusing_live_identity() {
    for skin in &SKINS {
        let mut ui = Harness::new(skin);
        let viewport = ui.control(skin.toasts);
        let duration = Duration::from_millis(100);
        let first = ui.push(viewport, Toast::new("Stone found", Some(duration)));
        let second = ui.push(viewport, Toast::new("Path clear", Some(duration)));
        let mut urgent = Toast::new("Watch the edge", Some(duration));
        urgent.urgent = true;
        let urgent = ui.push(viewport, urgent);
        let action = ui.store.action_interner_mut().intern("review_notice");
        let mut actionable = Toast::new("Review survey", Some(duration));
        actionable.action = Some(action);
        let actionable = ui.push(viewport, actionable);
        assert!(
            ui.runtime
                .push_toast(&mut ui.tree, viewport, Toast::new("Overflow", None))
                .is_none()
        );
        let front = ui.toast(viewport, first).node.unwrap();
        let back = ui.toast(viewport, second).node.unwrap();
        let back_identity = ui.tree.semantics_id(back);
        let dismiss_first = ui.card_part(viewport, front, "toast_dismiss");
        let stale =
            SemanticActionRequest::new(&ui.tree, dismiss_first, SemanticsActions::ACTIVATE, None);
        let withheld = ui.card_part(viewport, back, "toast_dismiss");
        let root = ui.root();
        assert!(ui.tree.eligibility(back).is_painted());
        assert!(!ui.tree.eligibility(back).is_pointer_hittable());
        assert!(!ui.tree.set_focus_for_seat(root, SeatId::PRIMARY, withheld));
        assert_eq!(ui.toast(viewport, second).peek_offset, 6.0);
        assert_eq!(
            ui.toast(viewport, second).timer,
            ToastTimer::Suspended(duration)
        );
        assert!(ui.toast(viewport, actionable).node.is_none());
        assert!(!ui.tree.eligibility(back).is_a11y_projected());

        ui.move_pointer(ui.point(front));
        ui.advance(200);
        assert_eq!(
            ui.toast(viewport, first).timer,
            ToastTimer::Paused(duration)
        );
        let outside = [400.0, 320.0];
        ui.move_pointer(outside);
        ui.focus(ui.card_part(viewport, front, "toast_dismiss"));
        ui.advance(200);
        assert_eq!(
            ui.toast(viewport, first).timer,
            ToastTimer::Paused(duration)
        );
        let _ = ui.dispatch(InputEvent::WindowFocus(false));
        ui.advance(400);
        assert_eq!(
            ui.toast(viewport, first).timer,
            ToastTimer::Suspended(duration)
        );
        let _ = ui.dispatch(InputEvent::WindowFocus(true));
        ui.focus(ui.part(ui.control(skin.dialog), "trigger"));
        ui.move_pointer(outside);
        ui.advance(150);
        assert_eq!(
            ui.toast(viewport, second).timer,
            ToastTimer::Running(Duration::from_millis(50))
        );
        assert_eq!(ui.tree.semantics_id(back), back_identity);
        assert!(ui.runtime.dismiss_toast(&mut ui.tree, viewport, second));
        ui.activate(ui.part(viewport, "trigger"));
        assert_eq!(
            ui.runtime.state(viewport).unwrap().reason(),
            fret_core::ChangeReason::TriggerToggle
        );
        ui.advance(1000);
        assert_eq!(ui.toast(viewport, urgent).timer, ToastTimer::Persistent);
        assert_eq!(ui.toast(viewport, actionable).timer, ToastTimer::Persistent);
        let urgent_card = ui.toast(viewport, urgent).node.unwrap();
        let action_card = ui.toast(viewport, actionable).node.unwrap();
        assert_eq!(action_card, front);
        assert_ne!(ui.tree.semantics_id(dismiss_first), stale.semantics_id);
        assert_eq!(ui.tree.node_for_semantics_id(stale.semantics_id), None);
        assert!(
            ui.runtime
                .dispatch_semantic(&mut ui.tree, &mut ui.store, root, SeatId::PRIMARY, stale)
                .is_none()
        );
        assert_eq!(ui.tree.semantic_node(urgent_card).unwrap().live, None);
        let action_target = ui.card_part(viewport, action_card, "toast_action");
        let request =
            SemanticActionRequest::new(&ui.tree, action_target, SemanticsActions::ACTIVATE, None);
        assert!(
            ui.runtime
                .dispatch_semantic(&mut ui.tree, &mut ui.store, root, SeatId::PRIMARY, request)
                .is_some()
        );
        assert!(
            matches!(ui.actions().as_slice(), [UiAction::Trigger { action: received, payload: Some(payload), .. }]
            if *received == action && payload.as_str() == Some(actionable.to_string().as_str()))
        );

        let start = ui.point(urgent_card);
        let end = [start[0] + 55.0, start[1]];
        let _ = ui.press(start);
        ui.move_pointer(end);
        assert!(ui.release(end));
        assert!(!ui.runtime.dismiss_toast(&mut ui.tree, viewport, urgent));
        assert_eq!(ui.toast(viewport, actionable).node, Some(action_card));
    }
}

#[test]
fn a_hover_paused_toast_sleeps_until_pointer_leave_resumes_its_countdown() {
    let skin = &SKINS[0];
    let mut ui = Harness::new(skin);
    let viewport = ui.control(skin.toasts);
    let duration = Duration::from_secs(1);
    let toast = ui.push(viewport, Toast::new("Countdown", Some(duration)));
    let node = ui.toast(viewport, toast).node.unwrap();
    assert!(!ui.surface_frame(0).motion_busy);
    ui.assert_toast_wake(Some(1_000));

    ui.move_pointer(ui.point(node));
    let _ = ui.tree.take_anim_frame_request();
    for millis in [0, 5_000] {
        assert!(!ui.surface_frame(millis).motion_busy);
        ui.assert_toast_wake(None);
        assert!(!ui.tree.take_anim_frame_request());
        assert_eq!(
            ui.toast(viewport, toast).timer,
            ToastTimer::Paused(duration)
        );
    }

    let _ = ui.tree.tick_caret(5.0);
    let _ = ui.dispatch(InputEvent::PointerLeave {
        id: PointerId::Mouse,
    });
    assert_eq!(
        ui.toast(viewport, toast).timer,
        ToastTimer::Running(duration)
    );
    ui.assert_toast_wake(Some(1_000));
    assert!(!ui.tree.has_anim_frame_request());
    let _ = ui.tree.tick_caret(0.25);
    assert!(!ui.surface_frame(5_000).motion_busy);
    ui.assert_toast_wake(Some(750));
    assert!(
        matches!(ui.toast(viewport, toast).timer, ToastTimer::Running(remaining)
        if remaining == Duration::from_millis(750))
    );
    assert!(!ui.surface_frame(750).motion_busy);
    assert!(ui.runtime.toast_presentations(viewport).next().is_none());
}

#[test]
fn layout_sync_resumes_a_toast_after_direct_or_accessibility_focus_leaves() {
    for accessibility in [false, true] {
        let skin = &SKINS[0];
        let mut ui = Harness::new(skin);
        let viewport = ui.control(skin.toasts);
        let duration = Duration::from_secs(1);
        let toast = ui.push(viewport, Toast::new("Countdown", Some(duration)));
        let card = ui.toast(viewport, toast).node.unwrap();
        ui.focus(ui.card_part(viewport, card, "toast_dismiss"));
        assert!(!ui.surface_frame(0).motion_busy);
        let _ = ui.tree.take_anim_frame_request();
        assert!(!ui.surface_frame(5_000).motion_busy);
        assert!(!ui.tree.has_anim_frame_request());
        assert_eq!(
            ui.toast(viewport, toast).timer,
            ToastTimer::Paused(duration)
        );

        let outside = ui.part(ui.control(skin.dialog), "trigger");
        if accessibility {
            assert!(ui.tree.set_accessibility_focus(ui.root(), outside));
        } else {
            ui.tree.set_focus(Some(outside));
        }
        assert_eq!(ui.tree.focused(), Some(outside));
        assert!(!ui.surface_frame(5_000).motion_busy);
        assert_eq!(
            ui.toast(viewport, toast).timer,
            ToastTimer::Running(duration)
        );
        ui.assert_toast_wake(Some(1_000));
        assert!(!ui.tree.has_anim_frame_request());
        assert!(!ui.surface_frame(1_000).motion_busy);
        assert!(ui.runtime.toast_presentations(viewport).next().is_none());
    }
}

#[test]
fn layout_sync_resumes_a_toast_when_it_moves_away_from_a_stationary_pointer() {
    let skin = &SKINS[0];
    let source = skin
        .source
        .replace(
            "toast_viewport &ledger(key: \"ledger\",",
            "toast_viewport &ledger(key: \"ledger\", margin_start: shifted ? 240px : 0px,",
        )
        .replace("@fret(1)", "@fret(1)\nextern shifted: Bool?");
    let source = source.replace("shifted ?", "(shifted ?? false) ?");
    let mut ui = Harness::from_source(&source, skin.template);
    let viewport = ui.control(skin.toasts);
    let shifted = ui.store.find_path("shifted").unwrap();
    let duration = Duration::from_secs(1);
    let toast = ui.push(viewport, Toast::new("Countdown", Some(duration)));
    let card = ui.toast(viewport, toast).node.unwrap();
    ui.move_pointer(ui.point(card));
    let _ = ui.tree.take_anim_frame_request();
    assert!(!ui.surface_frame(0).motion_busy);
    assert_eq!(
        ui.toast(viewport, toast).timer,
        ToastTimer::Paused(duration)
    );

    assert!(ui.store.set(shifted, UiValue::Bool(true)));
    assert!(!ui.surface_frame(5_000).motion_busy);
    assert_eq!(
        ui.toast(viewport, toast).timer,
        ToastTimer::Running(duration)
    );
    ui.assert_toast_wake(Some(1_000));
    assert!(!ui.tree.has_anim_frame_request());
    assert!(!ui.surface_frame(1_000).motion_busy);
    assert!(ui.runtime.toast_presentations(viewport).next().is_none());

    let persistent = ui.push(viewport, Toast::new("Persistent", None));
    ui.move_pointer(ui.point(ui.toast(viewport, persistent).node.unwrap()));
    let _ = ui.tree.take_anim_frame_request();
    assert!(ui.store.set(shifted, UiValue::Bool(false)));
    assert!(!ui.surface_frame(5_000).motion_busy);
    assert!(!ui.tree.has_anim_frame_request());
    assert_eq!(ui.toast(viewport, persistent).timer, ToastTimer::Persistent);
}

#[test]
fn toast_exit_reserves_slot_and_identity_until_motion_finishes() {
    let source = r#"
@fret(1)
keyframes fade {
    from {
        opacity: 1
    }
    to {
        opacity: 0
    }
}
skin NoticeSkin {
    @animation(track: "fade", frames: fade, duration: 100.0ms, curve: .linear, phase: .exit)
}
export component Main() {
    toast_viewport &deck(key: "deck", w: 160px) {
        row(w: 140px, h: 28px, skin: NoticeSkin) as export part item {
            text("") as export part message
            row(w: 28px, h: 20px, a11y_label: "Dismiss") as export part toast_dismiss
        }
    }
}
"#;
    for expire in [false, true] {
        let mut ui = Harness::from_source(source, "Main");
        let viewport = ui.control("deck");
        let mut toast = Toast::new("Departing", expire.then_some(Duration::from_millis(50)));
        toast.urgent = !expire;
        let departing = ui
            .runtime
            .push_toast_with_tone(&mut ui.tree, viewport, toast, "success")
            .unwrap();
        ui.layout();
        let slot = ui.toast(viewport, departing).node.unwrap();
        let message = ui.card_part(viewport, slot, "message");
        let dismiss = ui.card_part(viewport, slot, "toast_dismiss");
        let identity = ui.tree.semantics_id(dismiss);
        let stale = SemanticActionRequest::new(&ui.tree, dismiss, SemanticsActions::ACTIVATE, None);
        let replacement = ui.push(viewport, Toast::new("Next", None));
        assert_eq!(ui.tree.state_attr(slot, "data-tone"), Some("success"));
        assert_eq!(ui.tree.state_attr(message, "data-tone"), Some("success"));
        assert_eq!(
            ui.tree.state_attr(message, "data-urgent"),
            (!expire).then_some("true")
        );
        if expire {
            ui.advance(50);
        } else {
            let _ = ui.tree.take_anim_frame_request();
            assert!(!ui.surface_frame(200).motion_busy);
            assert!(!ui.tree.take_anim_frame_request());
            let start = ui.point(slot);
            let end = [start[0] + 65.0, start[1]];
            let _ = ui.press(start);
            ui.move_pointer(end);
            assert!(ui.release(end));
        }
        assert!(ui.toast(viewport, replacement).node.is_none());
        assert!(ui.tree.pseudo_state(slot).contains(PseudoState::EXITING));
        assert!(ui.tree.eligibility(slot).is_painted());
        assert!(!ui.tree.eligibility(slot).is_pointer_hittable());
        assert_eq!(ui.tree.semantics_id(dismiss), identity);
        let root = ui.root();
        assert!(
            ui.runtime
                .dispatch_semantic(&mut ui.tree, &mut ui.store, root, SeatId::PRIMARY, stale)
                .is_none()
        );
        assert_eq!(
            ui.tree.state_attr(slot, "data-toast-id"),
            Some(departing.to_string().as_str())
        );
        assert!(
            matches!(ui.tree.text_content(message), Some(fret_core::text::TextContent::Plain(text)) if text == "Departing")
        );

        let _ = ui.tree.tick_animations(0.05);
        ui.advance(50);
        assert_eq!(ui.tree.semantics_id(dismiss), identity);
        let _ = ui.tree.tick_animations(0.06);
        ui.advance(60);
        assert_eq!(ui.tree.node_for_semantics_id(stale.semantics_id), None);
        assert!(!ui.tree.pseudo_state(slot).contains(PseudoState::EXITING));
        assert_eq!(ui.toast(viewport, replacement).node, Some(slot));
        assert_eq!(ui.tree.state_attr(slot, "data-tone"), None);
        assert_eq!(ui.tree.state_attr(message, "data-tone"), None);
        assert_eq!(ui.tree.state_attr(message, "data-urgent"), None);
        assert!(
            matches!(ui.tree.text_content(message), Some(fret_core::text::TextContent::Plain(text)) if text == "Next")
        );
        assert_eq!(ui.tree.style(slot).unwrap().opacity, 1.0);
        let _ = ui.tree.take_anim_frame_request();
        assert!(!ui.surface_frame(0).motion_busy);
        assert!(!ui.tree.take_anim_frame_request());
        ui.focus(dismiss);
        assert!(ui.dispatch(key(KeyCode::Enter)));
        assert!(ui.runtime.toast_presentations(viewport).next().is_none());
    }
}

#[test]
fn meter_projects_clamped_range_and_thresholds_without_edit_semantics() {
    for skin in &SKINS {
        let mut ui = Harness::new(skin);
        let meter = ui.runtime.state(ui.control(skin.meter)).unwrap().node();
        assert_eq!(ui.tree.state_attr(meter, "data-level"), Some("optimum"));
        assert_eq!(ui.tree.state_attr(meter, "data-threshold"), Some("low"));
        assert_eq!(ui.tree.state_attr(meter, "data-quality"), Some("optimum"));
        let path = ui.store.path("level");
        for (value, level) in [(5, "low"), (40, "normal"), (120, "high")] {
            assert!(ui.store.set(path, UiValue::I64(value)));
            ui.runtime
                .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
                .unwrap();
            assert_eq!(ui.tree.state_attr(meter, "data-level"), Some(level));
        }
        let semantics = ui.tree.semantic_node(meter).unwrap();
        let numeric = semantics.numeric.unwrap();
        assert_eq!(
            (numeric.value, numeric.min, numeric.max),
            (100.0, 0.0, 100.0)
        );
        assert!(
            !semantics
                .actions
                .intersects(SemanticsActions::SET_VALUE | SemanticsActions::INCREMENT)
        );
        assert!(!semantics.flags.contains(SemanticsFlags::FOCUSABLE));
        assert_eq!(ui.tree.state_attr(meter, "data-threshold"), Some("high"));
        assert_eq!(
            ui.tree.state_attr(meter, "data-quality"),
            Some("least-optimal")
        );
        assert_eq!(semantics.role, SemanticsRole::Meter);
    }
}

#[test]
fn missing_replacement_content_is_a_structured_error() {
    for skin in &SKINS {
        let mut ui = Harness::new(skin);
        let dialog = ui.control(skin.dialog);
        let retained = ui.part(dialog, "content");
        let invalid = skin.source.replacen("as export part content", "", 1);
        let error = ui
            .runtime
            .reload(
                &mut ui.tree,
                &mut ui.store,
                &mut ui.mount,
                parse_blueprint(&invalid).unwrap(),
            )
            .unwrap_err();
        let error = error.control_attachment().unwrap();
        assert_eq!((error.tag, error.part), ("dialog", "content"));
        assert!(matches!(
            error.kind,
            ControlAttachErrorKind::Missing {
                minimum: 1,
                actual: 0
            }
        ));
        assert_eq!(ui.part(dialog, "content"), retained);
    }
}

#[test]
fn alert_dialog_rejects_a_candidate_with_the_safe_action_outside_content() {
    let mut ui = Harness::new(&SKINS[0]);
    let alert = ui.control("warning");
    let safe = ui.part(alert, "safe_action");
    let invalid = QUARRY
        .replace("as export part safe_action", "as export part other")
        .replace(
            r#"alert_dialog &warning(key: "warning", dismiss_on_backdrop: true) {"#,
            r#"alert_dialog &warning(key: "warning", dismiss_on_backdrop: true) {
            row as export part safe_action"#,
        );
    let error = ui
        .runtime
        .reload(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.mount,
            parse_blueprint(&invalid).unwrap(),
        )
        .unwrap_err();
    let error = error.control_attachment().unwrap();
    assert_eq!((error.tag, error.part), ("alert_dialog", "safe_action"));
    assert!(matches!(
        error.kind,
        ControlAttachErrorKind::Misplaced(fret_data::schema::PartPlacement::DescendantOf(
            "content"
        ))
    ));
    assert_eq!(ui.part(alert, "safe_action"), safe);
}

#[test]
fn alert_dialog_focuses_content_when_the_safe_action_cannot_take_focus() {
    for attribute in [Some("disabled: true"), Some("focusable: false"), None] {
        let mut ui = Harness::new(&SKINS[0]);
        if let Some(attribute) = attribute {
            let source = QUARRY.replace(
                "a11y_label: \"Keep record\")",
                &format!("a11y_label: \"Keep record\", {attribute})"),
            );
            ui.runtime
                .reload(
                    &mut ui.tree,
                    &mut ui.store,
                    &mut ui.mount,
                    parse_blueprint(&source).unwrap(),
                )
                .unwrap();
            ui.layout();
        }
        let alert = ui.control("warning");
        if attribute.is_none() {
            let safe = ui.part(alert, "safe_action");
            ui.tree
                .node_mut(safe)
                .unwrap()
                .edit_style(|style| {
                    style.focus_mode = fret_core::FocusMode::None;
                })
                .unwrap();
        }
        ui.activate(ui.part(alert, "trigger"));
        assert_eq!(ui.tree.focused(), Some(ui.part(alert, "content")));
        ui.dispatch(key(KeyCode::Enter));
        assert!(ui.actions().is_empty());
    }
}

#[test]
fn alert_controller_and_authored_alert_role_honor_explicit_autofocus() {
    for authored_role in [false, true] {
        let mut source = QUARRY.replace("button &seal(", "button &seal(autofocus: true, ");
        if authored_role {
            source = source
                .replace("alert_dialog &warning", "dialog &warning")
                .replace("w: 120px, h: 72px", "role: .alertdialog, w: 120px, h: 72px");
        }
        let initial = QUARRY.replace(
            "                button &seal(key: \"seal\", value: \"Apply\", w: 42px, h: 24px) {\n                    on click => emit seal_record()\n                }\n",
            "",
        );
        let mut ui = Harness::from_source(&initial, "Quarry");
        assert!(find_by_key(&ui.tree, &ui.store, &ui.mount, ui.root(), "seal").is_none());
        ui.runtime
            .reload(
                &mut ui.tree,
                &mut ui.store,
                &mut ui.mount,
                parse_blueprint(&source).unwrap(),
            )
            .unwrap();
        ui.layout();
        let alert = ui.control("warning");
        ui.activate(ui.part(alert, "trigger"));
        let content = ui.part(alert, "content");
        assert_eq!(
            ui.tree.semantic_node(content).unwrap().role,
            SemanticsRole::AlertDialog
        );
        let seal = find_by_key(&ui.tree, &ui.store, &ui.mount, ui.root(), "seal").unwrap();
        assert_eq!(ui.tree.focused(), Some(seal));
        let layer = ui
            .tree
            .surface_layers(ui.mount.root())
            .find(|layer| layer.root == content)
            .unwrap();
        assert!(!layer.dismiss_on_backdrop);
    }
}

#[test]
fn overlay_exit_preserves_local_open_after_the_controller_detaches() {
    let mut ui = Harness::new(&SKINS[0]);
    let popover = ui.control("sample");
    let content = ui.part(popover, "content");
    ui.tree.set_pseudo_state(content, PseudoState::OPEN, true);
    ui.activate(ui.part(popover, "trigger"));
    assert!(ui.open(popover));
    ui.tree.set_exit_transition(content, true);
    ui.activate(ui.part(popover, "close"));
    assert!(ui.tree.pseudo_state(content).contains(PseudoState::EXITING));
    assert!(!ui.tree.pseudo_state(content).contains(PseudoState::OPEN));

    let source = QUARRY.replace("popover &sample", "row &sample");
    ui.runtime
        .reload(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.mount,
            parse_blueprint(&source).unwrap(),
        )
        .unwrap();
    assert!(ui.runtime.state(popover).is_none());
    assert!(ui.tree.kind(content).is_some());
    assert!(ui.tree.pseudo_state(content).contains(PseudoState::OPEN));
}

#[test]
fn toast_swipe_cancels_when_card_exits_or_deck_collapses_mid_swipe() {
    let mut ui = Harness::new(&SKINS[0]);
    let viewport = ui.control(SKINS[0].toasts);
    let first = ui.push(viewport, Toast::new("First", Some(Duration::from_secs(5))));
    let second = ui.push(viewport, Toast::new("Second", Some(Duration::from_secs(5))));

    // Expand the deck so the second card is interactive, then begin swiping it.
    let trigger = ui.part(viewport, "trigger");
    ui.activate(trigger);
    assert!(ui.toast(viewport, second).interactive);
    let second_slot = ui.toast(viewport, second).node.unwrap();
    let start = ui.point(second_slot);
    let mid = [start[0] + 24.0, start[1]];
    let end = [start[0] + 80.0, start[1]];
    assert!(ui.press(start));
    ui.move_pointer(mid);
    assert_eq!(
        ui.tree.state_attr(second_slot, "data-swiping"),
        Some("true")
    );

    // Collapse the deck mid-swipe via the toggle trigger: the second card becomes a
    // non-interactive peek card and the in-flight swipe must cancel instead of dismissing
    // an inert peek card on release.
    ui.activate(trigger);
    assert!(!ui.toast(viewport, second).interactive);
    assert_eq!(ui.tree.state_attr(second_slot, "data-swiping"), None);
    let _ = ui.release(end);
    assert!(
        ui.runtime
            .toast_presentations(viewport)
            .any(|item| item.id == second),
        "collapsing mid-swipe must not allow the release to dismiss a now-inert peek card"
    );

    // Begin swiping the front card with an exit transition, then dismiss it programmatically
    // mid-swipe: the stale swipe must clear immediately so the remaining card is not kept paused.
    let first_slot = ui.toast(viewport, first).node.unwrap();
    ui.tree.set_exit_transition(first_slot, true);
    let start = ui.point(first_slot);
    let mid = [start[0] + 24.0, start[1]];
    assert!(ui.press(start));
    ui.move_pointer(mid);
    assert_eq!(ui.tree.state_attr(first_slot, "data-swiping"), Some("true"));
    assert!(ui.runtime.dismiss_toast(&mut ui.tree, viewport, first));
    assert!(
        ui.tree
            .pseudo_state(first_slot)
            .contains(PseudoState::EXITING)
    );
    let _ = ui.release([start[0] + 80.0, start[1]]);
    assert!(
        ui.runtime
            .toast_presentations(viewport)
            .any(|item| item.id == second),
        "dismissing the swiped card mid-swipe must not carry the swipe over to the next toast"
    );
}
