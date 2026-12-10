use std::{
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use fret_base::BaseRuntime;
use fret_canvas::Painter2D;
use fret_core::{
    ChangeSource, CueId, CueTrigger, EditMode, EditPhase, EventKind, HapticKind, InputEvent,
    InputResponse, KeyCode, KeyStroke, Modifiers, NodeId, NodeKind, PathId, PseudoState, SeatId,
    TransactionId, UiAction, UiCue, UiTree,
    layout::{AxisSizing, LayoutPass, Length, ViewportMetrics},
    observe::{CoreFrameStats, UiObserver},
    semantics::SemanticsFlags,
};
use fret_data::{
    ColorScheme, DataStore, PathPrivacy, SurfaceEnvironment, UiValue,
    expr::CompiledExpr,
    parse_blueprint,
    patch::{EnvironmentScope, MountOptions, MountedBlueprint, mount_blueprint},
    store::InspectedValue,
};
use fret_devtools::{
    ActionKind, BatchTrace, DevTools, DevToolsAction, DevToolsError, DevToolsParts, DevToolsSkin,
    DevToolsView, EventFilter, EventTrace, FrameTiming, OverlayKind, OverlayToggles, RouteKind,
    RouteTrace, StageTiming, TimingStage, actions,
};
use fret_render::{BatchBreakReason, Color, DrawList, Rect};

use super::common::field as get;

const SKIN: &str = include_str!("../fixtures/observatory.fret");
const SUBJECT: &str = r#"
    @fret(1)

    tokens SubjectTokens { measure: Length = 58dp }
    skin Sample {
        w: $SubjectTokens.measure
        when .hover { bg: #ff0000 }
        when .disabled { opacity: 0.8 }
    }

    extern count: Int = "host.count"
    extern readonly active_opacity: Number = "host.active_opacity"

    export component Subject() {
        col {
            col &specimens(w: 100dp, h: 80dp, overflow: .clip) {
                button &leaf(h: 20dp, margin: 2dp, pad: 2dp, hit: .opaque, skin: Sample) {
                    when .focus_visible { bg: #0000ff }
                    when .active { opacity: active_opacity }
                    text &readout(f"{count * 2}")
                }
            }
            host_slot &tools(key: "tools", w: 260dp, h: 280dp)
        }
    }
"#;

fn skin(source: &str) -> DevToolsSkin {
    let module = parse_blueprint(source)
        .unwrap()
        .compile(DevToolsParts::TAGS)
        .unwrap();
    DevToolsSkin::new(module, "Observatory", "HierarchyRow", 20.0, 4)
}

fn viewport() -> ViewportMetrics {
    ViewportMetrics::new([360.0, 480.0])
}

struct Scene {
    tree: UiTree,
    store: DataStore,
    subject: MountedBlueprint,
    leaf: NodeId,
    tools: DevTools,
}

impl Scene {
    fn new() -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let count = store.path("host.count");
        let credential = store.path("host.credential");
        assert!(store.set(count, 7.into()));
        assert!(store.set(credential, "private-credential".into()));
        let alias = store.path("host.count_alias");
        let mirror = store.path("host.mirrored");
        let opacity = store.path("host.active_opacity");
        assert!(store.set(opacity, 0.6.into()));
        store
            .replace_computed([
                (alias, Some(CompiledExpr::Direct(count))),
                (mirror, Some(CompiledExpr::Direct(credential))),
            ])
            .unwrap();
        let subject = mount_blueprint(
            &mut tree,
            &mut store,
            parse_blueprint(SUBJECT).unwrap(),
            "Subject",
            None,
        )
        .unwrap();
        let leaf = subject.named_node("leaf").unwrap();
        let tools = DevTools::new(NonZeroUsize::new(5).unwrap(), NonZeroUsize::new(2).unwrap());
        Self {
            tree,
            store,
            subject,
            leaf,
            tools,
        }
    }

    fn open(&mut self) {
        let parent = self.subject.host_slot("tools").unwrap();
        self.tools
            .open(
                &mut self.tree,
                &mut self.store,
                self.subject.root(),
                parent,
                &skin(SKIN),
            )
            .unwrap();
        self.sync();
    }

    fn sync(&mut self) {
        self.subject.flush(&mut self.tree, &mut self.store).unwrap();
        self.tools
            .sync(&mut self.tree, &mut self.store, &mut [&mut self.subject])
            .unwrap();
        self.tree.layout(LayoutPass::new(viewport()));
        self.tools
            .sync(&mut self.tree, &mut self.store, &mut [&mut self.subject])
            .unwrap();
    }

    fn close(&mut self) -> bool {
        self.tools
            .close(&mut self.tree, &mut self.store, &mut [&mut self.subject])
            .unwrap()
    }

    fn control(&self, key: &str) -> NodeId {
        self.tools.panel_node(key).unwrap()
    }

    fn click(&mut self, key: &str) {
        let node = self.control(key);
        assert!(
            self.tree
                .trigger(node, &EventKind::Click, ChangeSource::Mouse)
        );
        let [action] = self
            .store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        self.route(&action);
        if self.tools.is_open() {
            self.sync();
        }
    }

    fn route(&mut self, action: &UiAction) {
        assert_eq!(
            self.tools
                .handle_action(
                    &mut self.tree,
                    &mut self.store,
                    &mut [&mut self.subject],
                    action
                )
                .unwrap(),
            DevToolsAction::Handled
        );
    }

    fn action(&mut self, name: &str, payload: impl Into<UiValue>) {
        let action = UiAction::Trigger {
            source: self.tools.parts().unwrap().panel,
            action: self.store.action_interner_mut().intern(name),
            payload: Some(payload.into()),
            surface: self.tree.surface_origin(self.subject.root()),
            source_kind: ChangeSource::Programmatic,
            seat: SeatId::PRIMARY,
            tx: TransactionId(1),
            point: None,
            command_context: None,
        };
        self.route(&action);
        self.sync();
    }

    fn path(&self, name: &str) -> PathId {
        self.tools.panel_state_path(name).unwrap()
    }

    fn model(&self, name: &str) -> &UiValue {
        self.store.public_value(self.path(name)).unwrap()
    }
}

#[test]
fn routing_trace_runs_only_in_the_open_events_view() {
    use fret_core::{Modifiers, PointerId, input::PointerPhase};

    let mut scene = Scene::new();
    let surface = scene.subject.root();
    let dispatch = |scene: &mut Scene| {
        let input = PointerPhase::Wheel([0.0, 4.0], Modifiers::default())
            .at(PointerId::Mouse, [10.0, 10.0]);
        let _ = scene.tree.dispatch(surface, input, Default::default());
    };
    dispatch(&mut scene);
    assert!(!scene.tree.is_routing_trace_enabled(surface));
    scene.open();
    dispatch(&mut scene);
    assert!(!scene.tree.is_routing_trace_enabled(surface));

    scene.click("show_events");
    dispatch(&mut scene);
    assert!(scene.tree.is_routing_trace_enabled(surface));
    assert!(scene.tree.routing_trace().is_none());
    scene.sync();
    let trace = get(scene.model("events"), "input_trace").as_list().unwrap();
    let [record] = trace else {
        panic!("expected one input trace row");
    };
    assert_eq!(get(record, "event").as_str(), Some("Wheel"));
    assert!(get(record, "hit_path").as_list().is_some());
    assert!(get(record, "explanation").as_str().is_some());
    scene.click("pause");
    dispatch(&mut scene);
    assert!(!scene.tree.is_routing_trace_enabled(surface));
    scene.click("pause");
    scene.action(actions::PICK, UiValue::Null);
    assert!(!scene.tree.is_routing_trace_enabled(surface));
    scene.action(actions::PICK, UiValue::Null);
    assert!(scene.tree.is_routing_trace_enabled(surface));
    scene.click("show_perf");
    dispatch(&mut scene);
    assert!(!scene.tree.is_routing_trace_enabled(surface));

    scene.click("show_events");
    dispatch(&mut scene);
    assert!(scene.close());
    dispatch(&mut scene);
    assert!(!scene.tree.is_routing_trace_enabled(surface));
}

#[test]
fn ancestor_hiding_public_pause_and_drop_stop_routing_before_the_next_sync() {
    use fret_core::{Modifiers, PointerId, input::PointerPhase};

    let mut scene = Scene::new();
    scene.open();
    scene.click("show_events");
    let surface = scene.subject.root();
    let ancestor = scene.subject.host_slot("tools").unwrap();
    let wheel =
        PointerPhase::Wheel([0.0, 4.0], Modifiers::default()).at(PointerId::Mouse, [10.0, 10.0]);
    let _ = scene
        .tree
        .dispatch(surface, wheel.clone(), Default::default());
    scene.sync();
    assert_eq!(scene.tools.input_diagnostics(&scene.tree).count(), 1);

    scene.tree.set_control_hidden(ancestor, true);
    assert!(!scene.tree.is_routing_trace_enabled(surface));
    let _ = scene
        .tree
        .dispatch(surface, wheel.clone(), Default::default());
    scene.sync();
    assert!(!scene.tree.is_routing_trace_enabled(surface));
    scene.tree.set_control_hidden(ancestor, false);
    scene.sync();
    assert_eq!(scene.tools.input_diagnostics(&scene.tree).count(), 1);

    scene.tools.event_tap().unwrap().set_paused(true);
    assert!(!scene.tree.is_routing_trace_enabled(surface));
    let _ = scene
        .tree
        .dispatch(surface, wheel.clone(), Default::default());
    scene.tools.event_tap().unwrap().set_paused(false);
    scene.sync();
    assert_eq!(scene.tools.input_diagnostics(&scene.tree).count(), 1);
    assert!(scene.tree.is_routing_trace_enabled(surface));

    drop(scene.tools);
    assert!(!scene.tree.is_routing_trace_enabled(surface));
    let _ = scene.tree.dispatch(surface, wheel, Default::default());
    assert!(scene.tree.take_routing_trace().is_none());
}

#[test]
fn two_panels_and_the_host_drain_independent_traces_from_one_tree() {
    use fret_core::{Modifiers, PointerId, input::PointerPhase};

    let mut scene = Scene::new();
    scene.open();
    scene.click("show_events");
    let first = scene.subject.root();
    let mut other_subject = mount_blueprint(
        &mut scene.tree,
        &mut scene.store,
        parse_blueprint(SUBJECT).unwrap(),
        "Subject",
        None,
    )
    .unwrap();
    let second = other_subject.root();
    let mut other = DevTools::default();
    other
        .open(
            &mut scene.tree,
            &mut scene.store,
            second,
            other_subject.host_slot("tools").unwrap(),
            &skin(SKIN),
        )
        .unwrap();
    let tab = other.panel_node("show_events").unwrap();
    assert!(
        scene
            .tree
            .trigger(tab, &EventKind::Click, ChangeSource::Mouse)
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
        other
            .handle_action(
                &mut scene.tree,
                &mut scene.store,
                &mut [&mut other_subject],
                &action
            )
            .unwrap(),
        DevToolsAction::Handled
    );
    scene.tree.enable_routing_trace(true);
    let wheel =
        PointerPhase::Wheel([0.0, 4.0], Modifiers::default()).at(PointerId::Mouse, [10.0, 10.0]);
    let _ = scene
        .tree
        .dispatch(first, wheel.clone(), Default::default());
    let _ = scene
        .tree
        .dispatch(second, wheel.clone(), Default::default());
    scene.sync();
    assert_eq!(
        scene
            .tools
            .input_diagnostics(&scene.tree)
            .map(|diagnostic| diagnostic.route.surface)
            .collect::<Vec<_>>(),
        [first]
    );
    assert!(scene.close());
    other
        .sync(&mut scene.tree, &mut scene.store, &mut [&mut other_subject])
        .unwrap();
    assert_eq!(
        other
            .input_diagnostics(&scene.tree)
            .map(|diagnostic| diagnostic.route.surface)
            .collect::<Vec<_>>(),
        [second]
    );
    let host = scene.tree.take_routing_trace().unwrap();
    assert_eq!(
        host.entries()
            .iter()
            .map(|route| route.surface)
            .collect::<Vec<_>>(),
        [first, second]
    );

    scene.tree.enable_routing_trace(false);
    assert!(!scene.tree.is_routing_trace_enabled(first));
    assert!(scene.tree.is_routing_trace_enabled(second));
    let _ = scene.tree.dispatch(second, wheel, Default::default());
    other
        .sync(&mut scene.tree, &mut scene.store, &mut [&mut other_subject])
        .unwrap();
    assert_eq!(other.input_diagnostics(&scene.tree).count(), 2);
    assert!(
        other
            .close(&mut scene.tree, &mut scene.store, &mut [&mut other_subject])
            .unwrap()
    );
    assert!(scene.tree.observer().is_none());
}

#[test]
fn independent_skin_mounts_replaces_and_switches_all_five_views() {
    let mut scene = Scene::new();
    scene.open();
    let parts = scene.tools.parts().unwrap();
    assert!(
        scene
            .tools
            .elements()
            .iter()
            .any(|row| row.node == scene.leaf)
    );
    assert!(scene.tools.element_row_root(scene.leaf).is_some());
    let select = scene.tools.element_row_node(scene.leaf, "inspect").unwrap();
    assert!(
        scene
            .tree
            .trigger(select, &EventKind::Click, ChangeSource::Mouse)
    );
    let [action] = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    scene.route(&action);
    assert_eq!(scene.tools.selected(), Some(scene.leaf));

    for (button, view, model) in [
        ("show_style", DevToolsView::Style, "style"),
        ("show_store", DevToolsView::Store, "store_model"),
        ("show_events", DevToolsView::Events, "events"),
        ("show_perf", DevToolsView::Perf, "perf"),
        ("show_elements", DevToolsView::Elements, "elements"),
    ] {
        scene.click(button);
        assert_eq!(scene.tools.view(), Some(view));
        assert!(
            scene.model(model).as_object().is_some(),
            "{view:?}: {:?}",
            scene.model(model)
        );
        for pane in DevToolsView::ALL {
            assert_eq!(
                scene
                    .tree
                    .semantic_flags(parts.pane(pane))
                    .contains(SemanticsFlags::HIDDEN),
                pane != view
            );
        }
    }
    let original = scene.tools.root().unwrap();
    let replacement = skin(&SKIN.replace("\"Observatory\"", "\"Survey\""));
    scene
        .tools
        .replace_skin(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut scene.subject],
            &replacement,
        )
        .unwrap();
    scene.sync();
    assert!(scene.tree.kind(original).is_none());
    assert_eq!(
        scene
            .tree
            .text_content(scene.control("heading"))
            .unwrap()
            .as_str(),
        "Survey"
    );
    assert_eq!(scene.tools.selected(), Some(scene.leaf));
    assert!(scene.close());
}

#[test]
fn hard_reset_action_targets_the_selected_mount_and_cancels_preedit() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let root = tree.spawn(NodeKind::Box, Default::default());
    let host = store.path("document_id");
    assert!(store.set(host, 48_i64.into()));
    let module = parse_blueprint(
        r#"
        @fret(1)

        extern document_id: Int = "document_id"
        state page: Int = 1
        export component Document() {
            state note: String = "default"
            text_input &note(value <=> note using .blur, w: 120dp, h: 24dp)
        }
        "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut mount = || {
        let mount = module
            .mount(
                &mut tree,
                &mut store,
                "Document",
                MountOptions {
                    track_changes: true,
                    environment: EnvironmentScope::Shared(root),
                    ..Default::default()
                },
            )
            .unwrap();
        tree.append_child(root, mount.root()).unwrap();
        let _ = mount.take_delta(&mut store);
        mount
    };
    let (mut target, mut sibling) = (mount(), mount());
    for (mount, page, note) in [(&target, 3_i64, "target"), (&sibling, 4_i64, "sibling")] {
        assert!(store.set(mount.state_path(None, "page").unwrap(), page.into()));
        assert!(store.set(mount.state_path(None, "note").unwrap(), note.into()));
    }
    target.flush(&mut tree, &mut store).unwrap();
    sibling.flush(&mut tree, &mut store).unwrap();
    let _ = target.take_delta(&mut store);
    let _ = sibling.take_delta(&mut store);
    let target_page = target.state_path(None, "page").unwrap();
    let sibling_page = sibling.state_path(None, "page").unwrap();
    let field = target.named_node("note").unwrap();

    let mut tools = DevTools::default();
    tools
        .open(&mut tree, &mut store, root, root, &skin(SKIN))
        .unwrap();
    let reset = tools.panel_node("reset_state").unwrap();
    tools
        .sync(&mut tree, &mut store, &mut [&mut target, &mut sibling])
        .unwrap();
    assert!(
        tree.semantic_flags(reset)
            .contains(SemanticsFlags::DISABLED)
    );
    tools
        .select(
            &mut tree,
            &mut store,
            &mut [&mut target, &mut sibling],
            Some(field),
        )
        .unwrap();
    tools
        .sync(&mut tree, &mut store, &mut [&mut target, &mut sibling])
        .unwrap();
    assert!(
        !tree
            .semantic_flags(reset)
            .contains(SemanticsFlags::DISABLED)
    );

    tree.layout(LayoutPass::new(viewport()));
    tree.set_focus(Some(field));
    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "草稿".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    assert!(tree.marked_range_utf16(field).is_some());
    assert!(tree.trigger(reset, &EventKind::Click, ChangeSource::Mouse));
    let [action] = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert_eq!(
        tools
            .handle_action(
                &mut tree,
                &mut store,
                &mut [&mut sibling, &mut target],
                &action
            )
            .unwrap(),
        DevToolsAction::HardResetState {
            mount: target.root()
        }
    );
    assert!(tree.marked_range_utf16(field).is_some());

    tools
        .hard_reset_state(
            &mut tree,
            &mut store,
            &mut BaseRuntime::default(),
            &mut target,
        )
        .unwrap();
    assert!(tree.marked_range_utf16(field).is_none());
    assert_eq!(tree.text_edit(field).unwrap().draft(), "default");
    assert_eq!(
        store
            .get(target.state_path(None, "note").unwrap())
            .and_then(UiValue::as_str),
        Some("default")
    );
    assert_eq!(
        store
            .get(sibling.state_path(None, "note").unwrap())
            .and_then(UiValue::as_str),
        Some("sibling")
    );
    assert_eq!(store.get(target_page).and_then(UiValue::as_i64), Some(1));
    assert_eq!(store.get(sibling_page).and_then(UiValue::as_i64), Some(4));
    assert_eq!(store.get(host).and_then(UiValue::as_i64), Some(48));
    assert!(
        target
            .take_delta(&mut store)
            .sessions_reset
            .contains(&field)
    );
    assert!(sibling.take_delta(&mut store).sessions_reset.is_empty());
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
}

