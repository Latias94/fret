//! State conformance for the shipped Game and HUD components.

#![forbid(unsafe_code)]
#![cfg(feature = "surface-audit")]

use std::{sync::Arc, time::Duration};

use fret_a11y::{
    Accessibility, ActionResult, GraftTarget,
    accesskit::{Action, ActionRequest, Node, NodeId as AccessId, TreeId, TreeUpdate},
};
use fret_base::CONTROL_TAGS;
use fret_core::{
    ActiveInputDevice, InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, PointerButton,
    PointerId, SeatId, UiAction, input::PointerPhase, layout::ViewportMetrics,
    semantics::SemanticsRole, text::TextLayoutCache,
};
use fret_data::{
    DataStore, SurfaceEnvironment, UiValue,
    asset::{
        AssetBytes, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        load_blueprint,
    },
    patch::MountOptions,
};
use fret_test::FretTester;
use fret_ui_assets::BuiltinAssetProvider;

#[path = "zag_matrix_game_hud/combat.rs"]
mod combat;
#[path = "zag_matrix_game_hud/interaction.rs"]
mod interaction;
#[path = "zag_matrix_game_hud/inventory.rs"]
mod inventory;
#[path = "zag_matrix_game_hud/panes.rs"]
mod panes;
#[path = "zag_matrix_game_hud/touch.rs"]
mod touch;

const P1: SeatId = SeatId::PRIMARY;
const P2: SeatId = SeatId(2);
const DOWN: PointerPhase = PointerPhase::Down(PointerButton::Primary);
const UP: PointerPhase = PointerPhase::Up(PointerButton::Primary);

fn mount(
    source: &'static str,
    store: DataStore,
    size: (f32, f32),
    options: MountOptions,
) -> FretTester {
    let entry = AssetUri::new("game_hud.fret").unwrap();
    let mut fixture = MemoryAssetProvider::default();
    fixture
        .insert(entry.as_str(), AssetBytes::Static(source.as_bytes()))
        .unwrap();
    let mut assets = CompositeAssetProvider::new(fixture, BuiltinAssetProvider::new()).unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &entry).unwrap() else {
        panic!("all fixture dependencies must resolve from the embedded registry");
    };
    let mut ui =
        FretTester::mount_with_options(blueprint, "Scene", size, CONTROL_TAGS, store, options)
            .expect("Game/HUD scene mounts");
    present(&mut ui);
    ui
}

fn present(ui: &mut FretTester) {
    ui.pump(Duration::ZERO).unwrap();
}

fn advance_ms(ui: &mut FretTester, ms: u64) {
    ui.pump(Duration::from_millis(ms)).unwrap();
}

fn assert_parked(ui: &FretTester) {
    let wake = ui
        .tree
        .surface_wake_snapshot(ui.root(), ui.tree.frame_monotonic_ns())
        .expect("presented surface has a wake snapshot");
    assert_eq!(wake.wake.demand, fret_core::WakeDemand::Parked, "{wake:?}");
}

fn environment(size: (f32, f32)) -> SurfaceEnvironment {
    SurfaceEnvironment::new(ViewportMetrics::new(size.into()), 1.0, 1.0)
}

