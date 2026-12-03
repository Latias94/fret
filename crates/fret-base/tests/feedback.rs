use std::time::Duration;

use fret_base::{
    BaseRuntime, ControlAttachErrorKind, ControlEvent, ControlId, ControlInput, PartId, Toast,
    ToastId, ToastTimer, WriteOutcome, WriteRejection,
};
use fret_core::{
    ChangeSource, InputEvent, KeyCode, KeyStroke, NodeId, PointerButton, PointerId, PseudoState,
    SeatId, UiAction, UiTree,
    behaviors::PlacementTarget,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{
        LiveRegion, SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole,
    },
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

const QUARRY: &str = r#"
action request_gate
action seal_record
style ".stone[data-state='open']" { opacity 0.9; }
template Quarry {
    box width=420 height=340 flex-direction=column {
        dialog id=gate open="{gate_open}" on-open-change=request_gate {
            box id=lever part=trigger width=40 height=24 aria-label="Open gate"
            box id=alcove part=content width=120 height=74 class=stone {
                box part=close width=50 height=24 aria-label="Close gate"
            }
        }
        alert_dialog id=warning dismiss-on-backdrop=#true {
            box part=trigger width=40 height=24
            box part=content width=120 height=72 {
                button "Apply" id=seal width=42 height=24 on-click=seal_record
                box part=safe-action width=50 height=24 aria-label="Keep record"
            }
        }
        sheet id=docket side=left {
            box part=trigger width=40 height=24
            box part=content width=90 height=64 { box part=close width=32 height=20; }
        }
        drawer id=trough side=bottom {
            box part=trigger width=40 height=24
            box part=content width=130 height=65 { box part=handle width=84 height=28; }
        }
        popover id=sample {
            box part=trigger width=40 height=24
            box part=content width=110 height=44 { box part=close width=36 height=24; }
        }
        box flex-direction=row height=32 {
            tooltip id=grain width=100 follow-cursor=#true {
                box part=trigger width=42 height=26 aria-label="Grain"
                box part=content width=80 height=28 { text "Grain detail"; }
            }
            hover_card id=vein width=110 placement-gap=24 {
                box part=trigger width=46 height=26 aria-label="Vein"
                box part=content width=90 height=32 { text "Vein detail"; }
            }
        }
        toast_viewport id=ledger width=160 queue-capacity=4 peek-size=6 {
            box part=trigger width=70 height=22 aria-label="All notices"
            box part=item width=140 height=28 class=stone {
                text "" part=message
                box part=toast-action width=28 height=20 aria-label="Review"
                box part=toast-dismiss width=28 height=20 aria-label="Dismiss"
            }
            box part=item width=140 height=28 class=stone {
                text "" part=message
                box part=toast-action width=28 height=20 aria-label="Review"
                box part=toast-dismiss width=28 height=20 aria-label="Dismiss"
            }
            box part=item width=140 height=28 class=stone {
                text "" part=message
                box part=toast-action width=28 height=20 aria-label="Review"
                box part=toast-dismiss width=28 height=20 aria-label="Dismiss"
            }
        }
        meter id=grade value="{level}" width=90 height=12 min=0 max=100 low=20 high=85 optimum=10
    }
}
"#;