#[derive(Default)]
struct HostObserver(AtomicUsize);

impl UiObserver for HostObserver {
    fn on_frame(&self, _: CoreFrameStats) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn observer_and_host_taps_live_only_for_an_open_session() {
    let mut scene = Scene::new();
    let draw = DrawList::new();
    scene.tree.observe_frame(&draw);
    assert!(scene.tree.observer().is_none());
    assert!(scene.tools.event_tap().is_none() && scene.tools.perf_tap().is_none());
    assert_eq!(scene.tools.frame_samples(), 0);

    let host = Arc::<HostObserver>::default();
    let installed: Arc<dyn UiObserver> = host.clone();
    scene.tree.set_observer(Some(installed.clone()));
    scene.open();
    scene.tree.observe_frame(&draw);
    assert_eq!(scene.tools.frame_samples(), 1);
    assert!(scene.tools.frame_counters().unwrap().live_nodes > 0);
    assert_eq!(host.0.load(Ordering::Relaxed), 1);

    let mut foreign = UiTree::new();
    assert!(matches!(
        scene.tools.close(&mut foreign, &mut scene.store, &mut []),
        Err(DevToolsError::ForeignOwner)
    ));
    scene.tree.observe_frame(&draw);
    assert_eq!(scene.tools.frame_samples(), 2);
    assert!(scene.tools.event_tap().is_some() && scene.tools.perf_tap().is_some());
    assert!(foreign.observer().is_none());

    assert!(scene.close());
    assert!(!scene.close());
    assert!(Arc::ptr_eq(scene.tree.observer().unwrap(), &installed));
    scene.tree.observe_frame(&draw);
    assert_eq!(scene.tools.frame_samples(), 0);
    assert_eq!(host.0.load(Ordering::Relaxed), 3);
    assert!(scene.tools.event_tap().is_none() && scene.tools.perf_tap().is_none());

    scene.open();
    drop(scene.tools);
    scene.tree.observe_frame(&draw);
    assert_eq!(host.0.load(Ordering::Relaxed), 4);
}

#[test]
fn retired_subject_drops_selection_preview_collapse_and_history() {
    let mut scene = Scene::new();
    scene.open();
    let leaf = scene.leaf;
    let branch = scene.tools.element_row_node(leaf, "fold").unwrap();
    assert!(
        scene
            .tree
            .trigger(branch, &EventKind::Click, ChangeSource::Mouse)
    );
    let [toggle] = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    scene.route(&toggle);
    scene.sync();
    assert!(
        scene
            .tools
            .elements()
            .iter()
            .any(|row| row.node == leaf && !row.expanded)
    );
    scene
        .tools
        .select(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut scene.subject],
            Some(leaf),
        )
        .unwrap();
    let background = scene.tree.style(leaf).unwrap().background;
    scene.click("force_hover");
    assert_ne!(scene.tree.style(leaf).unwrap().background, background);
    assert!(scene.tools.last_invalidation(leaf).is_some());

