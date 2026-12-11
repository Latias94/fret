#![forbid(unsafe_code)]

use std::time::Duration;

use fret_base::{BaseRuntime, CollectionItem, ControlEvent, ControlInput, WriteOutcome};
use fret_core::{
    ChangeSource, InputDeviceId, InputEvent, KeyCode, NavDirection, NodeId, PointerButton,
    PointerId, SeatId, UiTree,
    behaviors::{Interaction, Layer, LayerKind, PortalClip, PortalModal},
    input::PointerLockCursor,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, VirtualRowPool, parse_blueprint, patch::MountedBlueprint};

const MOUSE_A: InputDeviceId = InputDeviceId(41);
const MOUSE_B: InputDeviceId = InputDeviceId(42);
const SECONDARY: SeatId = SeatId(2);

#[derive(Default)]
struct Scene {
    base: BaseRuntime,
    tree: UiTree,
    store: DataStore,
}

impl Scene {
    fn mount(&mut self, source: &str) -> MountedBlueprint {
        let mount = self
            .base
            .mount(
                &mut self.tree,
                &mut self.store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        self.layout();
        mount
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([400.0, 300.0])));
        self.base.sync_layout(&mut self.tree);
    }

    fn node(&self, surface: NodeId, key: &str) -> NodeId {
        self.tree.find_by_key(surface, key).unwrap()
    }

    fn center(&self, node: NodeId) -> [f32; 2] {
        crate::common::center(&self.tree, node)
    }

    fn send(&mut self, surface: NodeId, device: InputDeviceId, event: InputEvent) {
        self.base.dispatch_for_pointer(
            &mut self.tree,
            &mut self.store,
            surface,
            event,
            Default::default(),
            (Some(device), None),
        );
    }

    fn key(&mut self, surface: NodeId, key: KeyCode) {
        self.send(surface, MOUSE_A, crate::common::key_down(key));
    }

    #[track_caller]
    fn activate(&mut self, surface: NodeId, target: NodeId, seat: SeatId) -> fret_base::EditKey {
        self.base
            .handle(
                &mut self.tree,
                &mut self.store,
                surface,
                ControlInput {
                    target,
                    seat,
                    source: ChangeSource::Gamepad,
                    event: ControlEvent::Activate,
                },
            )
            .unwrap()
    }

    fn advance(&mut self, millis: u64) {
        let elapsed = Duration::from_millis(millis);
        let _ = self.tree.tick_animations(elapsed.as_secs_f32());
        self.base.advance(
            &mut self.tree,
            &mut self.store,
            self.base.frame_counter() + 1,
            elapsed,
        );
        self.layout();
    }
}

const SCROLLING_MENU: &str = r#"@fret(1)
export component Main() {
    row {
        menu {
            row(key: "trigger", w: 120px, h: 32px) as export part trigger
            row(w: 120px, h: 65px) as export part content {
                scroll_view(key: "scroll", w: 120px, h: 65px, axis: .y) {
                    col(w: 120px, h: 128px) {
                        menu_item(key: "one", w: 120px, h: 32px) as export part entry
                        menu_item(key: "two", w: 120px, h: 32px) as export part entry
                        menu_item(key: "three", w: 120px, h: 32px) as export part entry
                        menu_item(w: 120px, h: 32px) as export part entry
                    }
                }
            }
        }
    }
}"#;

