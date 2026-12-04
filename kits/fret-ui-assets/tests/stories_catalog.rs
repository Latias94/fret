use std::time::Duration;

use fret_core::{
    UiAction,
    semantics::{SemanticsFlags, SemanticsRole},
};
use fret_data::{
    DataStore, UiBlueprint, UiValue,
    asset::{LoadOutcome, load_blueprint},
    parse_blueprint,
};
use fret_test::{Finder, FretTester};
use fret_ui_assets::BuiltinAssetProvider;

#[allow(dead_code)]
#[path = "../../fret-tooling/src/stories.rs"]
mod stories;

use stories::{STORY_ENTRY, Story, StoryCatalog, StoryMotion};

fn load(provider: &mut BuiltinAssetProvider, story: &Story<'_>) -> UiBlueprint {
    let LoadOutcome::Ready(blueprint) = load_blueprint(provider, &story.uri).unwrap() else {
        panic!("pending embedded story {}", story.uri);
    };
    let snapshot = blueprint.source_snapshot(0).unwrap();
    assert_eq!(snapshot.uri(), Some(&story.uri));
    assert_eq!(snapshot.bytes(), story.source.as_bytes());
    blueprint
}

fn mount(blueprint: UiBlueprint, story: &Story<'_>) -> FretTester {
    let mut store = DataStore::new();
    if let Some(fixture) = story.header.fixture {
        fixture.seed(&mut store);
    }
    let [width, height] = story.header.viewport.map(|dimension| dimension as f32);
    let tags = [
        fret_base::CONTROL_TAGS,
        &[fret_table::DATA_TABLE_TAG, fret_grid::DATA_GRID_TAG],
    ]
    .concat();
    let mut ui =
        FretTester::mount_with_store(blueprint, STORY_ENTRY, (width, height), &tags, store)
            .unwrap_or_else(|error| panic!("{}: {error}", story.uri));
    ui.set_screen_overlay(true);
    if let Some(rows) = story
        .header
        .fixture
        .and_then(|fixture| fixture.outliner_rows())
    {
        let outline = ui.tree.find_by_key(ui.root(), "outline").unwrap();
        let control = ui.base.control(outline).unwrap();
        ui.with_mount(|tree, store, controls, mounted| {
            controls
                .set_tree_view_skin(
                    tree,
                    store,
                    mounted,
                    control,
                    fret_base::TreeViewSkin::new(mounted.module().clone(), "TreeOutlinerRow", 16),
                )
                .unwrap();
            controls
                .set_tree_view_rows(tree, store, control, rows)
                .unwrap();
        })
        .unwrap();
    }
    ui.pump(Duration::ZERO).unwrap();
    ui
}

#[test]
fn every_catalog_story_compiles_mounts_and_uses_its_exact_source() {
    let mut provider = BuiltinAssetProvider::new();
    let catalog = StoryCatalog::discover(provider.story_sources()).unwrap();
    for id in [
        "app.workspace",
        "app.craft",
        "app.collections",
        "studio.workspace",
    ] {
        assert!(catalog.get(id).is_some(), "missing {id}");
    }
    for story in catalog.iter() {
        let ui = mount(load(&mut provider, story), story);
        assert!(story.snippet().starts_with("export template Story"));
        assert!(
            fret_test::check_a11y_invariants(&ui.snapshot()).is_ok(),
            "{}",
            story.uri
        );
        assert!(!ui.draw_list().commands().is_empty(), "{}", story.uri);
    }
}