    let inspector = scene.tools.element_row_node(leaf, "inspect").unwrap();
    assert!(
        scene
            .tree
            .trigger(inspector, &EventKind::Click, ChangeSource::Mouse)
    );
    let [select] = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let select = scene
        .tools
        .guard_element_action(&scene.tree, &scene.store, select)
        .unwrap();
    scene.tools.set_overlays(OverlayToggles {
        dirty: true,
        ..Default::default()
    });
    scene.tree.mark_dirty(leaf, fret_core::DirtyFlags::LAYOUT);
    let _ = scene.tree.retire_occupant(leaf);
    assert!(scene.tools.layout_blame(&scene.tree).is_none());
    scene
        .tools
        .handle_guarded_element_action(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut scene.subject],
            select,
        )
        .unwrap();
    scene.tree.flush_observer_invalidations();
    assert_eq!(scene.tools.selected(), None);
    assert!(
        scene
            .tools
            .last_invalidation(leaf)
            .is_none_or(|record| record.occupant.is_live_in(&scene.tree))
    );
    assert!(scene.tools.overlay_descriptors(&scene.tree, &scene.store).iter().all(|overlay| {
        overlay.node != Some(leaf) || !matches!(overlay.kind, OverlayKind::Dirty { flags, .. } if flags.contains(fret_core::DirtyFlags::LAYOUT))
    }));
    scene.sync();
    assert_eq!(scene.tree.style(leaf).unwrap().background, background);
    assert!(
        scene
            .tools
            .elements()
            .iter()
            .any(|row| row.node == leaf && row.expanded && !row.selected)
    );

    scene.tree.mark_dirty(leaf, fret_core::DirtyFlags::LAYOUT);
    scene.tree.flush_observer_invalidations();
    assert!(scene.tools.last_invalidation(leaf).is_some());
    assert!(scene.tree.remove_subtree(leaf));
    scene.tree.flush_observer_invalidations();
    assert!(scene.tools.last_invalidation(leaf).is_none());
}

