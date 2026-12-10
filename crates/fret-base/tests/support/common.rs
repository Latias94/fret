use fret_base::BaseRuntime;
use fret_core::{
    InputEvent, KeyCode, KeyStroke, Modifiers, NodeId, PointerButton, PointerId, UiTree,
    input::PointerPhase,
};
use fret_data::{DataStore, parse_blueprint, patch::MountedBlueprint};

pub(crate) fn mount(
    source: &str,
    template: &str,
    mut store: DataStore,
) -> (BaseRuntime, UiTree, DataStore, MountedBlueprint) {
    let mut tree = UiTree::new();
    let mut base = BaseRuntime::default();
    let mount = base
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            template,
            Default::default(),
        )
        .unwrap();
    (base, tree, store, mount)
}

pub(crate) fn center(tree: &UiTree, node: NodeId) -> [f32; 2] {
    let bounds = tree.visual_bounds(node).unwrap();
    [
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    ]
}

pub(crate) fn key_down(key: KeyCode) -> InputEvent {
    modified_key_down(key, Default::default())
}

pub(crate) fn modified_key_down(key: KeyCode, modifiers: Modifiers) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, modifiers),
        repeat: false,
    }
}

pub(crate) fn click_events(point: [f32; 2]) -> [InputEvent; 2] {
    [
        PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point),
        PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point),
    ]
}