#[test]
fn stationary_menu_pointer_focus_is_independent_for_two_seats_and_surfaces() {
    for shared_surface in [false, true] {
        let mut scene = Scene::default();
        let first = scene.mount(SCROLLING_MENU).root();
        let second = if shared_surface {
            first
        } else {
            scene.mount(SCROLLING_MENU).root()
        };
        scene.tree.set_pointer_device_seat(MOUSE_B, SECONDARY);
        scene.activate(first, scene.node(first, "trigger"), SeatId::PRIMARY);
        if !shared_surface {
            scene.activate(second, scene.node(second, "trigger"), SECONDARY);
        }
        scene.layout();
        let first_point = scene.center(scene.node(first, "one"));
        let second_point = scene.center(scene.node(second, "one"));
        for (surface, device, seat, point) in [
            (first, MOUSE_A, SeatId::PRIMARY, first_point),
            (second, MOUSE_B, SECONDARY, second_point),
        ] {
            scene.send(
                surface,
                device,
                InputEvent::PointerMove {
                    id: PointerId::Mouse,
                    point,
                    delta: [0.0; 2],
                },
            );
            assert_eq!(
                scene.tree.focused_for_seat(seat),
                Some(scene.node(surface, "one"))
            );
        }
        let wheel = |point, delta| InputEvent::Wheel {
            id: PointerId::Mouse,
            point,
            delta: [0.0, delta],
            modifiers: Default::default(),
        };
        scene.send(first, MOUSE_A, wheel(first_point, 32.0));
        scene.advance(450);
        assert_eq!(scene.tree.focused(), Some(scene.node(first, "two")));
        scene.key(first, KeyCode::Arrow(NavDirection::Down));
        assert_eq!(scene.tree.focused(), Some(scene.node(first, "three")));

        let (delta, expected) = if shared_surface {
            (-32.0, "one")
        } else {
            (32.0, "two")
        };
        scene.send(second, MOUSE_B, wheel(second_point, delta));
        scene.advance(450);
        assert_eq!(
            scene.tree.focused_for_seat(SECONDARY),
            Some(scene.node(second, expected))
        );
        assert_eq!(scene.tree.focused(), Some(scene.node(first, "three")));
    }
}

const MENU_BAR: &str = r#"@fret(1)
export component Main() {
    row {
        menu_bar {
            menu(key: "control") as export part entry {
                row(key: "trigger", w: 100px, h: 30px) as export part trigger
                row(key: "panel", w: 100px, h: 30px) as export part content {
                    menu_item(w: 100px, h: 30px) as export part entry
                }
            }
        }
    }
}"#;

const SELECT: &str = r#"@fret(1)
export component Main() {
    row {
        select(key: "control") {
            row(key: "trigger", w: 100px, h: 30px) as export part trigger
            row(key: "panel", w: 100px, h: 30px) as export part content {
                row(key: "first", w: 100px, h: 30px) as export part option
            }
        }
    }
}"#;

const CONTEXT_MENU: &str = r#"@fret(1)
export component Main() {
    row {
        context_menu {
            row(key: "trigger", w: 100px, h: 30px) as export part trigger
            row(key: "panel", w: 100px, h: 30px) as export part content {
                menu_item(w: 100px, h: 30px) as export part entry
            }
        }
    }
}"#;

#[test]
fn menu_bar_and_select_leases_release_on_escape_and_seat_retirement() {
    for source in [MENU_BAR, SELECT] {
        for retire_seat in [false, true] {
            let mut scene = Scene::default();
            let surface = scene.mount(source).root();
            if retire_seat {
                scene.tree.set_pointer_device_seat(MOUSE_A, SECONDARY);
            }
            let trigger = scene.node(surface, "trigger");
            let panel = scene.node(surface, "panel");
            let id = PointerId::Mouse;
            let point = scene.center(trigger);
            let button = PointerButton::Primary;
            scene.send(
                surface,
                MOUSE_A,
                InputEvent::PointerDown { id, point, button },
            );
            assert_eq!(
                scene
                    .tree
                    .pointer_capture_for_device(MOUSE_A, id)
                    .unwrap()
                    .target,
                panel
            );
            if retire_seat {
                scene.tree.retire_input_seat(SECONDARY);
            } else {
                scene.key(surface, KeyCode::Escape);
            }
            scene.advance(1);
            assert_eq!(scene.tree.pointer_capture_for_device(MOUSE_A, id), None);
        }
    }
}

