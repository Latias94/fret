//! Controlled overlay receipts and the published focus and relation lifecycle.

use std::time::Duration;

use fret_a11y::{
    Accessibility, GraftTarget,
    accesskit::{Node, NodeId as AccessId, TreeId, TreeUpdate},
};
use fret_base::{CONTROL_TAGS, ControlId, EditKey, WriteOutcome, WriteRejection};
use fret_core::{
    ActiveInputDevice, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NodeId, PointerButton,
    PointerId, SeatId, UiAction, behaviors::Interaction, input::PointerPhase,
    layout::ViewportMetrics,
};
use fret_data::{
    DataStore, PathId, SurfaceEnvironment, UiValue, i18n::document_direction, parse_blueprint,
};
use fret_render::Rect;
use fret_test::{Finder, FretTester, assert_retained_topology, check_a11y_invariants};
use fret_tooling::oracle::{
    ModalExitProbe, OracleVerdict, inspect_overlay_tail_reachability, inspect_stale_modal_backdrop,
};

const SIZE: (f32, f32) = (480.0, 360.0);
const PEER: SeatId = SeatId(2);
const FRAME: Duration = Duration::from_millis(16);

struct OpenRequest {
    key: EditKey,
    path: PathId,
    next: bool,
}

impl OpenRequest {
    fn take(
        ui: &mut FretTester,
        control: ControlId,
        path: PathId,
        seat: SeatId,
        next: bool,
    ) -> Self {
        let actions = ui.take_output().actions;
        let commits: Vec<_> = actions
            .iter()
            .filter(|action| {
                matches!(
                    action,
                    UiAction::SetPath {
                        phase: EditPhase::Commit,
                        ..
                    }
                )
            })
            .collect();
        let [
            action @ UiAction::SetPath {
                path: target,
                seat: source,
                mode: EditMode::Absolute(UiValue::Bool(value)),
                ..
            },
        ] = commits.as_slice()
        else {
            panic!("expected one controlled open commit, got {actions:?}");
        };
        assert_eq!((*target, *source, *value), (path, seat, next));
        let key = ui
            .base
            .edit_key_for_action(action)
            .expect("published write has a receipt key");
        assert_eq!((key.control, key.seat), (control, seat));
        Self { key, path, next }
    }

    fn accept(&self, ui: &mut FretTester) {
        let revision = ui.store.revision(self.path).unwrap() + 1;
        let canonical = UiValue::Bool(self.next);
        assert!(self.deliver(
            ui,
            WriteOutcome::Accepted {
                canonical: canonical.clone(),
                revision
            }
        ));
        assert!(ui.store.set(self.path, canonical));
    }

    fn reject(&self, ui: &mut FretTester) -> bool {
        self.deliver(
            ui,
            WriteOutcome::Rejected(WriteRejection {
                code: "veto".into(),
                message: "Keep the current presentation".into(),
            }),
        )
    }

    fn deliver(&self, ui: &mut FretTester, outcome: WriteOutcome) -> bool {
        ui.base
            .acknowledge_write(&mut ui.tree, &mut ui.store, self.key, outcome)
    }
}

const OVERLAY: &str = r##"@fret(1)
extern shown: Bool
extern with_opener: Bool
extern with_description: Bool
extern hide_description: Bool
style (.panel) { opacity: 1; @transition(opacity, 200ms, "linear") }
style (.panel:ending) { opacity: 0 }
style (.panel) { border-color: $(env.high-contrast) == true ? #000000 : #888888; border-width: 1px }
template Scene {
    col { width: 100%; height: 100%; padding: 12px
        button { key: "peer"; value: "Background"; width: 120px; height: 30px }
        dialog {
            key: "control"; open <=> shown
            if (with_opener) {
                button @part(trigger) { key: "opener"; value: "Open"; width: 100px; height: 30px }
            }
            col @part(content) { key: "panel"; class: "panel"
                aria-label: "Settings"; described-by: "#description #absent #fallback #description"
                width: 240px; height: 154px; padding: 12px
                if (with_description) {
                    text &description { key: "description"; value: "Adjust the preferences"; aria-hidden: hide_description }
                }
                text &fallback { key: "fallback"; value: "Window settings" }
                button { key: "first"; value: "Apply"; height: 32px; autofocus: true }
                button @part(close) { key: "close"; value: "Close"; height: 32px }
            }
        }
    }
}
"##;

fn mount(source: &str, store: DataStore) -> FretTester {
    let mut ui = FretTester::mount_with_store(
        parse_blueprint(source).unwrap(),
        "Scene",
        SIZE,
        CONTROL_TAGS,
        store,
    )
    .unwrap();
    ui.dispatch(InputEvent::WindowFocus(true));
    frame(&mut ui);
    ui
}

fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree.find_by_key(ui.root(), key).expect(key)
}

