use std::{cell::Cell, sync::Arc};

use fret_core::{
    ChangeSource, EventKind, FocusMode, InputEvent, KeyCode, KeyStroke, NodeId, NodeKind,
    NodeStyle, PointerButton, PointerId, UiTree,
    layout::{LayoutPass, Length, ViewportMetrics},
    observe::{CoreFrameStats, UiObserver},
    semantics::{SemanticsActions, SemanticsFlags, SemanticsNode, SemanticsNumeric, SemanticsRole},
};
use fret_data::{DataStore, UiValue, parse_blueprint};
use fret_devtools::{
    DevTools, DevToolsAction, DevToolsParts, DevToolsSkin, DevToolsView, OverlayToggles,
};
use fret_render::DrawList;

const SKIN: &str = r#"
    @fret(1)

    template Panel {
        state view: String = "elements"
        state elements: Value = null
        state element_query: String = ""
        state cascade: Value = null
        state store_model: Value = null
        state store_query: String = ""
        state store_draft: String = ""
        state events: Value = null
        state perf: Value = null
        devtools_panel {
            box @part(elements) {
                host_slot &rows @part(element-rows) {
                    key: "rows"
                    scroll-axis: "vertical"
                    width: 180px
                    height: 64px
                }
                box &details @part(accessibility-details) {
                    key: "details"
                    text {
                        value: elements.accessibility.role ?? ""
                    }
                }
            }
            box @part(cascade)
            box @part(store)
            box @part(events)
            box @part(perf) {
                box @part(perf-plot)
            }
        }
    }
    template Row {
        state label: String = ""
        state depth: Int = 0
        state branch: Bool = false
        state expanded: Bool = false
        state selected: Bool = false
        devtools_element {
            height: 20px
            text @part(item) {
                value: label
            }
        }
    }
"#;

struct Scene {
    tree: UiTree,
    store: DataStore,
    tools: DevTools,
    root: NodeId,
    subject: NodeId,
    panel_parent: NodeId,
}

impl Scene {
    fn new() -> Self {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, Default::default());
        let subject = tree
            .spawn_child(
                root,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(100.0);
                    style.height = Length::Px(32.0);
                    style.flex_shrink = 0.0;
                }),
            )
            .unwrap();
        let panel_parent = tree
            .spawn_child(root, NodeKind::Box, Default::default())
            .unwrap();
        Self {
            tree,
            store: DataStore::new(),
            tools: DevTools::default(),
            root,
            subject,
            panel_parent,
        }
    }

    fn open(&mut self, source: &str) {
        self.open_skin(source, "Panel", "Row");
    }

    fn open_skin(&mut self, source: &str, panel: &str, row: &str) {
        let module = parse_blueprint(source)
            .unwrap()
            .compile(DevToolsParts::TAGS)
            .unwrap();
        let skin = DevToolsSkin::new(module, panel, row, 20.0, 4);
        self.tools
            .open(
                &mut self.tree,
                &mut self.store,
                self.root,
                self.panel_parent,
                &skin,
            )
            .unwrap();
        self.tools
            .select(&mut self.tree, &mut self.store, &mut [], Some(self.subject))
            .unwrap();
        self.sync();
    }

    fn sync(&mut self) {
        self.tools
            .sync(&mut self.tree, &mut self.store, &mut [])
            .unwrap();
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([480.0, 360.0])));
        self.tools
            .sync(&mut self.tree, &mut self.store, &mut [])
            .unwrap();
    }

    fn elements_path(&self) -> fret_core::PathId {
        self.store
            .inspect_paths(usize::MAX)
            .find(|(_, name, _)| name.ends_with(".elements"))
            .unwrap()
            .0
    }

    fn elements(&self) -> &UiValue {
        self.store.public_value(self.elements_path()).unwrap()
    }

    fn accessibility(&self) -> &UiValue {
        field(self.elements(), "accessibility")
    }

    fn input(&mut self, event: InputEvent) -> bool {
        self.tools
            .pick_input(&mut self.tree, &mut self.store, &mut [], self.root, &event)
            .unwrap()
    }
}

fn field<'a>(value: &'a UiValue, key: &str) -> &'a UiValue {
    &value.as_object().unwrap()[key]
}