#[test]
fn retiring_a_menu_bar_select_or_context_hold_preserves_a_replacement_capture() {
    for (source, id, owner) in [
        (MENU_BAR, PointerId::Mouse, "panel"),
        (SELECT, PointerId::Mouse, "panel"),
        (CONTEXT_MENU, PointerId::Touch(1), "trigger"),
    ] {
        let mut scene = Scene::default();
        let surface = scene.mount(source).root();
        scene.tree.set_pointer_device_seat(MOUSE_A, SECONDARY);
        let trigger = scene.node(surface, "trigger");
        let point = scene.center(trigger);
        let button = PointerButton::Primary;
        scene.send(
            surface,
            MOUSE_A,
            InputEvent::PointerDown { id, point, button },
        );
        let capture = scene.tree.pointer_capture_for_device(MOUSE_A, id).unwrap();
        assert_eq!(capture.target, scene.node(surface, owner));
        let retired = scene
            .tree
            .controller_capture_token_for_device(MOUSE_A, id)
            .unwrap();
        // Retiring SECONDARY immediately clears its own capture before any replacement is installed.
        scene.tree.retire_input_seat(SECONDARY);
        assert_eq!(scene.tree.pointer_capture_for_device(MOUSE_A, id), None);
        let replacement_target = if scene.tree.can_interact_for_seat(
            surface,
            SeatId::PRIMARY,
            capture.target,
            Interaction::Pointer,
        ) {
            capture.target
        } else {
            assert_eq!(scene.tree.opening_id(capture.target), None);
            trigger
        };
        assert!(scene.tree.capture_controller_edit_pointer_for_device(
            MOUSE_A,
            fret_core::input::PointerCapture {
                target: replacement_target,
                ..capture
            },
            PointerLockCursor::Visible,
        ));
        let replacement = scene
            .tree
            .controller_capture_token_for_device(MOUSE_A, id)
            .unwrap();
        assert_ne!(replacement, retired);
        scene.advance(500);
        assert_eq!(
            scene.tree.controller_capture_token_for_device(MOUSE_A, id),
            Some(replacement)
        );
        if matches!(id, PointerId::Touch(_)) {
            assert!(
                scene
                    .tree
                    .layer_open_generation(scene.node(surface, "panel"))
                    .is_none()
            );
        }
    }
}

#[test]
fn context_hold_consumes_its_capture_on_completion_escape_or_seat_retirement() {
    for interruption in [None, Some(false), Some(true)] {
        let mut scene = Scene::default();
        let surface = scene.mount(CONTEXT_MENU).root();
        if interruption == Some(true) {
            scene.tree.set_pointer_device_seat(MOUSE_A, SECONDARY);
        }
        let id = PointerId::Touch(1);
        let point = scene.center(scene.node(surface, "trigger"));
        let button = PointerButton::Primary;
        scene.send(
            surface,
            MOUSE_A,
            InputEvent::PointerDown { id, point, button },
        );
        assert!(scene.tree.pointer_capture_for_device(MOUSE_A, id).is_some());
        match interruption {
            Some(true) => scene.tree.retire_input_seat(SECONDARY),
            Some(false) => scene.key(surface, KeyCode::Escape),
            None => {}
        }
        scene.advance(if interruption.is_some() { 1 } else { 500 });
        assert_eq!(scene.tree.pointer_capture_for_device(MOUSE_A, id), None);
        scene.advance(500);
        assert_eq!(
            scene
                .tree
                .layer_open_generation(scene.node(surface, "panel"))
                .is_some(),
            interruption.is_none()
        );
    }
}