#[test]
fn recycled_element_row_rejects_deferred_actions_for_live_old_subjects() {
    let mut scene = Scene::new();
    scene.open();
    let leaf = scene.leaf;
    let row = scene.tools.element_row_root(leaf).unwrap();
    let source = scene.tools.element_row_node(leaf, "inspect").unwrap();
    let before = scene.tree.occupant_id(row).unwrap();
    assert!(
        scene
            .tree
            .trigger(source, &EventKind::Click, ChangeSource::Mouse)
    );
    let action = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .next()
        .unwrap();
    let guarded = scene
        .tools
        .guard_element_action(&scene.tree, &scene.store, action)
        .unwrap();

    let surface = scene.subject.root();
    let replacements: Vec<_> = (0..3)
        .map(|index| {
            let node = scene
                .tree
                .spawn_child(surface, NodeKind::Box, Default::default())
                .unwrap();
            scene
                .tree
                .node_mut(node)
                .unwrap()
                .set_key(format!("replacement-{index}"))
                .unwrap();
            node
        })
        .collect();
    assert!(
        scene
            .store
            .set(scene.path("element_query"), "replacement".into())
    );
    scene.sync();
    assert!(
        replacements
            .into_iter()
            .any(|node| scene.tools.element_row_root(node) == Some(row))
    );
    assert_eq!(scene.tools.resident_element_slots(), 4);
    assert!(scene.tree.kind(leaf).is_some());
    assert!(!before.is_live_in(&scene.tree));
    scene
        .tools
        .handle_guarded_element_action(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut scene.subject],
            guarded,
        )
        .unwrap();
    assert_eq!(scene.tools.selected(), None);
}

