use fret_base::BaseRuntime;
use fret_core::{
    ChangeSource, InputEvent, KeyCode, NodeId, SeatId, UiAction, UiTree,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{HasPopup, SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole},
};
use fret_data::{
    DataStore, UiValue,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint},
    patch::MountedBlueprint,
};

use crate::common::{center, click_events, key_down};

const MAIN: &str = r#"@fret(1)
import "@fret-ui/app/components/menu.fret"
import "@fret-ui/app/components/button.fret"
import "@fret-ui/app/themes/dark.fret"
action selected(RowKey)
action inner_activated()
template Main {
    col {
        button("Before") { key: "before"; width: 100px; height: 32px }
        Menu(items: ITEMS, close_on_select: true) {
            on select(item) => emit selected(item)
            TRIGGER
        }
        button("After") { key: "after"; width: 100px; height: 32px }
    }
}
"#;

const CUSTOM: &str = r#"slot trigger {
    Button(label: "Custom opener") {
        root { width: 128px; height: 32px }
        on activate => emit inner_activated()
    }
}"#;

const CHECKABLES: &str = r#"[
    { id: "remember", label: "Remember", kind: "checkbox", default_checked: false },
    { id: "compact", label: "Compact", kind: "radio", default_checked: false, group: "view" }
]"#;

struct Scene {
    base: BaseRuntime,
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
}

impl Scene {
    fn new(trigger: &str, items: &str) -> Self {
        let mut assets = MemoryAssetProvider::default();
        let source = MAIN.replace("TRIGGER", trigger).replace("ITEMS", items);
        assets
            .insert("test.fret", AssetBytes::Shared(source.into_bytes().into()))
            .unwrap();
        for (path, bytes) in [
            (
                "@fret-ui/app/components/menu.fret",
                &include_bytes!("../../../../registries/fret-ui-app/components/menu.fret")[..],
            ),
            (
                "@fret-ui/app/components/button.fret",
                &include_bytes!("../../../../registries/fret-ui-app/components/button.fret")[..],
            ),
            (
                "@fret-ui/app/components/progress.fret",
                &include_bytes!("../../../../registries/fret-ui-app/components/progress.fret")[..],
            ),
            (
                "@fret-ui/app/components/overlay_motion.fret",
                &include_bytes!(
                    "../../../../registries/fret-ui-app/components/overlay_motion.fret"
                )[..],
            ),
            (
                "@fret-ui/app/themes/dark.fret",
                &include_bytes!("../../../../registries/fret-ui-app/themes/dark.fret")[..],
            ),
            (
                "@fret-ui/icons/index.fret",
                &include_bytes!("../../../../registries/fret-ui-icons/index.fret")[..],
            ),
        ] {
            assets.insert(path, AssetBytes::Static(bytes)).unwrap();
        }
        let LoadOutcome::Ready(blueprint) =
            load_blueprint(&mut assets, &AssetUri::new("test.fret").unwrap()).unwrap()
        else {
            panic!("expected the App menu and button assets to load");
        };
        let mut base = BaseRuntime::default();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        tree.set_reduced_motion(true);
        let mount = base
            .mount(&mut tree, &mut store, blueprint, "Main", Default::default())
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
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([480.0, 320.0])));
        self.base.sync_layout(&mut self.tree);
    }

    fn node(&self, key: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| self.tree.key(node) == Some(key))
            .unwrap()
    }

    fn panel(&self) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| self.mount.part(node) == Some("content"))
            .unwrap()
    }

    fn dispatch(&mut self, event: InputEvent) {
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        );
        self.layout();
    }

    fn click(&mut self, target: NodeId) {
        for event in click_events(center(&self.tree, target)) {
            self.dispatch(event);
        }
    }

    fn semantic_click(&mut self, target: NodeId) {
        let root = self.mount.root();
        let semantics_id = self.tree.semantics_id(target);
        let outcome = self.base.dispatch_semantic_detailed(
            &mut self.tree,
            &mut self.store,
            root,
            SeatId::PRIMARY,
            SemanticActionRequest {
                target,
                semantics_id,
                action: SemanticsActions::ACTIVATE,
                numeric: None,
            },
        );
        let fallback = !outcome.consumed_activate && self.tree.activate_semantic(root, target);
        assert!(outcome.handled || fallback);
        self.layout();
    }

    #[track_caller]
    fn assert_open(&self, target: NodeId, open: bool) {
        let panel = self.panel();
        let semantics = self.tree.semantic_node(target).unwrap();
        assert_eq!(semantics.role, SemanticsRole::Button);
        assert_eq!(semantics.has_popup, Some(HasPopup::Menu));
        assert_eq!(semantics.controls, [panel]);
        assert_eq!(semantics.flags.contains(SemanticsFlags::EXPANDED), open);
        assert_eq!(semantics.flags.contains(SemanticsFlags::COLLAPSED), !open);
        assert_eq!(self.tree.layer_open_generation(panel).is_some(), open);
        if open {
            let layer = self
                .tree
                .surface_layers(self.mount.root())
                .find(|layer| layer.root == panel)
                .unwrap();
            assert_eq!(layer.anchor, Some(target));
            assert!(layer.toggle_opener);
        }
    }

    fn actions(&mut self) -> Vec<UiAction> {
        self.store
            .publish_frame(&mut self.tree, [&mut self.mount])
            .unwrap()
            .into_actions()
            .collect()
    }
}

