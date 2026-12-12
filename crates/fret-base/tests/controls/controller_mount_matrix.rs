use std::time::Duration;

use fret_base::{BaseRuntime, CONTROL_TAGS, ControlEvent, ControlId, ControlInput, TreeRow};
use fret_core::{
    ChangeSource, InputEvent, KeyCode, NodeId, PointerButton, PointerId, SeatId, UiAction, UiTree,
    WakeReason,
    input::{
        DragKindId, DragPayload, InputDeviceId, PhysicalSequenceId, PointerPhase,
        PointerSequenceKey,
    },
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, UiValue, parse_blueprint,
    patch::MountedBlueprint,
    runtime::{BundleMountOptions, FretBundle, MountedBundle},
};

use crate::common::{center, click_events, key_down};

enum Mount {
    Source(Box<MountedBlueprint>),
    Bundle(Box<MountedBundle>),
}

struct Scene {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: Mount,
    root: NodeId,
}

fn for_each_mount(source: &str, actions: &[&str], check: impl Fn(&mut Scene)) {
    for binary in [false, true] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut base = BaseRuntime::default();
        let (mount, root) = if binary {
            let bundle = FretBundle::compile_single_module(source).unwrap();
            let mount = bundle
                .mount(
                    "Page",
                    &mut tree,
                    &mut store,
                    BundleMountOptions {
                        actions,
                        tags: CONTROL_TAGS,
                        ..Default::default()
                    },
                )
                .unwrap();
            base.attach_bundle(&mut tree, &mut store, &mount).unwrap();
            let root = mount.root();
            (Mount::Bundle(Box::new(mount)), root)
        } else {
            let mount = base
                .mount(
                    &mut tree,
                    &mut store,
                    parse_blueprint(source).unwrap(),
                    "Page",
                    Default::default(),
                )
                .unwrap();
            let root = mount.root();
            (Mount::Source(Box::new(mount)), root)
        };
        let mut scene = Scene {
            tree,
            store,
            base,
            mount,
            root,
        };
        scene.flush();
        check(&mut scene);
    }
}

impl Scene {
    fn flush(&mut self) {
        match &mut self.mount {
            Mount::Source(mount) => self
                .base
                .flush(&mut self.tree, &mut self.store, mount)
                .unwrap(),
            Mount::Bundle(mount) => self
                .base
                .flush_bundle(&mut self.tree, &mut self.store, mount)
                .unwrap(),
        }
        self.layout();
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([480.0, 640.0])));
        self.base.sync_layout(&mut self.tree);
    }

    fn node(&self, name: &str) -> NodeId {
        match &self.mount {
            Mount::Source(mount) => mount.named_node(name),
            Mount::Bundle(mount) => mount.named_node(name),
        }
        .unwrap_or_else(|| panic!("missing node {name}"))
    }

    fn control(&self, name: &str) -> ControlId {
        self.base.control(self.node(name)).unwrap()
    }

    fn value(&self, name: &str) -> &UiValue {
        self.base
            .state(self.control(name))
            .unwrap()
            .accepted_value()
    }

    fn text(&self, name: &str) -> &str {
        self.tree.text_edit(self.node(name)).unwrap().draft()
    }

    fn dispatch(&mut self, event: InputEvent) {
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            self.root,
            event,
            Default::default(),
        );
    }

    fn click(&mut self, name: &str) {
        for event in click_events(center(&self.tree, self.node(name))) {
            self.dispatch(event);
        }
    }

    fn activate(&mut self, name: &str) {
        let target = self.node(name);
        self.base.handle(
            &mut self.tree,
            &mut self.store,
            self.root,
            ControlInput {
                target,
                source: ChangeSource::Keyboard,
                seat: SeatId::PRIMARY,
                event: ControlEvent::Activate,
            },
        );
    }

    fn edit(&mut self, name: &str, selection: [usize; 2], text: &str) {
        let editor = self.node(name);
        assert!(self.tree.set_focus_in(self.root, editor));
        assert!(self.tree.set_text_selection_utf16(editor, selection));
        self.dispatch(InputEvent::TextCommit(text.into()));
    }

    fn open_collection(&mut self, name: &str) {
        let id = self.control(name);
        assert!(
            self.base
                .open_collection(&mut self.tree, self.root, id, SeatId::PRIMARY)
        );
        self.layout();
    }
}