fn center(ui: &FretTester, id: NodeId) -> [f32; 2] {
    let bounds = ui.tree.visual_bounds(id).unwrap();
    [
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    ]
}

fn frame(ui: &mut FretTester) {
    ui.pump(FRAME).unwrap();
    check_a11y_invariants(&ui.snapshot()).unwrap();
}

fn key(ui: &mut FretTester, key: KeyCode) {
    let stroke = KeyStroke::logical(key, Default::default());
    ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke });
}

fn overlay_store() -> DataStore {
    let mut store = DataStore::new();
    for (name, value) in [
        ("shown", false),
        ("with_opener", true),
        ("with_description", false),
        ("hide_description", false),
    ] {
        let path = store.path(name);
        assert!(store.set(path, value.into()));
    }
    store
}

fn accesskit_frame(ui: &mut FretTester) -> (Accessibility, TreeUpdate) {
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let root = ui.root();
    let [projection]: [_; 1] = bridge
        .update(
            &ui.tree,
            root,
            &mut fret_core::text::TextLayoutCache::new(),
            GraftTarget {
                tree_id: TreeId::ROOT,
                scale: 1.0,
            },
        )
        .try_into()
        .unwrap();
    (bridge, projection)
}

fn published(frame: &TreeUpdate, id: Option<AccessId>) -> Option<&Node> {
    let id = id?;
    frame
        .nodes
        .iter()
        .find_map(|(candidate, node)| (*candidate == id).then_some(node))
}

#[test]
fn dialog_receipts_survive_focus_data_and_preferences_then_reopen_during_exit() {
    let local = OVERLAY.replace(
        "        dialog {",
        "        box &pane @portal-host(space: local, clip: panel, modal: local) { width: 100%; height: 280px\n        box @portal(to: &pane) { dialog {",
    ).replace("    }\n}\n", "        } }\n    }\n}\n");
    let mut ui = mount(&local, overlay_store());
    let root = ui.root();
    let shown = ui.store.path("shown");
    let details = ui.store.path("with_description");
    let opener = node(&ui, "opener");
    let peer = node(&ui, "peer");
    let panel = node(&ui, "panel");
    let control = ui.base.control(node(&ui, "control")).unwrap();
    assert!(ui.tree.set_focus_for_seat(root, PEER, peer));
    ui.click(&Finder::Key("opener"), true).unwrap();
    let open = OpenRequest::take(&mut ui, control, shown, SeatId::PRIMARY, true);
    assert_eq!(ui.tree.layer_open_generation(panel), None);
    assert!(ui.store.set(details, true.into()));
    frame(&mut ui);
    assert_eq!(ui.tree.layer_open_generation(panel), None);
    open.accept(&mut ui);
    frame(&mut ui);
    let generation = ui
        .tree
        .layer_open_generation(panel)
        .expect("dialog opened on receipt");
    let first = node(&ui, "first");
    let close = node(&ui, "close");
    assert_eq!(ui.tree.focused(), Some(first));

    ui.dispatch(InputEvent::Cancel {
        device: ActiveInputDevice::Gamepad,
        seat: PEER,
    });
    let peer_actions = ui.take_output().actions;
    assert!(
        peer_actions.is_empty(),
        "peer Escape produced {peer_actions:?}"
    );
    assert_eq!(ui.tree.focused_for_seat(PEER), Some(peer));
    key(&mut ui, KeyCode::Escape);
    let vetoed = OpenRequest::take(&mut ui, control, shown, SeatId::PRIMARY, false);
    assert!(ui.tree.set_focus_in(root, close));
    assert!(ui.store.set(details, false.into()));
    let viewport = ViewportMetrics::new(SIZE.into());
    let mut preferences = SurfaceEnvironment::new(viewport, 1.0, 1.0);
    preferences.high_contrast = true;
    preferences.reduced_motion = Some(true);
    ui.store
        .set_surface_environment(&ui.tree, root, preferences);
    ui.tree.set_reduced_motion(true);
    ui.store
        .set_system_locale(Some("ar"), document_direction(Some("ar")));
    frame(&mut ui);
    assert!(ui.tree.root_direction().is_rtl());
    assert!(ui.tree.reduced_motion());
    assert_eq!(
        ui.tree.style(panel).unwrap().border_color,
        fret_render::Color::BLACK
    );
    assert_eq!(ui.tree.layer_open_generation(panel), Some(generation));
    assert_eq!(ui.tree.focused(), Some(close));
    assert!(vetoed.reject(&mut ui));
    frame(&mut ui);
    let (bridge, projection) = accesskit_frame(&mut ui);
    assert!(
        ui.tree
            .semantic_node(opener)
            .unwrap()
            .flags
            .contains(fret_core::semantics::SemanticsFlags::EXPANDED)
    );
    assert!(
        published(&projection, bridge.published_id(panel))
            .unwrap()
            .is_modal()
    );
    assert_eq!(projection.focus, bridge.published_id(close).unwrap());

    ui.tree.set_reduced_motion(false);
    preferences.reduced_motion = Some(false);
    ui.store
        .set_surface_environment(&ui.tree, root, preferences);
    frame(&mut ui);
    key(&mut ui, KeyCode::Escape);
    let accepted = OpenRequest::take(&mut ui, control, shown, SeatId::PRIMARY, false);
    assert_ne!(accepted.key, vetoed.key);
    assert!(
        !vetoed.reject(&mut ui),
        "stale veto must not settle a newer close"
    );
    assert!(ui.tree.set_focus_in(root, first));
    assert!(ui.store.set(details, true.into()));
    frame(&mut ui);
    assert_eq!(ui.tree.layer_open_generation(panel), Some(generation));
    accepted.accept(&mut ui);
    frame(&mut ui);
    assert!(
        ui.tree.is_exiting_subtree(panel),
        "close must start its exit motion"
    );

    assert!(ui.store.set(shown, true.into()));
    frame(&mut ui);
    assert!(!ui.tree.is_exiting_subtree(panel));
    let reopened = ui
        .tree
        .layer_open_generation(panel)
        .expect("reopened during exit");
    assert_ne!(reopened, generation);
    assert!(!accepted.reject(&mut ui));
    ui.pump(Duration::from_millis(300)).unwrap();
    assert_eq!(ui.tree.layer_open_generation(panel), Some(reopened));
    assert_eq!(ui.tree.focused(), Some(first));
    assert!(
        ui.tree
            .can_interact_for_seat(root, SeatId::PRIMARY, close, Interaction::Focus)
    );
    assert_retained_topology(&ui.tree);
}

