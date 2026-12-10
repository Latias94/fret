#![forbid(unsafe_code)]
#![cfg(feature = "surface-audit")]

//! State conformance for the embedded App components and their Base controllers.

use std::{sync::Arc, time::Duration};

use fret_a11y::{
    Accessibility, ActionResult, GraftTarget,
    accesskit::{Action, ActionRequest, Node, NodeId as AccessId, TreeId, TreeUpdate},
};
use fret_base::{CONTROL_TAGS, ControlState, PartId, WriteOutcome, WriteRejection};
use fret_core::{
    EditMode, EditPhase, InputEvent, InputResponse, KeyCode, KeyStroke, NodeId, PointerId, SeatId,
    UiAction, WakeDemand, input::PointerPhase, layout::ViewportMetrics,
};
use fret_data::{
    DataStore, SurfaceEnvironment, UiValue,
    asset::{
        AssetBytes, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        load_blueprint,
    },
    patch::{EnvironmentScope, MountOptions},
};
use fret_test::{Finder, FretTester};
use fret_ui_assets::BuiltinAssetProvider;

#[path = "zag_matrix_app/collections.rs"]
mod collections;
#[path = "zag_matrix_app/forms.rs"]
mod forms;
#[path = "zag_matrix_app/live_access.rs"]
mod live_access;
#[path = "zag_matrix_app/navigation.rs"]
mod navigation;
#[path = "zag_matrix_app/overlays.rs"]
mod overlays;
#[path = "zag_matrix_app/ranges.rs"]
mod ranges;

const SIZE: (f32, f32) = (480.0, 360.0);
const FRAME: Duration = Duration::from_millis(16);

fn mount(source: &str, values: &[(&str, UiValue)]) -> FretTester {
    mount_at(source, values, SIZE, |_| {})
}

fn mount_at(
    source: &str,
    values: &[(&str, UiValue)],
    size: (f32, f32),
    configure: impl FnOnce(&mut SurfaceEnvironment),
) -> FretTester {
    let uri = AssetUri::new("app_matrix.fret").unwrap();
    let mut entry = MemoryAssetProvider::default();
    entry
        .insert(
            uri.as_str(),
            AssetBytes::Shared(Arc::from(source.as_bytes())),
        )
        .unwrap();
    let mut provider = CompositeAssetProvider::new(entry, BuiltinAssetProvider::new()).unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut provider, &uri).unwrap() else {
        panic!("embedded App fixture must load");
    };
    let mut store = DataStore::new();
    for (name, value) in values {
        let path = store.path(name);
        let _ = store.set(path, value.clone());
    }
    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new(size.into()), 96.0, 1.0);
    configure(&mut environment);
    let mut ui = FretTester::mount_with_options(
        blueprint,
        "Main",
        size,
        CONTROL_TAGS,
        store,
        MountOptions {
            environment: EnvironmentScope::Initial(environment),
            ..MountOptions::default()
        },
    )
    .unwrap();
    ui.set_viewport(environment.viewport);
    if let Some(reduced) = environment.reduced_motion {
        ui.tree.set_reduced_motion(reduced);
    }
    frame(&mut ui);
    ui
}

fn frame(ui: &mut FretTester) {
    ui.pump(FRAME).unwrap();
}

fn advance(ui: &mut FretTester, milliseconds: u64) {
    ui.pump(Duration::from_millis(milliseconds)).unwrap();
}

fn center(ui: &FretTester, target: NodeId) -> [f32; 2] {
    let bounds = ui.tree.visual_bounds(target).expect("visible test target");
    [
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    ]
}

fn move_pointer(ui: &mut FretTester, id: PointerId, from: [f32; 2], to: [f32; 2]) {
    ui.dispatch(PointerPhase::Move([to[0] - from[0], to[1] - from[1]]).at(id, to));
    frame(ui);
}

fn timer_wake(ui: &FretTester) -> WakeDemand {
    ui.base
        .surface_timer_wake_demand(&ui.tree, ui.root(), ui.tree.frame_monotonic_ns())
        .demand
}

#[track_caller]
fn one(ui: &FretTester, finder: Finder<'_>) -> NodeId {
    let nodes = finder.find(&ui.snapshot());
    let [node] = nodes.as_slice() else {
        panic!("expected one {finder:?}, got {nodes:?}");
    };
    *node
}

#[track_caller]
fn node(ui: &FretTester, key: &str) -> NodeId {
    one(ui, Finder::Key(key))
}