#[test]
fn style_reports_provenance_and_temporary_pseudo_preview() {
    let mut scene = Scene::new();
    scene.open();
    scene
        .tools
        .select(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut scene.subject],
            Some(scene.leaf),
        )
        .unwrap();
    let original_background = scene.tree.style(scene.leaf).unwrap().background;
    scene.click("force_hover");
    assert_eq!(
        scene.tree.style(scene.leaf).unwrap().background,
        Color::from_srgb8(255, 0, 0, 255)
    );
    scene
        .tools
        .force_pseudo(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut scene.subject],
            PseudoState::HOVERED
                | PseudoState::FOCUS_VISIBLE
                | PseudoState::ACTIVE
                | PseudoState::DISABLED,
        )
        .unwrap();
    let style = scene.tree.style(scene.leaf).unwrap();
    assert_eq!(style.background, Color::from_srgb8(0, 0, 255, 255));
    assert_eq!(style.opacity, 0.6);
    assert!(scene.tree.pseudo_state(scene.leaf).is_empty());

    scene.click("show_style");
    let trace = scene.model("style");
    assert_eq!(get(trace, "available"), &true.into());
    let properties = get(trace, "properties").as_list().unwrap();
    let property = |name| {
        properties
            .iter()
            .find(|row| get(row, "property").as_str() == Some(name))
            .unwrap()
    };
    assert_eq!(get(property("w"), "origin"), &"skin".into());
    assert_eq!(get(property("h"), "origin"), &"inline".into());
    assert_eq!(
        get(property("bg"), "value").as_color(),
        Some(Color::from_srgb8(0, 0, 255, 255))
    );
    let [dependency] = get(property("opacity"), "dependencies").as_list().unwrap() else {
        panic!("expected the active opacity binding's dependency");
    };
    assert_eq!(
        get(dependency, "name").as_str(),
        Some("host.active_opacity")
    );

    assert!(matches!(
        scene
            .tools
            .close(&mut scene.tree, &mut scene.store, &mut []),
        Err(DevToolsError::MissingSubjectMount)
    ));
    assert!(scene.tools.event_tap().is_some());
    assert!(scene.close());
    let style = scene.tree.style(scene.leaf).unwrap();
    assert_eq!(style.opacity, 1.0);
    assert_eq!(style.h, Some(AxisSizing::Fixed(Length::Px(20.0))));
    assert_eq!(style.background, original_background);
    assert!(scene.tree.observer().is_none());
}

#[test]
fn replacing_a_computed_expression_revokes_its_old_value_in_store_and_dag() {
    let mut scene = Scene::new();
    let credential = scene.store.find_path("host.credential").unwrap();
    let alias = scene.store.path("alias");
    let downstream = scene.store.path("downstream");
    scene
        .store
        .replace_computed([
            (alias, Some(CompiledExpr::Direct(credential))),
            (downstream, Some(CompiledExpr::Direct(alias))),
        ])
        .unwrap();
    scene.open();
    scene.click("show_store");
    scene.action(actions::SELECT_PATH, alias.0);
    let old = UiValue::from("private-credential");
    assert_eq!(
        get(get(scene.model("store_model"), "selected"), "value"),
        &old
    );
    scene
        .store
        .replace_computed([(alias, Some(CompiledExpr::literal(UiValue::F64(f64::NAN))))])
        .unwrap();
    assert!(scene.store.set_privacy(credential, PathPrivacy::Secret));
    for path in [alias, downstream] {
        assert_ne!(
            scene.store.inspect_path(path).unwrap().value,
            InspectedValue::Public(&old)
        );
    }
    scene.sync();
    assert_eq!(
        get(get(scene.model("store_model"), "selected"), "value"),
        &UiValue::Null
    );
    for path in [alias, downstream] {
        assert_ne!(
            scene.store.inspect_path(path).unwrap().value,
            InspectedValue::Public(&old)
        );
        scene.action(actions::SELECT_PATH, path.0);
        assert_eq!(
            get(get(scene.model("store_model"), "selected"), "value"),
            &UiValue::Null
        );
    }
}

#[test]
fn pick_pause_keeps_an_open_draft_out_of_snapshots_after_privacy_changes() {
    let mut scene = Scene::new();
    let credential = scene.store.find_path("host.credential").unwrap();
    scene.open();
    scene.click("show_store");
    scene.action(actions::SELECT_PATH, credential.0);
    let draft = scene.path("store_draft");
    let editor = scene.control("draft");
    let text = "private-credential";
    assert_eq!(scene.store.public_value(draft), Some(&text.into()));
    assert!(format!("{:?}", scene.store.snapshot()).contains(text));

    scene
        .tools
        .set_picking(&mut scene.tree, &mut scene.store, true)
        .unwrap();
    assert!(scene.store.set_privacy(credential, PathPrivacy::Secret));
    assert!(!format!("{:?}", scene.store.snapshot()).contains(text));
    scene.sync();
    assert!(scene.tools.is_picking());
    assert_eq!(scene.store.public_value(draft), Some(&"".into()));
    assert!(
        scene
            .tree
            .text_edit(editor)
            .is_none_or(|editor| editor.draft().is_empty())
    );
    assert!(!format!("{:?}", scene.store.snapshot()).contains(text));

    scene
        .tools
        .set_picking(&mut scene.tree, &mut scene.store, false)
        .unwrap();
    scene.sync();
    assert_eq!(scene.store.public_value(draft), Some(&"".into()));
    assert!(!format!("{:?}", scene.store.snapshot()).contains(text));
    assert_eq!(scene.store.get(credential), Some(&text.into()));
}