#[test]
fn dialog_and_popover_publish_only_live_description_targets_after_opener_removal() {
    for tag in ["dialog", "popover"] {
        let source = if tag == "popover" {
            OVERLAY.replace("        dialog {", "        popover {").replace(
                "            col @part(content)",
                "            else { button @part(trigger) { key: \"replacement\"; value: \"New opener\"; width: 100px; height: 30px } }\n            col @part(content)",
            )
        } else {
            OVERLAY.to_owned()
        };
        let mut ui = mount(&source, overlay_store());
        let shown = ui.store.path("shown");
        let with_opener = ui.store.path("with_opener");
        let description = ui.store.path("with_description");
        let hidden = ui.store.path("hide_description");
        let opener = node(&ui, "opener");
        let panel = node(&ui, "panel");
        let control = ui.base.control(node(&ui, "control")).unwrap();
        ui.click(&Finder::Key("opener"), true).unwrap();
        OpenRequest::take(&mut ui, control, shown, SeatId::PRIMARY, true).accept(&mut ui);
        frame(&mut ui);
        let fallback = node(&ui, "fallback");
        let assert_links = |ui: &mut FretTester, expected: &[NodeId]| {
            let (bridge, projection) = accesskit_frame(ui);
            let panel =
                published(&projection, bridge.published_id(panel)).expect("panel published");
            let expected: Vec<_> = expected
                .iter()
                .map(|&id| bridge.published_id(id).unwrap())
                .collect();
            assert_eq!(panel.described_by(), expected);
        };
        assert_links(&mut ui, &[fallback]);
        assert!(ui.store.set(description, true.into()));
        frame(&mut ui);
        let details = node(&ui, "description");
        assert_links(&mut ui, &[details, fallback]);
        assert!(ui.store.set(hidden, true.into()));
        frame(&mut ui);
        assert_links(&mut ui, &[fallback]);
        assert!(ui.store.set(description, false.into()));
        frame(&mut ui);
        assert_links(&mut ui, &[fallback]);
        assert!(ui.tree.kind(details).is_none());

        let opener = ui.tree.occupant_id(opener).unwrap();
        assert!(ui.store.set(with_opener, false.into()));
        frame(&mut ui);
        assert!(!opener.is_live_in(&ui.tree));
        assert!(ui.store.set(shown, false.into()));
        ui.pump_until_settled().unwrap();
        assert_eq!(ui.tree.layer_open_generation(panel), None, "{tag}");
        assert_ne!(ui.tree.focused(), Some(opener.node));
        let (bridge, projection) = accesskit_frame(&mut ui);
        assert!(bridge.published_id(opener.node).is_none());
        assert!(bridge.published_id(panel).is_none());
        assert!(published(&projection, Some(projection.focus)).is_some());
        let root = ui.root();
        let peer = node(&ui, "peer");
        if tag == "dialog" {
            let finding = inspect_stale_modal_backdrop(
                &ui.tree,
                root,
                panel,
                ModalExitProbe {
                    seat: SeatId::PRIMARY,
                    target: peer,
                    point: center(&ui, peer),
                },
            );
            assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
        }
        assert_retained_topology(&ui.tree);
    }
}