#[test]
fn collection_and_editor_interactions_match_between_mounts() {
    for_each_mount(
        r#"@fret(1)
action run_command(String)
export component Page() {
    col(w: 320px, h: 540px) {
        select &chooser(placement_gap: 8) {
            row &choose(w: 120px, h: 30px) as part trigger { text("Choose") }
            col &options(w: 120px, h: 60px) as part content {
                text &choose_alpha("Alpha", item_key: "alpha", h: 28px) as part option
                text &choose_beta("Beta", item_key: "beta", h: 28px) as part option
            }
        }
        combobox &combo {
            text_input &search(w: 120px, h: 28px) as part input
            col &matches(w: 120px, h: 60px) as part content {
                text("Alpha", item_key: "alpha", h: 28px) as part option
                text &match_beta("Beta", item_key: "beta", h: 28px) as part option
            }
        }
        command_palette &palette(authored_results: true) {
            col &commands(w: 160px, h: 68px) as part content {
                text_input &query(w: 160px, h: 28px) as part input
                col as part results {
                    button &command(value: "Run", item_key: "run", w: 160px, h: 28px) as part option {
                        on click => emit run_command("run")
                    }
                }
            }
        }
        field &field(default_value: "hello") {
            text_input &field_editor(w: 120px, h: 28px) as part input
        }
        pin_input &pin(length: 4, pattern: "numeric", default_value: "12") {
            text_input &pin_editor(w: 120px, h: 28px) as part input
        }
    }
}
"#,
        &["run_command"],
        |ui| {
            ui.activate("choose");
            ui.layout();
            let popup = ui.node("options");
            let layer = ui
                .tree
                .surface_layers(ui.root)
                .find(|layer| layer.root == popup)
                .unwrap();
            assert_eq!(layer.placement.unwrap().gap, 8.0);
            ui.activate("choose_beta");
            assert_eq!(ui.value("chooser").as_str(), Some("beta"));
            assert_eq!(ui.tree.layer_surface(popup), None);

            ui.open_collection("combo");
            ui.edit("search", [0, 0], "Be");
            let combo = ui.base.collection(ui.control("combo")).unwrap();
            assert_eq!(combo.filter_query(), "Be");
            ui.activate("match_beta");
            assert_eq!(ui.value("combo").as_str(), Some("beta"));
            assert_eq!(ui.tree.layer_surface(ui.node("matches")), None);

            let palette = ui.node("commands");
            ui.open_collection("palette");
            assert_eq!(ui.tree.focused(), Some(ui.node("query")));
            assert_eq!(ui.tree.layer_surface(palette), Some(ui.root));
            ui.dispatch(key_down(KeyCode::Enter));
            let actions: Vec<_> = ui
                .store
                .publish_frame(&mut ui.tree, [])
                .unwrap()
                .into_actions()
                .collect();
            let [
                UiAction::Trigger {
                    action,
                    source,
                    payload,
                    ..
                },
            ] = actions.as_slice()
            else {
                panic!("expected one command action, got {actions:?}");
            };
            assert_eq!(
                ui.store.action_interner().resolve(*action),
                Some("run_command")
            );
            assert_eq!(*source, ui.node("command"));
            assert_eq!(payload.as_ref().and_then(UiValue::as_str), Some("run"));
            ui.dispatch(key_down(KeyCode::Escape));
            for attempt in ui.tree.drain_dismiss_attempts().collect::<Vec<_>>() {
                ui.base
                    .dismiss_attempt(&mut ui.tree, &mut ui.store, attempt);
            }
            assert_eq!(ui.tree.layer_surface(palette), None);

            assert_eq!(ui.text("field_editor"), "hello");
            ui.edit("field_editor", [0, 5], "updated");
            let field = ui.base.state(ui.control("field")).unwrap();
            assert_eq!(
                field.draft_value().and_then(UiValue::as_str),
                Some("updated")
            );
            assert_eq!(ui.value("field").as_str(), Some("hello"));
            ui.dispatch(key_down(KeyCode::Enter));
            assert_eq!(ui.value("field").as_str(), Some("updated"));

            assert_eq!(ui.text("pin_editor"), "12");
            ui.edit("pin_editor", [2, 2], "a3b45");
            ui.flush();
            assert_eq!(ui.text("field_editor"), "updated");
            assert_eq!(ui.text("pin_editor"), "1234");
            assert_eq!(ui.value("pin").as_str(), Some("1234"));
        },
    );
}