fn store(values: impl IntoIterator<Item = (&'static str, UiValue)>) -> DataStore {
    let mut store = DataStore::new();
    for (name, value) in values {
        let path = store.path(name);
        assert!(store.set(path, value), "set initial {name}");
    }
    store
}

fn set(ui: &mut FretTester, name: &str, value: impl Into<UiValue>) {
    let path = ui.store.path(name);
    assert!(ui.store.set(path, value.into()), "publish changed {name}");
}

fn record<const N: usize>(fields: [(&str, UiValue); N]) -> UiValue {
    UiValue::Object(Arc::new(
        fields
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    ))
}

fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

fn labelled(ui: &FretTester, label: &str) -> NodeId {
    labelled_role(ui, label, SemanticsRole::Auto)
}

fn labelled_role(ui: &FretTester, label: &str, role: SemanticsRole) -> NodeId {
    ui.mounted()
        .unwrap()
        .live_nodes()
        .find(|&node| {
            ui.tree.semantic_node(node).is_some_and(|semantic| {
                semantic.label.as_deref() == Some(label)
                    && (role == SemanticsRole::Auto || semantic.role == role)
            })
        })
        .unwrap_or_else(|| panic!("missing semantic label {label:?} with role {role:?}"))
}

fn center(ui: &FretTester, node: NodeId) -> [f32; 2] {
    let bounds = ui.tree.visual_bounds(node).expect("node has visual bounds");
    [
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    ]
}

fn click(ui: &mut FretTester, target: NodeId) {
    let point = center(ui, target);
    ui.dispatch(DOWN.at(PointerId::Mouse, point));
    ui.dispatch(UP.at(PointerId::Mouse, point));
    present(ui);
}

fn focus(ui: &mut FretTester, seat: SeatId, node: NodeId) {
    assert!(ui.tree.set_focus_for_seat(ui.root(), seat, node));
}

fn key(ui: &mut FretTester, code: KeyCode) {
    let stroke = KeyStroke::logical(code, Default::default());
    ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke });
}

fn confirm(ui: &mut FretTester, seat: SeatId) {
    ui.dispatch(InputEvent::Confirm {
        device: ActiveInputDevice::Gamepad,
        seat,
    });
}

fn cancel(ui: &mut FretTester, seat: SeatId) {
    ui.dispatch(InputEvent::Cancel {
        device: ActiveInputDevice::Gamepad,
        seat,
    });
}

fn navigate(ui: &mut FretTester, seat: SeatId, direction: NavDirection) {
    ui.dispatch(InputEvent::Navigate {
        device: ActiveInputDevice::Gamepad,
        seat,
        direction,
    });
}

fn take_trigger(
    ui: &mut FretTester,
    name: &str,
    seat: SeatId,
    payload: Option<UiValue>,
) -> UiAction {
    let [action]: [_; 1] = ui
        .take_output()
        .actions
        .try_into()
        .unwrap_or_else(|actions| panic!("expected exactly one {name} action, got {actions:?}"));
    let UiAction::Trigger {
        action: id,
        seat: actual_seat,
        payload: actual_payload,
        ..
    } = &action
    else {
        panic!("expected {name} trigger, got {action:?}");
    };
    assert_eq!(ui.store.action_interner().resolve(*id), Some(name));
    assert_eq!((*actual_seat, actual_payload), (seat, &payload), "{name}");
    action
}

fn silent(ui: &mut FretTester) {
    let actions = ui.take_output().actions;
    assert!(actions.is_empty(), "unexpected actions {actions:?}");
}

struct AccessKitFrame {
    bridge: Accessibility,
    update: TreeUpdate,
}

impl AccessKitFrame {
    fn new(ui: &FretTester) -> Self {
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let [update]: [_; 1] = bridge
            .update(
                &ui.tree,
                ui.root(),
                &mut TextLayoutCache::new(),
                GraftTarget {
                    tree_id: TreeId::ROOT,
                    scale: f64::from(ui.scale_factor()),
                },
            )
            .try_into()
            .expect("one full AccessKit frame");
        Self { bridge, update }
    }

    fn address(&self, target: NodeId) -> AccessId {
        self.bridge
            .published_id(target)
            .expect("published AccessKit identity")
    }

    fn node(&self, target: NodeId) -> &Node {
        let id = self.address(target);
        self.update
            .nodes
            .iter()
            .find(|(candidate, _)| *candidate == id)
            .map(|(_, node)| node)
            .expect("published AccessKit node")
    }

    fn request(&self, ui: &mut FretTester, target: NodeId, action: Action) -> ActionResult {
        self.bridge.action(
            &mut ui.tree,
            ActionRequest {
                action,
                target_tree: TreeId::ROOT,
                target_node: self.address(target),
                data: None,
            },
        )
    }

    fn click(&self, ui: &mut FretTester, target: NodeId) {
        let ActionResult::Widget(request) = self.request(ui, target, Action::Click) else {
            panic!("AccessKit click must route to {target:?}");
        };
        assert!(ui.run_semantic_action(request));
    }
}
