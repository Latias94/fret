use std::{ops::Range, sync::Arc};

use fret_base::{BaseRuntime, CollectionItem, FrameClockSample, VIRTUAL_ROW_RESET, WakeDemand};
use fret_core::{
    InputEvent, NavDirection, NodeId, PointerId, SeatId, UiTree,
    input::{KeyCode, KeyStroke, PointerButton},
    layout::{LayoutPass, ViewportMetrics},
    semantics::{HasPopup, SemanticsFlags},
};
use fret_data::{
    DataStore, UiValue, ValueKey, parse_blueprint,
    patch::{
        CustomTagSpec, MountOptions, MountedBlueprint, VirtualAdapterError, VirtualAdapters,
        VirtualAxis, VirtualAxisSize, VirtualAxisWindow, VirtualKeyOracle, VirtualRevision,
        VirtualWindowItem, VirtualWindowSnapshot,
    },
    schema::{AdapterDescriptor, AdapterTopology},
};

#[derive(Debug)]
struct Keys(VirtualRevision);

impl VirtualKeyOracle for Keys {
    fn revision(&self) -> VirtualRevision {
        self.0
    }

    fn key_at(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        assert_eq!((revision, axis), (self.0, VirtualAxis::Row));
        Ok([7, 8, 9].get(index).copied().map(ValueKey::U64))
    }

    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        assert_eq!((revision, axis), (self.0, VirtualAxis::Row));
        Ok([7, 8, 9]
            .iter()
            .position(|&value| ValueKey::U64(value) == *key))
    }
}

fn window(revision: u64, visible: Range<usize>, payloads: Range<usize>) -> VirtualWindowSnapshot {
    let revision = VirtualRevision {
        generation: 1,
        revision,
    };
    VirtualWindowSnapshot::new(
        revision,
        Arc::new(Keys(revision)),
        VirtualAxisWindow {
            count: 3,
            visible,
            sticky: vec![],
            pinned: vec![],
            sizes: VirtualAxisSize::Fixed(40.0),
        },
        None,
        payloads.map(|row| VirtualWindowItem {
            row,
            column: None,
            value: UiValue::U64(row as u64 + 7),
            fields: vec![],
        }),
    )
    .unwrap()
}

fn viewport(topology: AdapterTopology, capacity: u32) -> AdapterDescriptor {
    AdapterDescriptor {
        id: "test.rows".into(),
        viewport: "root".into(),
        topology,
        dimensions: 1,
        capacity,
        row_type: Some("U64".into()),
        cell_type: None,
        writable_fields: Default::default(),
        reset: VIRTUAL_ROW_RESET.id.into(),
        lease: "test.rows.lease".into(),
    }
}

fn mount_virtual(
    source: &str,
    descriptor: fn() -> Vec<AdapterDescriptor>,
) -> (BaseRuntime, UiTree, DataStore, MountedBlueprint) {
    let mut tags = fret_base::CONTROL_TAGS.to_vec();
    tags.push(
        CustomTagSpec::new("test_viewport", &[])
            .with_adapters(descriptor)
            .with_projected_contract("test", 1),
    );
    let program = parse_blueprint(source).unwrap().compile(&tags).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut adapters = VirtualAdapters::default();
    adapters.insert("test.rows", window(1, 0..1, 0..1)).unwrap();
    let mut mount = program
        .mount_with_virtual_adapters(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
            adapters,
        )
        .unwrap();
    let mut runtime = BaseRuntime::default();
    runtime.attach(&mut tree, &mut store, &mount).unwrap();
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    (runtime, tree, store, mount)
}

fn layout(tree: &mut UiTree) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([320.0, 240.0])));
}

