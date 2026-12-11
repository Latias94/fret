use fret_base::{BaseRuntime, CollectionItem, FrameClockSample, WakeDemand};
use fret_core::{
    InputEvent, NavDirection, NodeId, PointerId, SeatId, UiTree,
    input::{KeyCode, PointerButton},
    semantics::{HasPopup, SemanticsFlags},
};
use fret_data::{DataStore, UiValue, patch::MountedBlueprint};

use crate::{
    common::{center, key_down},
    virtual_viewport::{layout, mount_virtual, window},
};

struct Scene {
    base: BaseRuntime,
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
    epoch: u64,
}

impl Scene {
    fn new(source: &str) -> Self {
        let (base, tree, store, mount) = crate::common::mount(source, "Main", DataStore::new());
        let mut scene = Self {
            base,
            tree,
            store,
            mount,
            epoch: 0,
        };
        scene.layout();
        scene
    }

    fn root(&self) -> NodeId {
        self.mount.root()
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.root(), key).unwrap()
    }

    fn layout(&mut self) {
        layout(&mut self.tree);
        self.base.sync_layout(&mut self.tree);
        layout(&mut self.tree);
    }

    fn event(&mut self, event: InputEvent) {
        let root = self.root();
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            root,
            event,
            Default::default(),
        );
    }

    fn point(&self, key: &str) -> [f32; 2] {
        center(&self.tree, self.node(key))
    }

    fn press(&mut self, id: PointerId, point: [f32; 2]) {
        self.event(InputEvent::PointerDown {
            id,
            point,
            button: PointerButton::Primary,
        });
    }

    fn release(&mut self, id: PointerId, point: [f32; 2]) {
        self.event(InputEvent::PointerUp {
            id,
            point,
            button: PointerButton::Primary,
        });
    }

    fn hover(&mut self, id: PointerId, point: [f32; 2]) {
        self.event(InputEvent::PointerMove {
            id,
            point,
            delta: [0.0; 2],
        });
    }

    fn key(&mut self, key: KeyCode) {
        self.event(key_down(key));
    }

    fn at(&mut self, ms: u64) {
        self.epoch += 1;
        self.base.advance_with_timer_clock(
            &mut self.tree,
            &mut self.store,
            FrameClockSample {
                frame_epoch: self.epoch,
                dt_seconds: 0.0,
                monotonic_ns: ms * 1_000_000,
            },
        );
        self.layout();
    }

    fn wake(&self, ms: u64) -> WakeDemand {
        self.base
            .surface_timer_wake_demand(&self.tree, self.root(), ms * 1_000_000)
            .demand
    }

    fn open(&self, key: &str) -> bool {
        self.tree.layer_open_generation(self.node(key)).is_some()
    }
}

#[test]
fn trigger_press_closes_tooltip_and_attached_popover_excludes_it() {
    let mut ui = Scene::new(
        r#"
    @fret(1)
    export component Main() {
        row(w: 320px, h: 240px) {
            base_button &anchor {
                row(key: "anchor", w: 100px, h: 28px) as export part trigger
            }
            tooltip(delay_ms: 20) @attach_to(&anchor) {
                text("Help", key: "tip") as export part content
            }
            popover @attach_to(&anchor) {
                row(key: "panel", w: 130px, h: 50px) as export part content
            }
        }
    }
    "#,
    );
    let anchor = ui.node("anchor");
    let semantics = ui.tree.semantic_node(anchor).unwrap();
    assert_eq!(semantics.has_popup, Some(HasPopup::Dialog));
    assert!(semantics.flags.contains(SemanticsFlags::COLLAPSED));
    assert_eq!(semantics.controls, [ui.node("panel")]);
    ui.at(100);
    let point = ui.point("anchor");
    ui.hover(PointerId::Mouse, point);
    ui.at(121);
    assert!(ui.open("tip"));
    ui.press(PointerId::Mouse, point);
    assert!(!ui.open("tip"));
    ui.release(PointerId::Mouse, point);
    assert!(ui.open("panel"));
    assert!(
        !ui.tree
            .semantic_node(anchor)
            .unwrap()
            .flags
            .contains(SemanticsFlags::COLLAPSED)
    );
    ui.hover(PointerId::Mouse, [280.0, 180.0]);
    ui.hover(PointerId::Mouse, point);
    ui.at(800);
    assert!(!ui.open("tip"));
    ui.key(KeyCode::Escape);
    assert!(!ui.open("panel"));
}