#[test]
fn pick_pause_restores_public_edits_without_rebasing_the_draft() {
    let mut scene = Scene::new();
    let count = scene.store.find_path("host.count").unwrap();
    scene.open();
    scene.click("show_store");
    scene.action(actions::SELECT_PATH, count.0);
    let draft = scene.path("store_draft");
    assert!(scene.store.set(draft, "13".into()));
    scene
        .tools
        .set_picking(&mut scene.tree, &mut scene.store, true)
        .unwrap();
    assert_eq!(scene.store.public_value(draft), Some(&"".into()));
    assert!(scene.store.set(count, 19.into()));
    scene
        .tools
        .set_picking(&mut scene.tree, &mut scene.store, false)
        .unwrap();
    scene.sync();
    assert_eq!(scene.store.public_value(draft), Some(&"13".into()));
    scene.click("apply");
    assert_eq!(
        get(get(scene.model("store_model"), "issue"), "code"),
        &"revision-conflict".into()
    );
    assert_eq!(scene.store.get(count), Some(&19.into()));
}

#[test]
fn store_draft_conflicts_keep_the_text_and_the_newer_host_value() {
    let mut scene = Scene::new();
    let count = scene.store.find_path("host.count").unwrap();
    let credential = scene.store.find_path("host.credential").unwrap();
    scene.open();
    scene.click("show_store");
    scene.action(actions::SELECT_PATH, count.0);
    assert_eq!(scene.model("store_draft"), &"7".into());

    let draft = scene.path("store_draft");
    assert!(scene.store.set(draft, "13".into()));
    assert!(scene.store.set(count, 19.into()));
    let revision = scene.store.revision(count);
    scene.sync();
    scene.click("apply");
    assert_eq!(
        get(get(scene.model("store_model"), "issue"), "code"),
        &"revision-conflict".into()
    );
    assert_eq!(scene.model("store_draft"), &"13".into());
    assert_eq!(scene.store.get(count), Some(&19.into()));
    assert_eq!(scene.store.revision(count), revision);

    scene.action(actions::SELECT_PATH, credential.0);
    scene.action(actions::SELECT_PATH, count.0);
    assert_eq!(scene.model("store_draft"), &"19".into());
    assert!(scene.store.set(draft, "21".into()));
    scene.click("apply");
    assert_eq!(get(scene.model("store_model"), "issue"), &UiValue::Null);
    assert_eq!(scene.store.get(count), Some(&21.into()));

    assert!(scene.store.set(count, 23.into()));
    scene.action(actions::APPLY_DRAFT, 27);
    assert_eq!(
        get(get(scene.model("store_model"), "issue"), "code"),
        &"revision-conflict".into()
    );
    assert_eq!(scene.model("store_draft"), &"21".into());
    assert_eq!(scene.store.get(count), Some(&23.into()));
}

#[test]
fn store_draft_keeps_its_revision_during_an_unpublished_text_edit() {
    let mut scene = Scene::new();
    let count = scene.store.find_path("host.count").unwrap();
    scene.open();
    let enter_skin = skin(&SKIN.replace(
        "value <=> store_draft using .change",
        "value <=> store_draft using .enter",
    ));
    scene
        .tools
        .replace_skin(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut scene.subject],
            &enter_skin,
        )
        .unwrap();
    scene.click("show_store");
    scene.action(actions::SELECT_PATH, count.0);

    let editor = scene.control("draft");
    let root = scene.subject.root();
    scene.tree.set_focus(Some(editor));
    assert!(scene.tree.set_text_selection_utf16(editor, [0, 1]));
    let _ = scene.tree.dispatch(
        root,
        InputEvent::TextCommit("13".into()),
        Default::default(),
    );
    assert_eq!(scene.tree.text_edit(editor).unwrap().draft(), "13");
    assert_eq!(scene.model("store_draft"), &"7".into());

    assert!(scene.store.set(count, 19.into()));
    scene.sync();
    assert_eq!(scene.model("store_draft"), &"7".into());
    assert_eq!(scene.tree.text_edit(editor).unwrap().draft(), "13");
    let _ = scene.tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke {
                physical_key: None,
                key: KeyCode::Enter,
                modifiers: Modifiers::default(),
            },
            repeat: false,
        },
        Default::default(),
    );
    scene.sync();
    assert!(
        scene
            .store
            .publish_frame(&mut scene.tree, [])
            .unwrap()
            .into_actions()
            .next()
            .is_none()
    );
    assert_eq!(scene.model("store_draft"), &"13".into());
    scene.click("apply");
    assert_eq!(
        get(get(scene.model("store_model"), "issue"), "code"),
        &"revision-conflict".into()
    );
    assert_eq!(scene.model("store_draft"), &"13".into());
    assert_eq!(scene.store.get(count), Some(&19.into()));
}