const TIDEPOOL: &str = r#"
action steer_hatch
action confirm_marker
style ".ripple[data-state='open']" { opacity 0.85; }
template Tidepool {
    box width=420 height=340 flex-direction=column {
        box height=124 flex-direction=column {
            dialog id=hatch open="{gate_open}" on-open-change=steer_hatch {
                box { box id=rope part=trigger width=48 height=22 aria-label="Open hatch"; }
                box { box id=cabin part=content width=132 height=72 class=ripple {
                    box { box part=close width=44 height=22 aria-label="Close hatch"; }
                }; }
            }
            alert_dialog id=buoy dismiss-on-backdrop=#true {
                box { box part=trigger width=48 height=22; }
                box part=content width=116 height=70 flex-direction=column {
                    button "Mark" id=marker width=48 height=24 on-click=confirm_marker
                    box { box part=safe-action width=52 height=22 aria-label="Leave marker"; }
                }
            }
            sheet id=sail side=left {
                box { box part=trigger width=48 height=22; }
                box part=content width=92 height=66 { box { box part=close width=40 height=22; }; }
            }
            drawer id=locker side=bottom {
                box { box part=trigger width=48 height=22; }
                box part=content width=132 height=66 { box { box part=handle width=86 height=28; }; }
            }
            popover id=kelp {
                box { box part=trigger width=48 height=22; }
                box part=content width=108 height=44 { box { box part=close width=38 height=24; }; }
            }
        }
        box flex-direction=row height=34 {
            box width=102 {
                tooltip id=shell width=98 follow-cursor=#true {
                    text "Shell" part=trigger width=52 height=24
                    box { box part=content width=84 height=28 { text "Shell detail"; }; }
                }
            }
            hover_card id=coral width=110 placement-gap=24 {
                box { text "Coral" part=trigger width=50 height=24; }
                box { box part=content width=94 height=32 { text "Coral detail"; }; }
            }
        }
        toast_viewport id=rack width=166 queue-capacity=4 peek-size=6 {
            box { box part=trigger width=68 height=20 aria-label="Notifications"; }
            box width=150 flex-direction=column {
                box part=item class=ripple width=150 height=26 {
                    box { text "" part=message; }
                    box width=68 {
                        box part=toast-dismiss width=28 height=20 aria-label="Remove"
                        box part=toast-action width=30 height=20 aria-label="Read"
                    }
                }
                box part=item class=ripple width=150 height=26 {
                    box { text "" part=message; }
                    box width=68 {
                        box part=toast-dismiss width=28 height=20 aria-label="Remove"
                        box part=toast-action width=30 height=20 aria-label="Read"
                    }
                }
                box part=item class=ripple width=150 height=26 {
                    box { text "" part=message; }
                    box width=68 {
                        box part=toast-dismiss width=28 height=20 aria-label="Remove"
                        box part=toast-action width=30 height=20 aria-label="Read"
                    }
                }
            }
        }
        box { meter id=depth value="{level}" width=94 height=14 min=0 max=100 low=20 high=85 optimum=10; }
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
                    .find(|&node| self.tree.key(node) == Some(name))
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
        let bounds = self.tree.visual_bounds(node).unwrap();
        [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ]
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
        self.store.drain_actions(&mut self.tree)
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

    fn push(&mut self, viewport: ControlId, toast: Toast) -> ToastId {
        let id = self
            .runtime
            .push_toast(&mut self.tree, viewport, toast)
            .unwrap();
        self.layout();
        id
    }
}