#[track_caller]
fn control<'a>(ui: &'a FretTester, tag: &str) -> &'a ControlState {
    let mut matches = ui
        .tree
        .node_ids()
        .filter_map(|node| ui.base.control(node).and_then(|id| ui.base.state(id)))
        .filter(|state| state.spec().tag == tag);
    let state = matches
        .next()
        .unwrap_or_else(|| panic!("missing {tag} controller"));
    assert!(matches.next().is_none(), "multiple {tag} controllers");
    state
}

#[track_caller]
fn part(ui: &FretTester, tag: &str, name: &'static str) -> NodeId {
    control(ui, tag).part(PartId(name)).expect(name)
}

fn parts<'a>(state: &'a ControlState, name: &'static str) -> impl Iterator<Item = NodeId> + 'a {
    state
        .parts()
        .iter()
        .filter_map(move |binding| (binding.owner.part == PartId(name)).then_some(binding.node))
}

fn focus(ui: &mut FretTester, target: NodeId) {
    assert!(ui.tree.set_focus_in(ui.root(), target));
    frame(ui);
}

fn press(ui: &mut FretTester, key: KeyCode) -> InputResponse {
    let stroke = KeyStroke::logical(key, Default::default());
    let response = ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke });
    frame(ui);
    response
}

fn set(ui: &mut FretTester, name: &str, value: impl Into<UiValue>) {
    let path = ui.store.path(name);
    assert!(ui.store.set(path, value.into()), "host update of {name}");
    frame(ui);
}

#[track_caller]
fn commit(ui: &mut FretTester, name: &str, proposed: UiValue) -> UiAction {
    let path = ui.store.path(name);
    let actions = ui.take_output().actions;
    let commits = actions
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
        .collect::<Vec<_>>();
    let [
        action @ UiAction::SetPath {
            path: target,
            seat: SeatId::PRIMARY,
            mode: EditMode::Absolute(value),
            ..
        },
    ] = commits.as_slice()
    else {
        panic!("expected one absolute host commit for {name}, got {actions:?}");
    };
    assert_eq!(*target, path);
    assert_eq!(*value, proposed, "unexpected proposed value for {name}");
    (*action).clone()
}

fn accept(ui: &mut FretTester, action: &UiAction, canonical: UiValue) -> WriteOutcome {
    let UiAction::SetPath { path, .. } = action else {
        panic!("expected a host path commit");
    };
    assert!(ui.store.set(*path, canonical.clone()));
    let outcome = WriteOutcome::Accepted {
        canonical,
        revision: ui.store.revision(*path).unwrap(),
    };
    assert!(ui.acknowledge_base_write(action, outcome.clone()));
    frame(ui);
    outcome
}

fn reject(ui: &mut FretTester, action: &UiAction) {
    assert!(ui.acknowledge_base_write(
        action,
        WriteOutcome::Rejected(WriteRejection {
            code: "veto".into(),
            message: "The host kept the previous value".into(),
        }),
    ));
    frame(ui);
}

struct Projection {
    bridge: Accessibility,
    update: TreeUpdate,
}

impl Projection {
    fn new(ui: &FretTester) -> Self {
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let root = ui.root();
        let scale = f64::from(ui.scale_factor());
        let [update]: [_; 1] = bridge
            .update(
                &ui.tree,
                root,
                &mut fret_core::text::TextLayoutCache::new(),
                GraftTarget {
                    tree_id: TreeId::ROOT,
                    scale,
                },
            )
            .try_into()
            .expect("a full AccessKit window update");
        Self { bridge, update }
    }

    #[track_caller]
    fn id(&self, node: NodeId) -> AccessId {
        self.bridge
            .published_id(node)
            .expect("published AccessKit node")
    }

    #[track_caller]
    fn node(&self, node: NodeId) -> &Node {
        let id = self.id(node);
        &self
            .update
            .nodes
            .iter()
            .find(|(candidate, _)| *candidate == id)
            .expect("present in AccessKit tree")
            .1
    }

    fn invoke(&self, ui: &mut FretTester, node: NodeId) {
        let request = ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: self.id(node),
            data: None,
        };
        match self.bridge.action(&mut ui.tree, request) {
            ActionResult::Widget(request) => assert!(ui.run_semantic_action(request)),
            ActionResult::Handled => {}
            result => panic!("AccessKit Activate on {node:?} returned {result:?}"),
        }
        frame(ui);
    }
}