#[test]
fn a_retired_seat_cannot_deliver_a_controlled_menu_open_receipt() {
    let mut scene = Scene::default();
    let shown = scene.store.path("shown");
    assert!(scene.store.set(shown, false.into()));
    let source = MENU_BAR
        .replace(
            "@fret(1)",
            "@fret(1)\nextern readonly shown: Bool\naction change(Bool)",
        )
        .replace(
            "menu(key: \"control\") as export part entry {",
            "menu(key: \"control\", open: shown) as export part entry {\n                on open_change(open) => emit change(open)",
        );
    let mount = scene.mount(&source);
    let surface = mount.root();
    let trigger = scene.node(surface, "trigger");
    let panel = scene.node(surface, "panel");
    assert!(scene.tree.set_focus_for_seat(surface, SECONDARY, trigger));
    let stale = scene.activate(surface, trigger, SECONDARY);
    scene.tree.retire_input_seat(SECONDARY);
    let outcome = |revision| WriteOutcome::Accepted {
        canonical: true.into(),
        revision,
    };
    assert!(
        !scene
            .base
            .acknowledge_write(&mut scene.tree, &mut scene.store, stale, outcome(1))
    );
    assert!(scene.tree.layer_open_generation(panel).is_none());
    assert_eq!(scene.tree.focused_for_seat(SECONDARY), None);

    let current = scene.activate(surface, trigger, SECONDARY);
    assert!(
        scene
            .base
            .acknowledge_write(&mut scene.tree, &mut scene.store, current, outcome(2))
    );
    assert!(scene.tree.layer_open_generation(panel).is_some());
}

#[test]
fn virtual_collection_keeps_a_secondary_seat_editor_outside_the_primary_modal() {
    let mut scene = Scene::default();
    let surface = scene
        .mount(
            r#"@fret(1)
export component Main() {
    row {
        col(key: "left", w: 150px, h: 160px) {
            button(key: "opener", w: 80px, h: 24px)
            button(key: "modal", w: 100px, h: 60px)
        }
        listbox(key: "list") {
            row(w: 160px, h: 100px) as export part content
        }
    }
}"#,
        )
        .root();
    let list = scene.base.control(scene.node(surface, "list")).unwrap();
    assert!(scene.base.set_collection_items(
        &mut scene.tree,
        list,
        vec![
            CollectionItem::new("editing", "Editing"),
            CollectionItem::new("next", "Next")
        ],
    ));
    let row = parse_blueprint(
        r#"@fret(1)
export component Row() {
    row {
        text("Edit", key: "editor", h: 24px, focus_mode: .all)
    }
}"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut pool = VirtualRowPool::new(row, "Row", 2, std::iter::empty::<&str>());
    let realize = |scene: &mut Scene, pool: &mut VirtualRowPool<_>, index| {
        assert!(
            scene
                .base
                .reconcile_collection_window(
                    &mut scene.tree,
                    &mut scene.store,
                    list,
                    pool,
                    [(index, &[][..])],
                )
                .unwrap()
        );
        scene.layout();
    };
    realize(&mut scene, &mut pool, 0);
    let editor_key = "editing".into();
    let editor_row = pool.row_mount(&editor_key).unwrap().root();
    let editor = scene.node(editor_row, "editor");
    scene.tree.set_text_input(editor, Some(Default::default()));
    scene.tree.set_text_editing(editor, true);
    assert!(scene.tree.is_text_editing(editor));
    assert!(scene.tree.set_focus_for_seat(surface, SECONDARY, editor));
    let (left, opener, modal) = (
        scene.node(surface, "left"),
        scene.node(surface, "opener"),
        scene.node(surface, "modal"),
    );
    assert!(scene.tree.set_focus_in(surface, opener));
    let host = scene
        .tree
        .capture_portal_host(surface, left, PortalClip::Panel, PortalModal::Local)
        .unwrap();
    scene
        .tree
        .open_portal(
            host,
            Layer::new(modal, LayerKind::Modal).with(|layer| layer.initial_focus = Some(modal)),
            None,
            None,
            SeatId::PRIMARY,
        )
        .unwrap();
    assert_eq!(scene.tree.focused_for_seat(SECONDARY), Some(editor));
    assert!(
        scene
            .tree
            .can_interact_for_seat(surface, SECONDARY, editor, Interaction::Edit)
    );
    realize(&mut scene, &mut pool, 1);
    assert_eq!(pool.row_mount(&editor_key).unwrap().root(), editor_row);
    assert!(scene.tree.is_text_editing(editor));
}
