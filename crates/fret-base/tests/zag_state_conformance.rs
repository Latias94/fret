#![forbid(unsafe_code)]

use fret_base::{BaseRuntime, ControlState};
use fret_core::{
    InputEvent, NodeId, UiTree,
    input::InputResponse,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

#[path = "zag_state_conformance/carousel.rs"]
mod carousel;
#[path = "zag_state_conformance/collection.rs"]
mod collection;
#[path = "zag_state_conformance/feedback_form.rs"]
mod feedback_form;
#[path = "zag_state_conformance/slot_transfer.rs"]
mod slot_transfer;
#[path = "zag_state_conformance/studio.rs"]
mod studio;

struct Scene {
    base: BaseRuntime,
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
}

impl Scene {
    fn new(source: &str, values: &[(&str, UiValue)]) -> Self {
        let mut base = BaseRuntime::default();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (name, value) in values {
            let path = store.path(name);
            assert!(store.set(path, value.clone()));
        }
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
        self.tree.find_by_key(self.mount.root(), key).unwrap()
    }

    fn state(&self, key: &str) -> &ControlState {
        self.base
            .state(self.base.control(self.node(key)).unwrap())
            .unwrap()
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
        let rect = self.tree.visual_bounds(self.node(key)).unwrap();
        [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
    }
}