#[test]
fn hover_card_ignores_restored_focus_and_window_refocus() {
    let mut ui = Scene::new(
        r#"
    @fret(1)
    export component Main() {
        row(w: 320px, h: 240px) {
            hover_card(delay_ms: 25) {
                row(key: "trigger", w: 100px, h: 28px) as export part trigger
                row(key: "card", w: 100px, h: 48px) as export part content
            }
            dialog(default_open: false) {
                row(key: "modal", w: 120px, h: 100px) as export part content {
                    button(label: "Close") as export part close
                }
            }
        }
    }
    "#,
    );
    let root = ui.root();
    let trigger = ui.node("trigger");
    assert!(ui.tree.set_focus_in(root, trigger));
    let modal = ui.node("modal");
    let mut layer = fret_core::behaviors::Layer::new(modal, fret_core::behaviors::LayerKind::Modal);
    layer.anchor = Some(trigger);
    ui.tree.open_layer(root, layer).unwrap();
    assert!(ui.tree.close_layer(modal));
    assert_eq!(
        ui.tree.focus_cause_for_seat(SeatId::PRIMARY),
        Some(fret_core::behaviors::FocusCause::Restored)
    );
    ui.at(100);
    assert!(!ui.open("card"));
    ui.event(InputEvent::WindowFocus(false));
    ui.event(InputEvent::WindowFocus(true));
    ui.at(200);
    assert!(!ui.open("card"));
    ui.hover(PointerId::Mouse, ui.point("trigger"));
    ui.at(240);
    assert!(ui.open("card"));
}

#[test]
fn menu_bar_corridor_preserves_the_root_dropdown_for_hover_devices() {
    for pointer in [PointerId::Pen(1), PointerId::Ray(2)] {
        let mut ui = Scene::new(
            r#"
        @fret(1)
        component Bar() wraps headless::MenuBar {
            row { slot }
        }
        export component Main() {
            col(w: 320px, h: 240px) {
                Bar {
                    menu as export part entry {
                        row(key: "first", w: 90px, h: 26px) as export part trigger
                        col(key: "first_panel", w: 164px, h: 56px) as export part content {
                            menu_item(a11y_label: "First item", h: 26px) as export part entry
                        }
                    }
                    menu as export part entry {
                        row(key: "second", w: 90px, h: 26px) as export part trigger
                        col(key: "second_panel", w: 164px, h: 56px) as export part content {
                            menu_item(a11y_label: "Second item", h: 26px) as export part entry
                        }
                    }
                }
            }
        }
        "#,
        );
        ui.at(100);
        let first = ui.point("first");
        ui.hover(pointer, first);
        ui.press(pointer, first);
        ui.release(pointer, first);
        ui.layout();
        assert!(ui.open("first_panel"));
        let anchor = ui.tree.visual_bounds(ui.node("first")).unwrap();
        let panel = ui.tree.visual_bounds(ui.node("first_panel")).unwrap();
        ui.hover(
            pointer,
            [
                anchor.x + anchor.width - 2.0,
                anchor.y + anchor.height - 2.0,
            ],
        );
        ui.hover(
            pointer,
            [
                anchor.x + anchor.width + 2.0,
                (anchor.y + anchor.height + panel.y) / 2.0,
            ],
        );
        assert_ne!(ui.wake(100), WakeDemand::ContinuousFrame);
        assert!(ui.open("first_panel"));
        ui.hover(pointer, ui.point("first_panel"));
        assert!(ui.open("first_panel"));
        ui.hover(pointer, ui.point("second"));
        assert_ne!(ui.wake(100), WakeDemand::ContinuousFrame);
        ui.at(700);
        assert!(ui.open("second_panel"));
        assert!(!ui.open("first_panel"));
    }
}