#[test]
fn store_edits_feed_the_dag_and_private_values_stay_out_of_store_and_events() {
    let mut scene = Scene::new();
    let count = scene.store.find_path("host.count").unwrap();
    let credential = scene.store.find_path("host.credential").unwrap();
    let mirror = scene.store.find_path("host.mirrored").unwrap();
    let alias = scene.store.find_path("host.count_alias").unwrap();
    scene.open();
    scene.click("show_store");
    scene.action(actions::SELECT_PATH, count.0);
    let value = get(scene.model("store_model"), "selected");
    assert!(
        get(value, "dependents")
            .as_list()
            .unwrap()
            .iter()
            .any(|edge| get(edge, "id").as_i64() == Some(i64::from(alias.0)))
    );
    scene.action(actions::APPLY_DRAFT, "wrong type");
    assert_eq!(
        get(get(scene.model("store_model"), "issue"), "code"),
        &"invalid-projection".into()
    );
    assert_eq!(scene.store.get(count), Some(&7.into()));

    let draft = scene.path("store_draft");
    assert!(scene.store.set(draft, "13".into()));
    scene.click("apply");
    assert_eq!(scene.store.get(count), Some(&13.into()));
    let readout = scene.subject.named_node("readout").unwrap();
    assert_eq!(scene.tree.text_content(readout).unwrap().as_str(), "26");
    scene
        .tools
        .select(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut scene.subject],
            Some(readout),
        )
        .unwrap();
    let readers = scene
        .tools
        .node_dependencies(&scene.tree, &scene.store, &[&scene.subject])
        .unwrap();
    assert!(
        readers
            .bindings
            .iter()
            .any(|reader| reader.node == readout && reader.path == count)
    );
    assert!(scene.tools.last_invalidation(readout).is_some());
    scene.action(actions::SELECT_PATH, alias.0);
    let selected = get(scene.model("store_model"), "selected");
    assert_eq!(
        get(selected, "value")
            .as_i64()
            .or_else(|| get(selected, "value").as_f64().map(|value| value as i64)),
        Some(13)
    );
    let dependencies = get(selected, "dependencies").as_list().unwrap();
    assert_eq!(get(&dependencies[0], "id"), &count.0.into());

    scene.action(actions::SELECT_PATH, credential.0);
    assert_eq!(scene.model("store_draft"), &"private-credential".into());
    assert!(scene.store.set_privacy(credential, PathPrivacy::Secret));
    scene.sync();
    let selected = get(scene.model("store_model"), "selected");
    assert_eq!(get(selected, "status"), &"redacted".into());
    assert_eq!(get(selected, "value"), &UiValue::Null);
    assert_eq!(scene.model("store_draft"), &"".into());
    scene.action(actions::APPLY_DRAFT, "overwrite attempt");
    assert_eq!(
        get(get(scene.model("store_model"), "issue"), "code"),
        &"redacted".into()
    );
    assert_eq!(
        scene.store.get(credential),
        Some(&"private-credential".into())
    );
    scene.action(actions::SELECT_PATH, mirror.0);
    assert_eq!(
        get(get(scene.model("store_model"), "selected"), "value"),
        &UiValue::Null
    );

    let surface = scene.tree.surface_origin(scene.subject.root());
    let tap = scene.tools.event_tap().unwrap();
    tap.record_input(
        surface,
        &InputEvent::TextCommit("private-credential".into()),
        &InputResponse::default(),
    );
    tap.record_route(RouteTrace {
        surface,
        target: Some(scene.leaf),
        seat: SeatId::PRIMARY,
        kind: RouteKind::Focus,
        consumed: true,
    });
    for (path, transaction) in [(credential, 1), (mirror, 2)] {
        tap.record_action(
            &scene.store,
            &UiAction::SetPath {
                source: scene.leaf,
                path,
                mode: EditMode::Absolute("private-credential".into()),
                phase: EditPhase::Live,
                reason: fret_core::ChangeReason::Typing,
                source_kind: ChangeSource::Keyboard,
                seat: SeatId::PRIMARY,
                surface,
                tx: TransactionId(transaction),
                channel: None,
            },
        );
    }
    tap.record_cue(
        surface,
        &UiCue {
            source: scene.leaf,
            trigger: CueTrigger::ValueChange,
            cue: CueId("private-credential".into()),
            haptic: HapticKind::Light,
            source_kind: ChangeSource::Keyboard,
            seat: SeatId::PRIMARY,
            screen_pos: [0.0; 2],
            param: None,
            subframe_offset_s: 0.0,
        },
    );
    assert!(tap.records(EventFilter::Edit).all(|entry| matches!(
        entry.trace,
        EventTrace::Action {
            kind: ActionKind::Edit {
                path: None,
                phase: EditPhase::Live
            },
            ..
        }
    )));
    assert_eq!(tap.records(EventFilter::All).count(), 5);
    assert!(!format!("{tap:?}").contains("private-credential"));

    scene.click("show_events");
    assert!(!format!("{:?}", scene.model("events")).contains("private-credential"));
    scene.click("edits");
    assert_eq!(
        get(scene.model("events"), "rows").as_list().unwrap().len(),
        2
    );
    scene.click("pause");
    let tap = scene.tools.event_tap().unwrap();
    tap.record_input(
        surface,
        &InputEvent::WindowFocus(true),
        &InputResponse::default(),
    );
    assert_eq!(tap.dropped(), 0);
    scene.click("pause");
    let tap = scene.tools.event_tap().unwrap();
    tap.record_input(
        surface,
        &InputEvent::WindowFocus(true),
        &InputResponse::default(),
    );
    assert_eq!(tap.dropped(), 1);
    assert!(scene.close());
}

#[test]
fn theme_tokens_drive_overlays_and_cpu_gpu_sparklines_emit_canvas_draws() {
    let mut scene = Scene::new();
    scene.open();
    scene
        .tools
        .select(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut scene.subject],
            Some(scene.leaf),
        )
        .unwrap();
    scene.tools.set_overlays(OverlayToggles {
        clips: true,
        dirty: true,
        batches: true,
        ..OverlayToggles::default()
    });
    assert!(scene.tools.wants_batch_trace());
    scene.tools.record_batches([BatchTrace {
        rect: Rect::new(1.0, 1.0, 10.0, 10.0),
        instance_start: 0,
        reason: BatchBreakReason::PipelineKind,
    }]);
    for (scheme, high_contrast, tint) in [
        (ColorScheme::Light, false, "#712453"),
        (ColorScheme::Dark, false, "#e18bc1"),
        (ColorScheme::Dark, true, "#ffffff"),
    ] {
        let mut environment = SurfaceEnvironment::new(viewport(), 96.0, 1.0);
        environment.color_scheme = Some(scheme);
        environment.high_contrast = high_contrast;
        let palette = scene.path("dark_palette");
        let _ = scene
            .store
            .set(palette, (scheme == ColorScheme::Dark).into());
        scene
            .store
            .set_surface_environment(&scene.tree, scene.subject.root(), environment);
        scene.sync();
        let marks = scene.tools.overlay_descriptors(&scene.tree, &scene.store);
        assert!(
            marks.iter().any(
                |mark| mark.kind == OverlayKind::Content && mark.color == Color::from_hex(tint)
            )
        );
        assert!(
            marks
                .iter()
                .any(|mark| matches!(mark.kind, OverlayKind::Clip { .. }))
        );
        assert!(
            marks
                .iter()
                .any(|mark| matches!(mark.kind, OverlayKind::Batch { .. }))
        );
    }
    scene.click("show_perf");
    assert_eq!(
        scene
            .tree
            .text_content(scene.control("timing_status"))
            .unwrap()
            .as_str(),
        "Timing unavailable"
    );
    let mut canvas = Painter2D::new();
    assert_eq!(
        scene
            .tools
            .paint_perf(&scene.tree, &scene.store, &mut canvas),
        0
    );
    let history = scene.tools.perf_tap().unwrap();
    for frame in 1..=3 {
        history.record(FrameTiming {
            frame,
            stages: [(
                TimingStage::Render,
                StageTiming {
                    cpu: Some(Duration::from_millis(frame)),
                    gpu: None,
                },
            )]
            .into(),
        });
    }
    for frame in 2..=3 {
        history.record(FrameTiming {
            frame,
            stages: [(
                TimingStage::Render,
                StageTiming {
                    cpu: None,
                    gpu: Some(Duration::from_millis(4 - frame)),
                },
            )]
            .into(),
        });
    }
    assert_eq!(
        history
            .frames()
            .map(|frame| frame.frame)
            .collect::<Vec<_>>(),
        [2, 3]
    );
    scene.sync();
    assert_eq!(
        scene
            .tree
            .text_content(scene.control("timing_status"))
            .unwrap()
            .as_str(),
        "Timing available"
    );
    assert_eq!(
        scene
            .tools
            .paint_perf(&scene.tree, &scene.store, &mut canvas),
        2
    );
    let mut draws = DrawList::new();
    canvas.emit_draw_list(&mut draws, 0.25);
    assert!(!draws.commands().is_empty());
    assert!(scene.close());
}