#[test]
fn elements_details_track_live_semantics_and_redact_inherited_secrets() {
    let mut scene = Scene::new();
    scene
        .tree
        .set_control_focus_mode(scene.subject, Some(FocusMode::All));
    let set_semantics = |scene: &mut Scene, value| {
        scene
            .tree
            .node_mut(scene.subject)
            .unwrap()
            .set_semantics(Some(SemanticsNode::default().with(|semantics| {
                semantics.role = SemanticsRole::Slider;
                semantics.label = Some("Gain".into());
                semantics.description = Some("Signal level".into());
                semantics.actions = SemanticsActions::INCREMENT | SemanticsActions::SET_VALUE;
                semantics.value = Some("Sensitive text".into());
                semantics.numeric = Some(SemanticsNumeric {
                    value,
                    min: 0.0,
                    max: 10.0,
                    step: 0.5,
                });
            })))
            .unwrap();
    };
    set_semantics(&mut scene, 2.5);
    scene.open(SKIN);

    let details = scene.accessibility();
    assert_eq!(field(details, "role").as_str(), Some("Slider"));
    assert_eq!(field(details, "label").as_str(), Some("Gain"));
    assert_eq!(field(details, "description").as_str(), Some("Signal level"));
    assert_eq!(field(details, "value").as_str(), Some("Sensitive text"));
    assert!(
        field(details, "flags")
            .as_str()
            .unwrap()
            .contains("FOCUSABLE")
    );
    assert!(
        field(details, "actions")
            .as_str()
            .unwrap()
            .contains("INCREMENT")
    );
    let numeric = field(details, "numeric");
    for (key, expected) in [("value", 2.5), ("min", 0.0), ("max", 10.0), ("step", 0.5)] {
        assert_eq!(field(numeric, key), &UiValue::F64(expected));
    }

    set_semantics(&mut scene, 7.5);
    scene.sync();
    assert_eq!(
        field(field(scene.accessibility(), "numeric"), "value"),
        &UiValue::F64(7.5)
    );

    scene
        .tree
        .node_mut(scene.root)
        .unwrap()
        .set_semantics(Some(SemanticsNode::default().with(|semantics| {
            semantics.flags = SemanticsFlags::SECRET;
        })))
        .unwrap();
    scene.sync();
    let details = scene.accessibility();
    assert_eq!(field(details, "redacted"), &UiValue::Bool(true));
    for key in ["value", "numeric", "label", "description"] {
        assert_eq!(field(details, key), &UiValue::Null);
    }
    assert!(
        !field(details, "actions")
            .as_str()
            .unwrap()
            .contains("SET_VALUE")
    );
}

#[test]
fn accessibility_details_are_only_published_when_visible() {
    let mut scene = Scene::new();
    scene.open(SKIN);
    assert_ne!(scene.accessibility(), &UiValue::Null);
    let details = scene
        .tree
        .find_by_key(scene.tools.root().unwrap(), "details")
        .unwrap();
    scene.tree.set_control_hidden(details, true);
    scene.sync();
    assert_eq!(scene.accessibility(), &UiValue::Null);
    scene.tree.set_control_hidden(details, false);

    scene
        .tools
        .set_picking(&mut scene.tree, &mut scene.store, true)
        .unwrap();
    scene.sync();
    assert_eq!(scene.elements(), &UiValue::Null);
    scene
        .tools
        .set_picking(&mut scene.tree, &mut scene.store, false)
        .unwrap();

    scene
        .tools
        .set_view(&mut scene.tree, &mut scene.store, DevToolsView::Cascade)
        .unwrap();
    scene.sync();
    assert_eq!(scene.elements(), &UiValue::Null);
    scene
        .tools
        .set_view(&mut scene.tree, &mut scene.store, DevToolsView::Elements)
        .unwrap();
    scene.sync();
    assert_ne!(scene.accessibility(), &UiValue::Null);
}

#[test]
fn conditionally_mounted_disabled_details_rebind_and_project() {
    let skin = SKIN.replace(
        r#"box &details @part(accessibility-details) {
                    key: "details"
                    text {
                        value: elements.accessibility.role ?? ""
                    }
                }"#,
        r#"if (element_query == "box") {
                    box &details @part(accessibility-details) {
                        key: "details"
                        disabled: true
                    }
                }"#,
    );
    let mut scene = Scene::new();
    scene.open(&skin);
    let panel = scene.tools.root().unwrap();
    let query = scene
        .store
        .inspect_paths(usize::MAX)
        .find(|(_, name, _)| name.ends_with(".element_query"))
        .unwrap()
        .0;
    assert_eq!(scene.accessibility(), &UiValue::Null);
    let mut previous = None;
    for _ in 0..2 {
        assert!(scene.store.set(query, "box".into()));
        scene.sync();
        let details = scene.tree.find_by_key(panel, "details").unwrap();
        assert_ne!(Some(details), previous);
        assert!(!scene.tree.is_available(details));
        assert_eq!(field(scene.accessibility(), "role").as_str(), Some("Box"));
        assert!(scene.store.set(query, "".into()));
        scene.sync();
        assert!(scene.tree.kind(details).is_none());
        assert_eq!(scene.accessibility(), &UiValue::Null);
        previous = Some(details);
    }
}