#[test]
fn modal_presentation_and_spring_load_match_between_mounts() {
    for_each_mount(
        r#"@fret(1)
export component Page() {
    state modal_open: Bool = true
    state close_enabled: Bool = false
    col(w: 320px, h: 320px) {
        row &drag(w: 100px, h: 30px)
        popover &popover(spring_load_delay: 25ms) {
            row &spring_target(w: 100px, h: 40px) as part trigger
            row &spring_panel(w: 100px, h: 40px) as part content
        }
        row &enable_close(w: 100px, h: 28px) {
            on click => { set close_enabled = true }
        }
        dialog &dialog(open: modal_open, dismiss_on_escape: false, dismiss_on_backdrop: false,
                       scrim_blur: 8px, scrim_color: #223344) {
            col &modal(w: 180px, h: 90px) as part content {
                button &close(w: 80px, h: 24px, disabled: !close_enabled) as part close {
                    on click => { set modal_open = false }
                }
            }
        }
    }
}
"#,
        &[],
        |ui| {
            let modal = ui.node("modal");
            let dialog = ui.control("dialog");
            assert!(
                ui.base
                    .overlay_state(&ui.tree, dialog)
                    .unwrap()
                    .requested_open
            );
            assert_eq!(ui.tree.layer_surface(modal), None);
            ui.click("enable_close");
            ui.store.publish_frame(&mut ui.tree, []).unwrap();
            ui.flush();
            let layer = ui
                .tree
                .surface_layers(ui.root)
                .find(|layer| layer.root == modal)
                .unwrap();
            assert_eq!(layer.backdrop_blur, 8.0);
            assert_eq!(
                layer.scrim_color,
                fret_render::Color::from_srgb8(0x22, 0x33, 0x44, 255)
            );
            ui.click("close");
            ui.store.publish_frame(&mut ui.tree, []).unwrap();
            ui.flush();
            assert_eq!(ui.tree.layer_surface(modal), None);

            let (drag, target, panel) = (
                ui.node("drag"),
                ui.node("spring_target"),
                ui.node("spring_panel"),
            );
            ui.tree
                .set_drag_source(drag, Some(DragPayload::new(DragKindId(1), 9)));
            ui.tree.sample_frame_time(10_000_000);
            let key = PointerSequenceKey {
                device: InputDeviceId(9),
                pointer: PointerId::Mouse,
                button: PointerButton::Primary,
                sequence: PhysicalSequenceId(1),
            };
            let start = center(&ui.tree, drag);
            let gesture = ui
                .tree
                .begin_pointer_sequence(ui.root, SeatId::PRIMARY, key, start, 1)
                .unwrap();
            ui.tree
                .register_transfer_drag_candidate(gesture, drag, 1, 6.0, false)
                .unwrap();
            assert!(ui.tree.seal_pointer_sequence(gesture).is_empty());
            let _ = ui
                .tree
                .advance_pointer_sequence(key, [start[0] + 10.0, start[1]], 2);
            let point = center(&ui.tree, target);
            let _ = ui.tree.dispatch_transfer_drag(
                ui.root,
                key,
                PointerPhase::Move([0.0; 2]),
                point,
                Default::default(),
            );
            assert!(
                ui.tree
                    .surface_wake_snapshot(ui.root, ui.tree.frame_monotonic_ns())
                    .unwrap()
                    .sources
                    .iter()
                    .any(|source| source.reason == WakeReason::SpringLoad)
            );
            for (frame, ms) in [(1, 34), (2, 35), (3, 60)] {
                ui.tree.sample_frame_time(ms * 1_000_000);
                let _ = ui.tree.tick_animations(0.0);
                ui.base
                    .advance(&mut ui.tree, &mut ui.store, frame, Duration::ZERO);
                assert_eq!(ui.tree.layer_surface(panel), (frame > 1).then_some(ui.root));
                assert!(ui.tree.take_spring_load(ui.root).is_none());
            }
        },
    );
}