fn center(tree: &UiTree, node: NodeId) -> [f32; 2] {
    let rect = tree.visual_bounds(node).unwrap();
    [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
}

struct Scene {
    base: BaseRuntime,
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
    epoch: u64,
}

impl Scene {
    fn new(source: &str) -> Self {
        let mut base = BaseRuntime::default();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = base
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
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

fn key_down(key: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, Default::default()),
        repeat: false,
    }
}

#[test]
fn trigger_press_closes_tooltip_and_attached_popover_excludes_it() {
    let mut ui = Scene::new(
        r#"
        @fret(1)
        template Main {
            box { width: 320px; height: 240px
                base_button &anchor {
                    box @part(trigger) { key: "anchor"; width: 100px; height: 28px }
                }
                tooltip @attach-to(&anchor) {
                    delay-ms: 20
                    text @part(content) { key: "tip"; value: "Help" }
                }
                popover @attach-to(&anchor) {
                    box @part(content) { key: "panel"; width: 130px; height: 50px }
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
        template Main {
            box { width: 320px; height: 240px
                hover_card {
                    delay-ms: 25
                    box @part(trigger) { key: "trigger"; width: 100px; height: 28px }
                    box @part(content) { key: "card"; width: 100px; height: 48px }
                }
                dialog { default-open: false
                    box @part(content) { key: "modal"; width: 120px; height: 100px
                        button @part(close) { label: "Close" }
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
            template Main {
                col { width: 320px; height: 240px
                    menu_bar { flex-direction: "row"
                        menu @part(entry) { side: "bottom"; placement-gap: 12
                            box @part(trigger) { key: "first"; width: 90px; height: 26px }
                            col @part(content) { key: "first_panel"; width: 164px; height: 56px
                                menu_item @part(entry) { aria-label: "First item"; height: 26px }
                            }
                        }
                        menu @part(entry) {
                            box @part(trigger) { key: "second"; width: 90px; height: 26px }
                            col @part(content) { key: "second_panel"; width: 164px; height: 56px
                                menu_item @part(entry) { aria-label: "Second item"; height: 26px }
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
        action create(String) = "create"
        template Main {
            col {
                box &host @portal-host(space: local, clip: panel, modal: local) { width: 250px; height: 180px }
                box @portal(to: &host) {
                    combobox { key: "combo"; multiple: true; local-filter: false
                        on create(value) => emit create(value)
                        text_input @part(input) { key: "editor"; width: 140px; height: 26px }
                        test_viewport @part(content) @virtual(adapter: "test.rows") { width: 140px; height: 60px
                            for row @virtual(adapter: "test.rows", capacity: 2) {
                                box @part(option) { item-key: row; width: 120px; height: 32px }
                            }
                        }
                    }
                }
            }
        }
    "#,
        || vec![viewport(AdapterTopology::Fixed, 2)],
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
                "test.rows",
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
        template Main {
            box { width: 320px; height: 240px
                combobox { key: "combo"; default-value: null;
                    text_input @part(input) { key: "editor"; width: 160px; height: 28px }
                    test_viewport @part(content) @virtual(adapter: "test.rows") { key: "popup"; width: 160px; height: 96px
                        for row @virtual(adapter: "test.rows", capacity: 2) {
                            box @part(option) { item-key: row; width: 120px; height: 32px }
                        }
                    }
                }
            }
        }
    "#,
        || vec![viewport(AdapterTopology::Fixed, 2)],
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
                "test.rows",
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
        template Main {
            col { width: 320px; height: 240px
                carousel { key: "carousel"; width: 165px; loop: true; slides-per-page: 2; autoplay: 100
                    box @part(slide) { key: "one"; width: 150px; height: 50px }
                    box @part(slide) { key: "two"; width: 150px; height: 50px }
                    box @part(slide) { key: "three"; width: 150px; height: 50px }
                    row {
                        button @part(previous) { key: "previous"; label: "Previous"; width: 60px; height: 28px }
                        button @part(next) { key: "next"; label: "Next"; width: 60px; height: 28px }
                        button @part(dot) { key: "dot1"; label: "First page"; width: 18px; height: 28px }
                        button @part(dot) { key: "dot2"; label: "Second page"; width: 18px; height: 28px }
                    }
                }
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
