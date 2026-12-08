use fret_base::BaseRuntime;
use fret_core::{
    KeyCode, KeyStroke, PointerButton, PointerId, UiAction, UiTree,
    input::{InputEvent, PointerPhase},
    layout::{LayoutPass, ViewportMetrics},
    semantics::SemanticsRole,
};
use fret_data::{DataStore, parse_blueprint};

const SKINS: &str = include_str!("fixtures/button_skins.fret");

#[test]
fn distinct_skins_dispatch_the_same_pointer_and_keyboard_action() {
    for (template, trigger) in [("Flat", "launch"), ("Framed", "trigger")] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut base = BaseRuntime::default();
        let mount = base
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(SKINS).unwrap(),
                template,
                Default::default(),
            )
            .unwrap();
        let root = mount.root();
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])));
        let primary = tree.find_by_key(root, trigger).unwrap();
        assert_eq!(
            tree.semantic_node(primary).unwrap().role,
            SemanticsRole::Button
        );
        let bounds = tree.visual_bounds(primary).unwrap();
        let point = [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ];
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            let _ = base.dispatch(
                &mut tree,
                &mut store,
                root,
                phase.at(PointerId::Mouse, point),
                Default::default(),
            );
        }
        assert_launch(&mut tree, &mut store);
        assert!(tree.set_focus_in(root, primary));
        let _ = base.dispatch(
            &mut tree,
            &mut store,
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
                repeat: false,
            },
            Default::default(),
        );
        assert_launch(&mut tree, &mut store);
    }
}

fn assert_launch(tree: &mut UiTree, store: &mut DataStore) {
    let actions: Vec<_> = store
        .publish_frame(tree, [])
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, payload: None, .. }]
        if store.action_interner().resolve(*action) == Some("launch")),
        "{actions:?}"
    );
}