#[test]
fn host_can_arm_pick_from_a_skin_action_and_consume_only_the_matching_gesture() {
    let mut scene = Scene::new();
    scene.open();
    scene.action(actions::PICK, UiValue::Null);
    assert!(scene.tools.is_picking());
    scene.sync();
    let rect = scene.tree.visual_bounds(scene.leaf).unwrap();
    let point = [rect.x + 1.0, rect.y + 1.0];
    let surface = scene.subject.root();
    let mut send = |event| {
        scene
            .tools
            .pick_input(
                &mut scene.tree,
                &mut scene.store,
                &mut [&mut scene.subject],
                surface,
                &event,
            )
            .unwrap()
    };
    let button = fret_core::PointerButton::Primary;
    let id = fret_core::PointerId::Mouse;
    assert!(send(InputEvent::PointerDown { id, button, point }));
    assert!(!send(InputEvent::PointerUp {
        id,
        button: fret_core::PointerButton::Secondary,
        point
    }));
    assert!(send(InputEvent::PointerUp { id, button, point }));
    assert!(!send(InputEvent::PointerUp { id, button, point }));
    assert_eq!(scene.tools.selected(), Some(scene.leaf));
    assert_eq!(scene.tools.view(), Some(DevToolsView::Elements));
    assert!(!scene.tools.is_picking());
    assert!(scene.close());
}

#[test]
fn picked_pointers_keep_their_paired_releases_across_panel_close() {
    use fret_core::{PointerButton, PointerId};

    let mut scene = Scene::new();
    scene.open();
    scene.sync();
    let rect = scene.tree.visual_bounds(scene.leaf).unwrap();
    let point = [rect.x + 1.0, rect.y + 1.0];
    let send = |scene: &mut Scene, event| {
        let surface = scene.subject.root();
        scene
            .tools
            .pick_input(
                &mut scene.tree,
                &mut scene.store,
                &mut [&mut scene.subject],
                surface,
                &event,
            )
            .unwrap()
    };
    let button = PointerButton::Primary;
    for id in [PointerId::Mouse, PointerId::Touch(1), PointerId::Touch(2)] {
        scene.action(actions::PICK, UiValue::Null);
        assert!(send(
            &mut scene,
            InputEvent::PointerDown { id, button, point }
        ));
    }
    let id = PointerId::Mouse;
    assert!(send(
        &mut scene,
        InputEvent::PointerUp { id, button, point }
    ));
    // The presenter handles F12 by closing the panel before forwarding later pointer events.
    assert!(scene.close());
    let id = PointerId::Touch(1);
    assert!(!send(
        &mut scene,
        InputEvent::PointerUp {
            id,
            button: PointerButton::Secondary,
            point
        }
    ));
    assert!(!send(&mut scene, InputEvent::PointerCancel { id }));
    assert!(!send(&mut scene, InputEvent::PointerCancel { id }));
    assert!(!send(
        &mut scene,
        InputEvent::PointerUp { id, button, point }
    ));
    let id = PointerId::Touch(2);
    assert!(send(
        &mut scene,
        InputEvent::PointerUp { id, button, point }
    ));
    assert!(!send(
        &mut scene,
        InputEvent::PointerUp { id, button, point }
    ));
}

#[test]
fn two_mice_interleave_pick_releases_and_cancellations_independently() {
    use fret_core::{InputDeviceId, PointerButton, PointerId};

    let mut scene = Scene::new();
    scene.open();
    let rect = scene.tree.visual_bounds(scene.leaf).unwrap();
    let point = [rect.x + 1.0, rect.y + 1.0];
    let surface = scene.subject.root();
    let [first, second] = [InputDeviceId(1), InputDeviceId(2)];
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    let down = InputEvent::PointerDown { id, button, point };
    let up = InputEvent::PointerUp { id, button, point };
    let cancel = InputEvent::PointerCancel { id };
    let send = |scene: &mut Scene, device, event: &InputEvent| {
        scene
            .tools
            .pick_input_for_device(
                &mut scene.tree,
                &mut scene.store,
                &mut [&mut scene.subject],
                surface,
                device,
                event,
            )
            .unwrap()
    };
    scene.action(actions::PICK, UiValue::Null);
    assert!(send(&mut scene, first, &down));
    assert!(!send(&mut scene, second, &up));
    assert!(!send(&mut scene, second, &cancel));
    scene.action(actions::PICK, UiValue::Null);
    assert!(send(&mut scene, second, &down));
    assert!(scene.close());
    assert!(!send(&mut scene, second, &cancel));
    assert!(!send(&mut scene, second, &up));
    assert!(send(&mut scene, first, &up));
    assert!(!send(&mut scene, first, &up));
}