#[test]
fn drawer_cancel_and_veto_rebound_before_keyboard_resize_and_tail_scroll() {
    let mut store = DataStore::new();
    let shown = store.path("shown");
    assert!(store.set(shown, true.into()));
    let mut ui = mount(
        r#"@fret(1)
extern shown: Bool
template Scene {
    col { width: 100%; height: 100%
        drawer { key: "control"; open <=> shown; side: "bottom"; swipe: true
            col @part(content) { key: "panel"; width: 240px; height: 220px; max-height: 100vh
                aria-label: "Filters"
                box @part(handle) { key: "grip"; height: 28px; flex-shrink: 0 }
                scroll_view { key: "scroll"; scroll-axis: "vertical"; scroll-mode: "auto"; height: 100%; min-height: 0px; flex-direction: "column"
                    for i in ([0, 1, 2, 3, 4, 5, 6, 7]) key (i) {
                        button { key: f"item-{i}"; value: f"Filter {i}"; height: 40px; flex-shrink: 0 }
                    }
                }
            }
        }
    }
}
"#,
        store,
    );
    let panel = node(&ui, "panel");
    let handle = node(&ui, "grip");
    let scroll = node(&ui, "scroll");
    let last = node(&ui, "item-7");
    let control = ui.base.control(node(&ui, "control")).unwrap();
    let rest = center(&ui, panel);
    let generation = ui.tree.layer_open_generation(panel).unwrap();
    let pointer = PointerId::Touch(5);
    let drag = |ui: &mut FretTester| {
        let start = center(ui, handle);
        let end = [start[0], start[1] + 180.0];
        ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(pointer, start));
        ui.dispatch(PointerPhase::Move([0.0, 180.0]).at(pointer, end));
        frame(ui);
        assert!(ui.tree.state_attr(panel, "data-swipe-offset").is_some());
        end
    };
    drag(&mut ui);
    ui.dispatch(InputEvent::PointerCancel { id: pointer });
    ui.pump_until_settled().unwrap();
    assert!(ui.take_output().actions.is_empty());
    assert!(ui.tree.pointer_capture(pointer).is_none());
    assert_eq!(center(&ui, panel), rest);

    let end = drag(&mut ui);
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(pointer, end));
    let request = OpenRequest::take(&mut ui, control, shown, SeatId::PRIMARY, false);
    frame(&mut ui);
    assert_eq!(
        ui.tree.state_attr(panel, "data-swipe-offset"),
        Some("180"),
        "release must retain the swipe offset until receipt"
    );
    assert!(request.reject(&mut ui));
    frame(&mut ui);
    assert_eq!(
        ui.tree.state_attr(panel, "data-swipe-recovering"),
        Some("true")
    );
    ui.pump_until_settled().unwrap();
    assert_eq!(center(&ui, panel), rest);
    assert_eq!(ui.tree.state_attr(panel, "data-swipe-offset"), None);

    let viewport = ViewportMetrics::new([SIZE.0, 160.0]);
    ui.set_viewport(viewport);
    frame(&mut ui);
    assert_eq!(ui.tree.layer_open_generation(panel), Some(generation));
    let bounds = Rect::new(0.0, 0.0, SIZE.0, 160.0);
    assert!(
        ui.tree.scroll_limit(scroll)[1] > 0.0,
        "panel {:?}, scroll {:?}, tail {:?}",
        ui.tree.visual_bounds(panel),
        ui.tree.visual_bounds(scroll),
        ui.tree.visual_bounds(last)
    );
    assert_eq!(
        inspect_overlay_tail_reachability(&ui.tree, bounds, scroll, last).verdict,
        OracleVerdict::Fail
    );
    let point = center(&ui, scroll);
    ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point,
        delta: [0.0, 500.0],
        modifiers: Default::default(),
    });
    ui.pump_until_settled().unwrap();
    let finding = inspect_overlay_tail_reachability(&ui.tree, bounds, scroll, last);
    assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
    assert_retained_topology(&ui.tree);
}