fn key(key: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, Default::default()),
        repeat: false,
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
        let safe = ui.part(alert, "safe-action");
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
fn rich_hover_layers_share_warmth_follow_cursor_and_preserve_a_safe_path() {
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

        ui.advance(499);
        let _ = ui.press(next);
        let _ = ui.release(next);
        assert!(ui.open(tooltip));
        ui.advance(1);
        let _ = ui.press(next);
        let _ = ui.release(next);
        assert!(!ui.open(tooltip));
        ui.move_pointer([402.0, 320.0]);
        ui.advance(399);
        let bounds = ui.tree.visual_bounds(hover_trigger).unwrap();
        let exit = [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height - 1.0,
        ];
        ui.move_pointer(exit);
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
        template Main {
            box width=420 height=340 {
                hover_card id=outer delay-ms=0 side=right placement-gap=16 {
                    box part=trigger width=35 height=28
                    box part=content width=65 height=54 {
                        hover_card id=middle delay-ms=0 side=right placement-gap=16 {
                            box part=trigger width=42 height=28
                            box part=content width=65 height=54 {
                                hover_card id=inner delay-ms=0 side=right placement-gap=16 {
                                    box part=trigger width=42 height=28
                                    box part=content width=85 height=64 {
                                        scroll_view id=scroller scroll-axis=vertical width=80 height=60 {
                                            box width=72 height=260 flex-shrink=0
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
        .find(|&node| ui.tree.key(node) == Some("scroller"))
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
        template Main {
            box width=420 height=340 flex-direction=column {
                popover id=popover dismiss-on-wheel=#true {
                    box part=trigger width=40 height=24
                    box part=content width=60 height=30
                }
                drag_number id=number default-value=4 step=2 width=160 height=24 flex-direction=row {
                    box part=handle width=80 height=24
                    text_input part=input width=60 height=24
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
        let dismiss_first = ui.card_part(viewport, front, "toast-dismiss");
        let stale =
            SemanticActionRequest::new(&ui.tree, dismiss_first, SemanticsActions::ACTIVATE, None);
        let withheld = ui.card_part(viewport, back, "toast-dismiss");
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
        ui.focus(ui.card_part(viewport, front, "toast-dismiss"));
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
        assert_eq!(
            ui.tree.semantic_node(urgent_card).unwrap().live,
            Some(LiveRegion::Assertive)
        );
        let action_target = ui.card_part(viewport, action_card, "toast-action");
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
fn toast_exit_reserves_slot_and_identity_until_motion_finishes() {
    let source = r#"
        keyframes fade { at 0 { opacity 1; }; at 1 { opacity 0; }; }
        style ".notice" { exit fade "100ms" linear; }
        template Main {
            toast_viewport id=deck width=160 {
                box part=item width=140 height=28 class=notice {
                    text "" part=message
                    box part=toast-dismiss width=28 height=20 aria-label="Dismiss"
                }
            }
        }
    "#;
    for expire in [false, true] {
        let mut ui = Harness::from_source(source, "Main");
        let viewport = ui.control("deck");
        let departing = ui.push(
            viewport,
            Toast::new("Departing", expire.then_some(Duration::from_millis(50))),
        );
        let slot = ui.toast(viewport, departing).node.unwrap();
        let message = ui.card_part(viewport, slot, "message");
        let dismiss = ui.card_part(viewport, slot, "toast-dismiss");
        let identity = ui.tree.semantics_id(dismiss);
        let stale = SemanticActionRequest::new(&ui.tree, dismiss, SemanticsActions::ACTIVATE, None);
        let replacement = ui.push(viewport, Toast::new("Next", None));
        if expire {
            ui.advance(50);
        } else {
            assert!(ui.runtime.dismiss_toast(&mut ui.tree, viewport, departing));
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
            matches!(ui.tree.kind(message), Some(fret_core::NodeKind::Text(text)) if text == "Departing")
        );

        let _ = ui.tree.tick_animations(0.05);
        ui.advance(50);
        assert_eq!(ui.tree.semantics_id(dismiss), identity);
        let _ = ui.tree.tick_animations(0.06);
        ui.advance(60);
        assert_eq!(ui.tree.node_for_semantics_id(stale.semantics_id), None);
        assert!(!ui.tree.pseudo_state(slot).contains(PseudoState::EXITING));
        assert_eq!(ui.toast(viewport, replacement).node, Some(slot));
        assert!(
            matches!(ui.tree.kind(message), Some(fret_core::NodeKind::Text(text)) if text == "Next")
        );
        assert_eq!(ui.tree.style(slot).unwrap().opacity, 1.0);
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
        let invalid = skin.source.replacen("part=content", "", 1);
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
    let safe = ui.part(alert, "safe-action");
    let inside = ui.store.path("inside_part");
    let outside = ui.store.path("outside_part");
    assert!(ui.store.set(inside, UiValue::from("other")));
    assert!(ui.store.set(outside, UiValue::from("safe-action")));
    let invalid = QUARRY
        .replace("part=safe-action", "part=\"{inside_part}\"")
        .replace(
            "alert_dialog id=warning dismiss-on-backdrop=#true {",
            r#"alert_dialog id=warning dismiss-on-backdrop=#true {
            box part="{outside_part}""#,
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
    assert_eq!((error.tag, error.part), ("alert_dialog", "safe-action"));
    assert!(matches!(
        error.kind,
        ControlAttachErrorKind::Misplaced(fret_data::schema::PartPlacement::DescendantOf(
            "content"
        ))
    ));
    assert_eq!(ui.part(alert, "safe-action"), safe);
}

#[test]
fn alert_dialog_focuses_content_when_the_safe_action_cannot_take_focus() {
    for attribute in [Some("disabled=#true"), Some("focus-mode=none"), None] {
        let mut ui = Harness::new(&SKINS[0]);
        if let Some(attribute) = attribute {
            let source =
                QUARRY.replace("part=safe-action", &format!("part=safe-action {attribute}"));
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
            let safe = ui.part(alert, "safe-action");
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

    let source = QUARRY.replace("popover id=sample", "box id=sample");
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