#[test]
fn virtual_portal_combobox_keeps_highlight_and_commits_the_key_during_remote_search() {
    let (base, tree, store, mount) = mount_virtual(
        r#"
    @fret(1)
    extern readonly rows: VirtualAdapter<u64>
    action create(String) = "create"
    export component Main() {
        col {
            row &host(w: 250px, h: 180px) @portal_host(space: .local, clip: .panel, modal: .local)
            row @portal(to: &host) {
                combobox(key: "combo", multiple: true, local_filter: false) {
                    on create(value) => emit create(value)
                    text_input(key: "editor", w: 140px, h: 26px) as export part input
                    scroll_view(w: 140px, h: 60px) as export part content {
                        for item in @virtual(rows, extent: 40px, capacity: 2, overscan: 0) {
                            row(item_key: item, w: 120px, h: 32px) as export part option
                        }
                    }
                }
            }
        }
    }
    "#,
    );
    let mut ui = Scene {
        base,
        tree,
        store,
        mount,
        epoch: 0,
    };
    let id = ui.base.control(ui.node("combo")).unwrap();
    let editor = ui.node("editor");
    let root = ui.root();
    assert!(
        ui.base.set_collection_items_by_key(
            &mut ui.tree,
            id,
            [7_u64, 8, 9]
                .into_iter()
                .map(|key| CollectionItem::new_typed(key, key.to_string()))
                .collect()
        )
    );
    ui.layout();
    let hit = ui.point("editor");
    ui.press(PointerId::Mouse, hit);
    ui.release(PointerId::Mouse, hit);
    ui.event(InputEvent::TextCommit("remote".into()));
    assert!(ui.base.focus_collection_item_by_key(
        &mut ui.tree,
        root,
        id,
        &7_u64.into(),
        SeatId::PRIMARY
    ));
    let active = |tree: &UiTree| tree.semantic_node(editor).unwrap().active_descendant;
    let first = active(&ui.tree).unwrap();
    assert!(
        ui.base
            .stage_collection_window(
                &ui.tree,
                &mut ui.mount,
                id,
                "rows",
                window(2, 1..2, 0..2)
            )
            .unwrap()
    );
    ui.base
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    ui.layout();
    assert_eq!(active(&ui.tree), Some(first));
    ui.event(InputEvent::ImePreedit {
        text: "未".into(),
        selection_utf16: None,
    });
    assert_eq!(ui.base.collection(id).unwrap().filter_query(), "remote");
    ui.key(KeyCode::Enter);
    assert_eq!(
        ui.base.state(id).unwrap().accepted_value(),
        &UiValue::List(vec![].into())
    );
    ui.key(KeyCode::Escape);
    assert!(active(&ui.tree).is_some());
    ui.key(KeyCode::Enter);
    assert_eq!(
        ui.base
            .state(id)
            .unwrap()
            .accepted_value()
            .as_list()
            .unwrap(),
        &[UiValue::U64(7)]
    );
    let create = ui.store.action_interner_mut().intern("create");
    assert!(
        !ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .into_actions()
            .any(|action| {
                matches!(action, fret_core::UiAction::Trigger { action, .. } if action == create)
            })
    );
}