#[test]
fn tree_model_radial_gesture_and_carousel_paging_match_between_mounts() {
    for_each_mount(
        r#"@fret(1)
export component Page() {
    col(w: 320px, h: 540px) {
        tree_view &outline(row_height: 30px, indentation: 16px, w: 200px, h: 80px) {
            scroll_view(w: 100%, h: 100%, axis: .y) { host_slot(key: "outline-content") as part content }
        }
        radial_menu &wheel(start_angle: 90deg, deadzone: 16px, w: 160px, h: 160px) {
            row(item_key: "first", w: 24px, h: 24px) as part item
            row(item_key: "second", w: 24px, h: 24px) as part item
            row(item_key: "third", w: 24px, h: 24px) as part item
            row(item_key: "fourth", w: 24px, h: 24px) as part item
        }
        carousel &carousel(w: 220px, h: 100px, slides_per_page: 2.0, swipe_threshold: 48) {
            row &next(w: 24px, h: 24px) as part next
            row(w: 80px, h: 40px) as part slide
            row(w: 80px, h: 40px) as part slide
            row &third(w: 80px, h: 40px) as part slide
            row(w: 80px, h: 40px) as part slide
        }
    }
}
"#,
        &[],
        |ui| {
            let outline = ui.control("outline");
            let mut child = TreeRow::new("child", "Child");
            child.parent = Some("parent".into());
            ui.base
                .set_tree_view_rows(
                    &mut ui.tree,
                    &mut ui.store,
                    outline,
                    [TreeRow::new("parent", "Parent"), child],
                )
                .unwrap();
            assert!(
                ui.base
                    .set_tree_row_expanded(&mut ui.tree, &mut ui.store, outline, "parent", true)
                    .unwrap()
            );
            let view = ui.base.tree_view(outline).unwrap();
            assert_eq!(view.row_info("child").unwrap().depth, 1);
            assert_eq!(view.visible_keys_in_span(25.0, 26.0), ["parent"]);
            assert_eq!(view.visible_keys_in_span(31.0, 32.0), ["child"]);

            let point = center(&ui.tree, ui.node("wheel"));
            for (distance, expected) in [(14.0, None), (52.0, Some("first"))] {
                let end = [point[0], point[1] + distance];
                ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point));
                ui.dispatch(PointerPhase::Move([0.0, distance]).at(PointerId::Mouse, end));
                ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, end));
                assert_eq!(ui.value("wheel").as_str(), expected);
            }

            assert_eq!(ui.value("carousel").as_i64(), Some(1));
            ui.activate("next");
            ui.activate("next");
            ui.flush();
            assert_eq!(ui.value("carousel").as_i64(), Some(2));
            let start = center(&ui.tree, ui.node("third"));
            let swipe = PointerId::Touch(1);
            for (distance, expected) in [(40.0, 2), (54.0, 1)] {
                let end = [start[0] + distance, start[1]];
                ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(swipe, start));
                ui.dispatch(PointerPhase::Move([distance, 0.0]).at(swipe, end));
                ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(swipe, end));
                assert_eq!(ui.value("carousel").as_i64(), Some(expected));
            }
        },
    );
}