#[test]
fn pick_pauses_diagnostics_until_the_panel_returns() {
    let mut scene = Scene::new();
    scene.open(SKIN);
    scene.tools.set_overlays(OverlayToggles {
        batches: true,
        ..Default::default()
    });
    scene.tree.observe_frame(&DrawList::new());
    assert_eq!(scene.tools.frame_samples(), 1);
    assert!(
        !scene
            .tools
            .overlay_descriptors(&scene.tree, &scene.store)
            .is_empty()
    );
    let prior_rows = scene.tools.elements().to_vec();
    scene
        .tools
        .set_picking(&mut scene.tree, &mut scene.store, true)
        .unwrap();
    assert_eq!(scene.elements(), &UiValue::Null);
    let added = scene
        .tree
        .spawn_child(scene.root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let touched = Cell::new(false);
    scene.tools.record_batches(std::iter::from_fn(|| {
        touched.set(true);
        None
    }));
    scene.sync();
    scene.tree.observe_frame(&DrawList::new());
    assert_eq!(scene.tools.frame_samples(), 1);
    assert_eq!(scene.tools.elements(), prior_rows);
    assert_eq!(scene.elements(), &UiValue::Null);
    assert!(scene.tools.last_invalidation(added).is_none());
    assert!(scene.tools.event_tap().is_none());
    assert!(scene.tools.perf_tap().is_none());
    assert!(!scene.tools.wants_batch_trace() && !touched.get());
    assert!(
        scene
            .tools
            .overlay_descriptors(&scene.tree, &scene.store)
            .is_empty()
    );

    scene
        .tools
        .set_picking(&mut scene.tree, &mut scene.store, false)
        .unwrap();
    scene.sync();
    scene.tree.observe_frame(&DrawList::new());
    assert_eq!(scene.tools.frame_samples(), 2);
    assert!(scene.tools.elements().iter().any(|row| row.node == added));
    assert_ne!(scene.accessibility(), &UiValue::Null);
    assert!(scene.tools.event_tap().is_some());
    assert!(scene.tools.perf_tap().is_some());
    assert!(scene.tools.wants_batch_trace());
    assert!(
        !scene
            .tools
            .overlay_descriptors(&scene.tree, &scene.store)
            .is_empty()
    );
}

#[test]
fn pick_does_not_intercept_cancelling_a_secondary_capture() {
    let mut scene = Scene::new();
    scene.open(SKIN);
    scene
        .tools
        .set_picking(&mut scene.tree, &mut scene.store, true)
        .unwrap();
    let id = PointerId::Mouse;
    let point = [1.0, 1.0];
    assert!(scene.input(InputEvent::PointerDown {
        id,
        button: PointerButton::Primary,
        point
    }));
    let secondary = InputEvent::PointerDown {
        id,
        button: PointerButton::Secondary,
        point,
    };
    assert!(!scene.input(secondary.clone()));
    let _ = scene
        .tree
        .dispatch(scene.root, secondary, Default::default());
    assert!(
        scene
            .tree
            .capture_pointer(fret_core::input::PointerCapture {
                id,
                target: scene.subject,
                button: PointerButton::Secondary,
                pointer_lock: false,
                cancel_on_escape: false,
            })
    );
    let cancel = InputEvent::PointerCancel { id };
    assert!(!scene.input(cancel.clone()));
    let _ = scene.tree.dispatch(scene.root, cancel, Default::default());
    assert!(scene.tree.pointer_capture(id).is_none());
    assert!(!scene.input(InputEvent::PointerUp {
        id,
        button: PointerButton::Primary,
        point
    }));
}

#[test]
fn host_skin_wires_pick_and_renders_accessibility_details() {
    assert_skin_wires_pick_and_renders_accessibility_details(
        include_str!("../../fret-host/src/session/devtools.fret"),
        "HostDevTools",
        "HostDevToolsRow",
        "pick",
        "accessibility_details",
    );
}

#[test]
fn studio_skin_wires_pick_and_renders_accessibility_details() {
    let component = include_str!("../../../registries/fret-ui-studio/components/devtools.fret");
    let studio = [
        include_str!("../../../registries/fret-ui-studio/themes/dark.fret"),
        component
            .trim_start()
            .strip_prefix("@fret(1)")
            .expect("the Studio DevTools skin must declare @fret(1)"),
    ]
    .join("\n");
    assert_skin_wires_pick_and_renders_accessibility_details(
        &studio,
        "DevTools",
        "DevToolsElement",
        "devtools_pick",
        "devtools_accessibility_details",
    );
}

fn assert_skin_wires_pick_and_renders_accessibility_details(
    source: &str,
    panel: &str,
    row: &str,
    pick: &str,
    details: &str,
) {
    let mut scene = Scene::new();
    scene.open_skin(source, panel, row);
    let root = scene.tools.root().unwrap();
    let pick = scene.tree.find_by_key(root, pick).unwrap();
    let details = scene.tree.find_by_key(root, details).unwrap();
    assert!(scene.tree.is_available(details));
    assert_eq!(field(scene.accessibility(), "role").as_str(), Some("Box"));

    let trigger_pick = |scene: &mut Scene| {
        assert!(
            scene
                .tree
                .trigger(pick, &EventKind::Click, ChangeSource::Mouse)
        );
        let [action] = scene
            .store
            .publish_frame(&mut scene.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        assert_eq!(
            scene
                .tools
                .handle_action(&mut scene.tree, &mut scene.store, &mut [], &action)
                .unwrap(),
            DevToolsAction::Handled
        );
        assert!(scene.tools.is_picking());
        assert!(!scene.tree.is_available(details));
    };
    trigger_pick(&mut scene);
    assert!(scene.input(InputEvent::KeyDown {
        stroke: KeyStroke {
            key: KeyCode::Escape,
            modifiers: Default::default(),
            physical_key: None
        },
        repeat: false,
    }));
    assert!(!scene.tools.is_picking());

    trigger_pick(&mut scene);
    scene.sync();
    let bounds = scene.tree.visual_bounds(scene.subject).unwrap();
    let point = [bounds.x + 1.0, bounds.y + 1.0];
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    assert!(scene.input(InputEvent::PointerDown { id, button, point }));
    assert!(scene.input(InputEvent::PointerUp { id, button, point }));
    assert_eq!(scene.tools.selected(), Some(scene.subject));
    assert!(!scene.tools.is_picking());
    scene.sync();
    let pane = scene.tools.parts().unwrap();
    assert!(scene.tree.bounds(pane.element_rows).unwrap().height > 0.0);
    assert!(scene.tree.bounds(details).unwrap().height > 0.0);
}

struct HostObserver;

impl UiObserver for HostObserver {
    fn on_frame(&self, _: CoreFrameStats) {}
}

#[test]
fn closed_devtools_restores_observer_and_stops_rows_projection_and_tracing() {
    let mut scene = Scene::new();
    let observer: Arc<dyn UiObserver> = Arc::new(HostObserver);
    scene.tree.set_observer(Some(observer.clone()));
    scene.open(SKIN);
    assert!(!Arc::ptr_eq(scene.tree.observer().unwrap(), &observer));
    scene.tree.observe_frame(&DrawList::new());
    assert_eq!(scene.tools.frame_samples(), 1);
    assert_ne!(scene.accessibility(), &UiValue::Null);
    assert!(scene.tools.resident_element_slots() > 0);
    scene.tools.set_overlays(OverlayToggles {
        batches: true,
        ..Default::default()
    });
    assert!(scene.tools.wants_batch_trace());

    scene
        .tools
        .set_picking(&mut scene.tree, &mut scene.store, true)
        .unwrap();
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    let point = [1.0, 1.0];
    assert!(scene.input(InputEvent::PointerDown { id, button, point }));
    let panel = scene.tools.root().unwrap();
    let elements = scene.elements_path();
    assert!(
        scene
            .tools
            .close(&mut scene.tree, &mut scene.store, &mut [])
            .unwrap()
    );

    let trace_touched = Cell::new(false);
    scene.tools.record_batches(std::iter::from_fn(|| {
        trace_touched.set(true);
        None
    }));
    scene.sync();
    scene.tree.observe_frame(&DrawList::new());
    assert!(Arc::ptr_eq(scene.tree.observer().unwrap(), &observer));
    assert_eq!(scene.tools.frame_samples(), 0);
    assert!(scene.tools.event_tap().is_none() && scene.tools.perf_tap().is_none());
    assert!(!scene.tools.wants_batch_trace() && !trace_touched.get());
    assert!(
        scene
            .tools
            .overlay_descriptors(&scene.tree, &scene.store)
            .is_empty()
    );
    assert!(scene.tree.kind(panel).is_none());
    assert!(scene.store.public_value(elements).is_none());
    assert!(scene.tools.elements().is_empty());
    assert_eq!(scene.tools.resident_element_slots(), 0);

    assert!(!scene.input(InputEvent::PointerUp {
        id,
        button: PointerButton::Secondary,
        point
    }));
    assert!(scene.input(InputEvent::PointerUp { id, button, point }));
    assert!(!scene.input(InputEvent::PointerUp { id, button, point }));
}