#[test]
fn app_menu_uses_one_trigger_for_tab_pointer_enter_and_semantic_click() {
    for (trigger, key) in [("", "menu_trigger"), (CUSTOM, "button")] {
        let mut scene = Scene::new(trigger, "[]");
        let target = scene.node(key);
        let wrapper = scene.node("menu_trigger");
        for expected in [scene.node("before"), target, scene.node("after")] {
            scene.dispatch(key_down(KeyCode::Tab));
            assert_eq!(scene.tree.focused(), Some(expected));
        }
        if target != wrapper {
            let wrapper = scene.tree.semantic_node(wrapper).unwrap();
            assert!(wrapper.controls.is_empty());
            assert_eq!(wrapper.has_popup, None);
            assert!(
                !wrapper
                    .flags
                    .intersects(SemanticsFlags::COLLAPSED | SemanticsFlags::EXPANDED)
            );
        }
        scene.assert_open(target, false);
        for open in [true, false] {
            scene.click(target);
            scene.assert_open(target, open);
        }
        assert!(scene.tree.set_focus_in(scene.mount.root(), target));
        for open in [true, false] {
            scene.dispatch(key_down(KeyCode::Enter));
            scene.assert_open(target, open);
        }
        for open in [true, false] {
            scene.semantic_click(target);
            scene.assert_open(target, open);
        }
        assert!(scene.actions().is_empty());
    }
}

#[test]
fn app_menu_escape_restores_focus_to_the_slotted_button() {
    let mut scene = Scene::new(CUSTOM, r#"[{ id: "open", label: "Open" }]"#);
    let target = scene.node("button");
    assert!(
        scene
            .tree
            .set_focus_in(scene.mount.root(), scene.node("before"))
    );
    scene.semantic_click(target);
    scene.assert_open(target, true);
    assert_eq!(scene.tree.focused(), Some(scene.node("menu_option")));
    scene.dispatch(key_down(KeyCode::Escape));
    scene.assert_open(target, false);
    assert_eq!(scene.tree.focused(), Some(target));
}

#[test]
fn app_menu_checkables_emit_one_public_select_even_when_acceptance_closes_the_menu() {
    for (entry, expected_id) in [("menu_check", "remember"), ("menu_radio", "compact")] {
        for source in [
            ChangeSource::Mouse,
            ChangeSource::Keyboard,
            ChangeSource::Programmatic,
        ] {
            let mut scene = Scene::new("", CHECKABLES);
            let menu_trigger = scene.node("menu_trigger");
            let item = if entry == "menu_check" {
                scene.node(entry)
            } else {
                scene
                    .mount
                    .live_nodes()
                    .find(|&node| scene.mount.tag(node) == Some("menu_item_radio"))
                    .unwrap()
            };
            scene.click(menu_trigger);
            scene.assert_open(menu_trigger, true);
            assert!(scene.actions().is_empty());
            match source {
                ChangeSource::Mouse => scene.click(item),
                ChangeSource::Keyboard => {
                    assert!(scene.tree.set_focus_in(scene.mount.root(), item));
                    scene.dispatch(key_down(KeyCode::Enter));
                }
                ChangeSource::Programmatic => scene.semantic_click(item),
                _ => unreachable!(),
            }
            let control = scene.base.control(item).unwrap();
            assert_eq!(
                scene.base.state(control).unwrap().accepted_value(),
                &UiValue::Bool(true)
            );
            scene.assert_open(menu_trigger, false);
            let actions = scene.actions();
            let [
                UiAction::Trigger {
                    action,
                    payload,
                    source_kind,
                    ..
                },
            ] = actions.as_slice()
            else {
                panic!("{entry} via {source:?}: expected one public select, got {actions:?}");
            };
            assert_eq!(
                scene.store.action_interner().resolve(*action),
                Some("selected")
            );
            assert_eq!(
                payload.as_ref().and_then(UiValue::as_str),
                Some(expected_id)
            );
            assert_eq!(*source_kind, source);
        }
    }
}
