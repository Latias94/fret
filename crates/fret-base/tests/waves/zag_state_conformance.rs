#![forbid(unsafe_code)]

use fret_base::{BaseRuntime, ControlId, ControlState};
use fret_core::{
    FrameClockSample, InputEvent, KeyCode, KeyStroke, NodeId, PointerButton, PointerId, UiAction,
    UiTree, WakeDemand,
    input::{InputResponse, PointerPhase},
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, UiValue, patch::MountedBlueprint};

mod carousel;
mod collection;
mod feedback_form;
mod form_reset;
mod layers;
mod number_step;
mod palette;
mod slot_transfer;
mod studio;
mod tree_focus;

struct Scene {
    base: BaseRuntime,
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
}

impl Scene {
    fn new(source: &str, values: &[(&str, UiValue)]) -> Self {
        let mut store = DataStore::new();
        for (name, value) in values {
            let path = store.path(name);
            if *value != UiValue::Null {
                assert!(store.set(path, value.clone()));
            }
        }
        let (base, tree, store, mount) = crate::common::mount(source, "Main", store);
        let mut scene = Self {
            base,
            tree,
            store,
            mount,
        };
        scene.layout();
        scene
    }

    fn layout(&mut self) {
        let layout = || LayoutPass::new(ViewportMetrics::new([320.0, 240.0]));
        self.tree.layout(layout());
        self.base.sync_layout(&mut self.tree);
        self.tree.layout(layout());
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree
            .find_by_key(self.mount.root(), key)
            .or_else(|| {
                self.mount.live_nodes().find(|&node| {
                    self.mount
                        .active_prop(&self.store, node, "key")
                        .as_ref()
                        .and_then(UiValue::as_str)
                        == Some(key)
                })
            })
            .unwrap()
    }

    fn state(&self, key: &str) -> &ControlState {
        self.base.state(self.control(key)).unwrap()
    }

    fn control(&self, key: &str) -> ControlId {
        self.base.control(self.node(key)).unwrap()
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        )
    }

    fn center(&self, key: &str) -> [f32; 2] {
        crate::common::center(&self.tree, self.node(key))
    }

    fn flush(&mut self) {
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
        self.layout();
    }

    fn actions(&mut self) -> Vec<UiAction> {
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect()
    }

    fn sample_time(&mut self, ms: u64) {
        self.base.sample_timer_time(&self.tree, ms * 1_000_000);
    }

    fn advance_to(&mut self, ms: u64) {
        self.base.advance_with_timer_clock(
            &mut self.tree,
            &mut self.store,
            FrameClockSample {
                frame_epoch: self.base.frame_counter() + 1,
                monotonic_ns: ms * 1_000_000,
                dt_seconds: 0.0,
            },
        );
        self.layout();
    }

    fn wake(&self, ms: u64) -> WakeDemand {
        self.base
            .surface_timer_wake_demand(&self.tree, self.mount.root(), ms * 1_000_000)
            .demand
    }

    fn focus(&mut self, key: &str) {
        let node = self.node(key);
        assert!(self.tree.set_focus_in(self.mount.root(), node));
    }

    fn key(&mut self, key: KeyCode) -> InputResponse {
        let stroke = KeyStroke::logical(key, Default::default());
        let response = self.send(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        self.send(InputEvent::KeyUp { stroke });
        response
    }

    fn pointer(&mut self, key: &str, phase: PointerPhase) -> InputResponse {
        self.send(phase.at(PointerId::Mouse, self.center(key)))
    }

    fn click(&mut self, key: &str) {
        self.pointer(key, PointerPhase::Down(PointerButton::Primary));
        self.pointer(key, PointerPhase::Up(PointerButton::Primary));
    }
}
