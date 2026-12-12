use std::{fs, path::Path};

use fret_base::{BaseRuntime, PartId, UiSurfaceRuntime};
use fret_core::{
    ChangeSource, InputEvent, KeyCode, NodeId, SeatId, UiAction, UiTree,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{HasPopup, SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole},
};
use fret_data::{DataStore, UiBlueprint, UiValue, frame::SurfaceFrame, patch::MountedBlueprint};

use crate::common::{center, click_events, key_down};

const MANIFEST: &str = r#"
[package]
name = "menu_trigger_test"
version = "1.0.0"
role = "app"
entry = "src/main.fret"

[dependencies]
"@fret_ui/app" = { path = "../registries/fret-ui-app" }
"#;

const MAIN: &str = r#"@fret(1)
import { Menu } from "@fret_ui/app/components/menu.fret"
action selected(RowKey)
action inner_activated()
component TestTrigger() wraps headless::Button {
    row(w: 128px, h: 32px, a11y_label: "Custom opener") as part trigger {
        on press => emit inner_activated()
        text("Custom opener", selectable: false)
    }
}
export component Main() {
    col {
        button(key: "before", w: 100px, h: 32px) { text("Before") }
        Menu(key: "menu", items: ITEMS, close_on_select: true) {
            on select(key) => emit selected(key)
            TRIGGER
        }
        button(key: "after", w: 100px, h: 32px) { text("After") }
    }
}
"#;

const CUSTOM: &str = r#"fill trigger {
    TestTrigger()
}"#;

const CHECKABLES: &str = r#"[
    { id: 1u64, label: "Remember", kind: "checkbox", default_checked: false },
    { id: 2u64, label: "Compact", kind: "radio", default_checked: false, group: "view" }
]"#;

pub(super) fn collect_files(workspace: &Path, dir: &str, files: &mut Vec<(String, Vec<u8>)>) {
    for entry in fs::read_dir(workspace.join(dir)).unwrap() {
        let entry = entry.unwrap();
        let name = format!("{dir}/{}", entry.file_name().to_str().unwrap());
        if entry.file_type().unwrap().is_dir() {
            collect_files(workspace, &name, files);
        } else if name.ends_with(".fret")
            || name.ends_with(".ftl")
            || name.ends_with(".svg")
            || name.ends_with(".ttf")
            || name.ends_with(".wav")
            || name.ends_with("/fret.toml")
        {
            files.push((name, fs::read(entry.path()).unwrap()));
        }
    }
}

fn app_menu(source: String) -> UiBlueprint {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = vec![
        ("test/fret.toml".into(), MANIFEST.as_bytes().to_vec()),
        ("test/src/main.fret".into(), source.into_bytes()),
    ];
    for package in ["registries/fret-ui-app", "registries/fret-ui-icons"] {
        collect_files(&workspace, package, &mut files);
    }
    files[2..].sort_unstable_by(|left, right| left.0.cmp(&right.0));
    UiBlueprint::from_package_files("test", files).unwrap()
}

struct Scene {
    base: BaseRuntime,
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
    actions: Vec<UiAction>,
}

impl Scene {
    fn new(trigger: &str, items: &str) -> Self {
        let blueprint = app_menu(MAIN.replace("TRIGGER", trigger).replace("ITEMS", items));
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
            actions: Vec::new(),
        };
        scene.layout();
        scene
    }

    fn layout(&mut self) {
        let batch = UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text: &mut Default::default(),
                paint_cache: &mut Default::default(),
                draw_list: &mut Default::default(),
            },
            &mut self.base,
        )
        .publish([&mut self.mount], |_, _, _, _| {})
        .unwrap();
        self.actions.extend(batch.into_actions());
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([480.0, 320.0])));
        self.base.sync_layout(&mut self.tree);
    }

    fn node(&self, key: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| {
                self.mount
                    .active_prop(&self.store, node, "key")
                    .as_ref()
                    .and_then(UiValue::as_str)
                    == Some(key)
            })
            .unwrap()
    }

    fn labelled(&self, label: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| {
                self.tree.is_available(node)
                    && self.tree.authored_semantics(node).is_some_and(|semantics| {
                        semantics.label.as_deref() == Some(label)
                            && self.mount.part(node) != Some("content")
                    })
            })
            .unwrap_or_else(|| panic!("missing authored label {label}"))
    }

    fn panel(&self) -> NodeId {
        let menu = self.base.control(self.node("menu")).unwrap();
        self.base
            .state(menu)
            .unwrap()
            .part(PartId("content"))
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
        assert_eq!(
            semantics.flags.contains(SemanticsFlags::EXPANDED),
            open,
            "popup semantics at {target:?}"
        );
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
        std::mem::take(&mut self.actions)
    }
}

#[test]
fn app_menu_uses_one_trigger_for_tab_pointer_enter_and_semantic_click() {
    for (trigger, label) in [("", "Open menu"), (CUSTOM, "Custom opener")] {
        let mut scene = Scene::new(trigger, "[]");
        let target = scene.labelled(label);
        let wrapper = scene.labelled("Open menu");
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
    let mut scene = Scene::new(CUSTOM, r#"[{ id: 1u64, label: "Open" }]"#);
    let target = scene.labelled("Custom opener");
    assert!(
        scene
            .tree
            .set_focus_in(scene.mount.root(), scene.node("before"))
    );
    scene.semantic_click(target);
    scene.assert_open(target, true);
    assert_eq!(scene.tree.focused(), Some(scene.labelled("Open")));
    scene.dispatch(key_down(KeyCode::Escape));
    scene.assert_open(target, false);
    assert_eq!(scene.tree.focused(), Some(target));
}

#[test]
fn app_menu_checkables_emit_one_public_select_even_when_acceptance_closes_the_menu() {
    for (entry, expected_id) in [("Remember", 1), ("Compact", 2)] {
        for source in [
            ChangeSource::Mouse,
            ChangeSource::Keyboard,
            ChangeSource::Programmatic,
        ] {
            let mut scene = Scene::new("", CHECKABLES);
            let menu_trigger = scene.labelled("Open menu");
            scene.click(menu_trigger);
            scene.assert_open(menu_trigger, true);
            let item = scene.labelled(entry);
            assert_eq!(
                scene
                    .mount
                    .active_prop(&scene.store, item, "close_on_select"),
                Some(UiValue::Bool(true)),
                "{entry} via {source:?}"
            );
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
                &UiValue::Bool(true),
                "{entry} via {source:?}"
            );
            // Accepting the check queues the menu's close write for the next publication.
            scene.layout();
            let actions = scene.actions();
            scene.assert_open(menu_trigger, false);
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
                payload.as_ref().and_then(UiValue::as_u64),
                Some(expected_id)
            );
            assert_eq!(*source_kind, source);
        }
    }
}