#[test]
fn virtual_combobox_blocks_enter_until_pending_reveal_mounts() {
    let (base, tree, store, mount) = mount_virtual(
        r#"
    @fret(1)
    extern readonly rows: VirtualAdapter<u64>
    export component Main() {
        row(w: 320px, h: 240px) {
            combobox(key: "combo", default_value: null) {
                text_input(key: "editor", w: 160px, h: 28px) as export part input
                scroll_view(key: "popup", w: 160px, h: 96px) as export part content {
                    for item in @virtual(rows, extent: 40px, capacity: 2, overscan: 0) {
                        row(item_key: item, w: 120px, h: 32px) as export part option
                    }
                }
            }
        }
    }
    "#,
    );
    let mut ui = Scene {
        base,
        tree,
        store,
        mount,
        epoch: 0,
    };
    let id = ui.base.control(ui.node("combo")).unwrap();
    let root = ui.root();
    assert!(
        ui.base.set_collection_items_by_key(
            &mut ui.tree,
            id,
            [7_u64, 8, 9]
                .into_iter()
                .map(|key| CollectionItem::new_typed(key, key.to_string()))
                .collect()
        )
    );
    ui.layout();
    let hit = ui.point("editor");
    ui.press(PointerId::Mouse, hit);
    ui.release(PointerId::Mouse, hit);
    assert!(ui.base.focus_collection_item_by_key(
        &mut ui.tree,
        root,
        id,
        &9_u64.into(),
        SeatId::PRIMARY
    ));
    assert_eq!(
        ui.base
            .collection(id)
            .unwrap()
            .pending_focus_index(&ui.tree),
        Some(2)
    );
    // Enter must wait while key 9 is still offscreen and unmounted.
    ui.key(KeyCode::Enter);
    assert_eq!(ui.base.state(id).unwrap().accepted_value(), &UiValue::Null);
    assert!(
        ui.base
            .stage_collection_window(
                &ui.tree,
                &mut ui.mount,
                id,
                "rows",
                window(2, 2..3, 0..3)
            )
            .unwrap()
    );
    ui.base
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    ui.layout();
    assert_eq!(
        ui.base
            .collection(id)
            .unwrap()
            .pending_focus_index(&ui.tree),
        None
    );
    ui.key(KeyCode::Enter);
    assert_eq!(
        ui.base.state(id).unwrap().accepted_value(),
        &UiValue::U64(9)
    );
}

#[test]
fn carousel_controls_swipe_and_deadline_pause() {
    let mut ui = Scene::new(
        r#"
    @fret(1)
    component PreviewCarousel() wraps headless::Carousel {
        col(key: "carousel", w: 165px, loop: true, slides_per_page: 2, autoplay: 100) {
                row(key: "one", w: 150px, h: 50px, hit: .opaque) as export part slide
                row(key: "two", w: 150px, h: 50px) as export part slide
                row(key: "three", w: 150px, h: 50px) as export part slide
                row {
                    button(key: "previous", label: "Previous", w: 60px, h: 28px) as export part previous
                    button(key: "next", label: "Next", w: 60px, h: 28px) as export part next
                    button(key: "dot1", label: "First page", w: 18px, h: 28px) as export part dot
                    button(key: "dot2", label: "Second page", w: 18px, h: 28px) as export part dot
                }
        }
    }
    export component Main() {
        col(w: 320px, h: 240px) {
            PreviewCarousel()
        }
    }
    "#,
    );
    let visible = |ui: &Scene, key| ui.tree.state_attr(ui.node(key), "data-active") == Some("true");
    let root = ui.root();
    let carousel = ui.node("carousel");
    assert_eq!(
        ui.tree.state_attr(carousel, "aria-roledescription"),
        Some("carousel")
    );
    assert!(visible(&ui, "one") && visible(&ui, "two") && !visible(&ui, "three"));
    ui.at(0);
    assert_eq!(
        ui.wake(0),
        WakeDemand::OneShotDeadline {
            deadline_ns: 100_000_000
        }
    );
    ui.at(100);
    assert!(visible(&ui, "three") && visible(&ui, "dot2"));
    ui.hover(PointerId::Mouse, ui.point("three"));
    assert_eq!(ui.wake(100), WakeDemand::Parked);
    ui.at(300);
    assert!(visible(&ui, "three"));
    ui.hover(PointerId::Mouse, [290.0, 200.0]);
    ui.tree.set_reduced_motion(true);
    ui.at(500);
    assert_eq!(ui.wake(500), WakeDemand::Parked);
    assert!(visible(&ui, "three"));
    let next = ui.node("next");
    assert!(ui.tree.set_focus_in(root, next));
    ui.key(KeyCode::Home);
    assert!(visible(&ui, "one"));
    ui.key(KeyCode::End);
    assert!(visible(&ui, "three"));
    ui.key(KeyCode::Arrow(NavDirection::Right));
    assert!(visible(&ui, "one"));
    ui.layout();
    let start = ui.point("one");
    let end = [start[0] - 55.0, start[1]];
    ui.press(PointerId::Mouse, start);
    ui.hover(PointerId::Mouse, end);
    ui.release(PointerId::Mouse, end);
    assert!(visible(&ui, "three"));
}