fn trigger(ui: &mut FretTester, finder: Finder<'_>) -> (fret_core::ActionId, Option<UiValue>) {
    ui.click(&finder, true).unwrap();
    ui.take_output()
        .actions
        .into_iter()
        .find_map(|action| match action {
            UiAction::Trigger {
                action, payload, ..
            } => Some((action, payload)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no action for {finder:?}"))
}

#[test]
fn replays_export_modal_and_craft_motion_with_only_story_fixtures() {
    let mut provider = BuiltinAssetProvider::new();
    let catalog = StoryCatalog::discover(provider.story_sources()).unwrap();
    let story = catalog.get("app.workspace").unwrap();
    let mut ui = mount(load(&mut provider, story), story);
    let fixture = story.header.fixture.unwrap();
    let namespace = ui.mounted().unwrap().namespace().clone();
    let open = ui
        .store
        .find_path(&namespace.qualify("export_open"))
        .unwrap();
    let launch = || Finder::Label("Export project…").and(Finder::Role(SemanticsRole::Button));
    for (finder, name, is_open) in [
        (launch(), "gallery.export", true),
        (Finder::Key("dialog-cancel"), "gallery.export.cancel", false),
        (launch(), "gallery.export", true),
        (
            Finder::Key("dialog-confirm"),
            "gallery.export.confirm",
            false,
        ),
    ] {
        let (action, payload) = trigger(&mut ui, finder);
        assert_eq!(ui.store.action_interner().resolve(action), Some(name));
        fixture.apply_action(&mut ui.store, &namespace, "", action, payload.as_ref());
        ui.pump(Duration::from_millis(240)).unwrap();
        assert_eq!(ui.store.get(open), Some(&UiValue::Bool(is_open)));
        assert_eq!(
            ui.tree
                .surface_layers(ui.root())
                .any(|layer| layer.kind == fret_core::behaviors::LayerKind::Modal),
            is_open
        );
    }

    let story = catalog.get("app.craft").unwrap();
    let mut ui = mount(load(&mut provider, story), story);
    let mut motion = StoryMotion::default();
    motion.apply_action("gallery.motion.play", "");
    assert!(motion.playing());
    motion.advance(25.0);
    let (action, payload) = trigger(
        &mut ui,
        Finder::Label("75 ms").and(Finder::Role(SemanticsRole::Button)),
    );
    let name = ui.store.action_interner().resolve(action).unwrap();
    assert_eq!(name, "gallery.motion.sample");
    motion.apply_action(name, payload.as_ref().and_then(UiValue::as_str).unwrap());
    motion.publish(&mut ui.store);
    ui.pump(Duration::ZERO).unwrap();
    for (path, value) in [
        ("showcase.motion_ms", UiValue::I64(75)),
        ("showcase.motion_progress", UiValue::F64(0.31640625)),
        ("showcase.motion_playing", UiValue::Bool(false)),
    ] {
        assert_eq!(
            ui.store.get(ui.store.find_path(path).unwrap()),
            Some(&value)
        );
    }
}

fn replay_toggle(ui: &mut FretTester, finder: Finder<'_>, path: &str, role: SemanticsRole) {
    for (step, checked) in [false, true, false].into_iter().enumerate() {
        let snapshot = ui.snapshot();
        let nodes = finder.find(&snapshot);
        let [id] = nodes.as_slice() else {
            panic!("expected one trigger for {finder:?}, got {nodes:?}");
        };
        let semantic = &snapshot
            .nodes
            .iter()
            .find(|node| node.id == *id)
            .unwrap()
            .semantics;
        assert_eq!(semantic.flags.contains(SemanticsFlags::CHECKED), checked);
        assert_eq!(semantic.role, role);
        #[cfg(not(target_arch = "wasm32"))]
        {
            use fret_a11y::accesskit::{NodeId, Toggled, TreeId};
            let mut bridge = fret_a11y::Accessibility::default();
            bridge.set_active(true);
            let update = bridge
                .update(
                    &ui.tree,
                    ui.root(),
                    &mut fret_core::text::TextLayoutCache::new(),
                    fret_a11y::GraftTarget {
                        tree_id: TreeId::ROOT,
                        scale: 1.0,
                    },
                )
                .pop()
                .unwrap();
            let tree = accesskit_consumer::Tree::new(update, true);
            let native = tree
                .state()
                .node_by_tree_local_id(NodeId(ui.tree.semantics_id(*id)), TreeId::ROOT)
                .unwrap();
            assert_eq!(
                native.data().toggled(),
                Some(if checked {
                    Toggled::True
                } else {
                    Toggled::False
                })
            );
        }
        let state = ui
            .store
            .find_path(&ui.mounted().unwrap().namespace().qualify(path))
            .unwrap();
        assert_eq!(ui.store.get(state), Some(&UiValue::Bool(checked)));
        if step == 2 {
            break;
        }
        ui.click(&finder, true).unwrap();
        let output = ui.take_output();
        if ui.store.get(state) == Some(&UiValue::Bool(checked)) {
            let action = output.actions.iter().find(|action| matches!(action, UiAction::SetPath { path, phase: fret_core::EditPhase::Commit, .. } if *path == state)).expect("a committed toggle write");
            let value = UiValue::Bool(!checked);
            assert!(ui.store.set(state, value.clone()));
            let revision = ui.store.revision(state).unwrap();
            ui.acknowledge_base_write(
                action,
                fret_base::WriteOutcome::Accepted {
                    canonical: value,
                    revision,
                },
            );
        }
        ui.pump(Duration::from_millis(16)).unwrap();
    }
}

#[test]
fn replays_workspace_checkbox_and_craft_switch_with_independent_skins() {
    let mut provider = BuiltinAssetProvider::new();
    let catalog = StoryCatalog::discover(provider.story_sources()).unwrap();
    for (id, label, path, role, control) in [
        (
            "app.workspace",
            "Show grid",
            "show_grid",
            SemanticsRole::CheckBox,
            "checkbox",
        ),
        (
            "app.craft",
            "Show transfer activity",
            "transfer_active",
            SemanticsRole::Switch,
            "switch",
        ),
    ] {
        let story = catalog.get(id).unwrap();
        let mut official = mount(load(&mut provider, story), story);
        let minimal = format!(
            r#"state {path} #false
export template Story {{
    {control} bind:value="{{{path}}}" {{
        box id=alternate-trigger part=trigger width=236 height=48 aria-label="{label}"
    }}
}}
"#
        );
        let mut independent = mount(parse_blueprint(&minimal).unwrap(), story);
        let finder = if control == "switch" {
            Finder::Key("switch")
        } else {
            Finder::Key("checkbox")
        };
        replay_toggle(&mut official, finder, path, role);
        replay_toggle(
            &mut independent,
            Finder::Key("alternate-trigger"),
            path,
            role,
        );
    }
}
