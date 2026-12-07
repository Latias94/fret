#![cfg(feature = "manifest-json")]

use std::{collections::BTreeSet, fs, path::Path, time::Duration};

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
use fret_tooling::{
    standard_descriptor_catalog, standard_tags,
    stories::{STORY_ENTRY, Story, StoryCatalog, StoryMotion},
};
use fret_ui_assets::BuiltinAssetProvider;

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
    let mut ui = FretTester::mount_with_store(
        blueprint,
        STORY_ENTRY,
        (width, height),
        &standard_tags(),
        store,
    )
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
fn standard_registration_matches_the_optional_kit_runtime_contracts() {
    let tags = standard_tags();
    let catalog = standard_descriptor_catalog();
    for (package, runtime) in [
        ("fret-datetime", fret_datetime::mount::DATETIME_TAGS),
        ("fret-game", fret_game::mount::GAME_TAGS),
        ("fret-graph", &[fret_graph::GRAPH_CANVAS_TAG][..]),
        ("fret-timeline", fret_timeline::TIMELINE_TAGS),
    ] {
        for spec in runtime {
            let registration = tags.iter().find(|tag| tag.tag == spec.tag).unwrap();
            assert!(
                registration.is_compatible_with(spec),
                "{package}::{}",
                spec.tag
            );
            catalog.validate_runtime(spec, package).unwrap();
        }
    }
}

#[test]
fn every_exported_component_has_a_runnable_catalog_story() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../registries");
    let mut missing = BTreeSet::new();
    for (package, folder, prefix) in [
        ("app", "fret-ui-app/components", "components/"),
        ("studio", "fret-ui-studio/components", "components/"),
        ("game", "fret-ui-game/components", "components/"),
        ("hud", "recipes/hud", ""),
    ] {
        for file in fs::read_dir(root.join(folder)).unwrap() {
            let path = file.unwrap().path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("fret") {
                continue;
            }
            let source = fs::read_to_string(&path).unwrap();
            let blueprint = parse_blueprint(&source)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            let uri = format!(
                "@fret-ui/{package}/{prefix}{}",
                path.file_name().unwrap().to_str().unwrap()
            );
            for template in blueprint
                .declarations
                .iter()
                .filter(|node| node.tag == "template" && node.exported)
            {
                let name = template.arg(0).and_then(|entry| entry.as_str()).unwrap();
                missing.insert((uri.clone(), format!("{package}::{name}")));
            }
        }
    }

    let mut provider = BuiltinAssetProvider::new();
    let catalog = StoryCatalog::discover(provider.story_sources()).unwrap();
    for story in catalog.iter() {
        let blueprint = load(&mut provider, story);
        let ui = mount(blueprint.clone(), story);
        let manifest = ui
            .mounted()
            .unwrap()
            .module()
            .manifest(STORY_ENTRY)
            .unwrap();
        missing.retain(|(uri, symbol)| {
            let (package, name) = symbol.split_once("::").unwrap();
            let listed = story.header.symbols.iter().any(|candidate| {
                candidate == symbol
                    || candidate == name && story.uri.rel_path().starts_with(package)
            });
            !listed
                || !manifest.templates.iter().any(|entry| {
                    entry.name.rsplit("::").next() == Some(name)
                        && blueprint
                            .source_snapshot(entry.span.file_id)
                            .and_then(|source| source.uri())
                            .is_some_and(|source| source.as_str() == uri)
                })
        });
    }
    assert!(missing.is_empty(), "missing catalog coverage: {missing:#?}");
}

#[test]
fn every_catalog_story_compiles_mounts_and_uses_its_exact_source() {
    let mut provider = BuiltinAssetProvider::new();
    let catalog = StoryCatalog::discover(provider.story_sources()).unwrap();
    for id in [
        "app.workspace",
        "app.craft",
        "app.collections",
        "app.pin-input",
        "app.tag-input",
        "game.pause-menu",
        "game.tactical-hud",
        "game.transition-curtain",
        "studio.inspector-scale",
        "studio.vector-scrub",
        "studio.workspace",
    ] {
        assert!(catalog.get(id).is_some(), "missing {id}");
    }
    for story in catalog.iter() {
        let mut ui = mount(load(&mut provider, story), story);
        if ui.draw_list().commands().is_empty() {
            // An entering surface can start fully transparent.
            ui.pump_until_settled()
                .unwrap_or_else(|error| panic!("{}: {error}", story.uri));
        }
        assert!(story.snippet().starts_with("export template Story"));
        let snapshot = ui.snapshot();
        fret_test::check_a11y_invariants(&snapshot)
            .unwrap_or_else(|errors| panic!("{}: {errors:#?}", story.uri));
        assert!(!ui.draw_list().commands().is_empty(), "{}", story.uri);
    }
}

#[test]
fn controls_story_drags_the_range_and_switches_palettes() {
    let mut provider = BuiltinAssetProvider::new();
    let catalog = StoryCatalog::discover(provider.story_sources()).unwrap();
    let story = catalog.get("app.controls").unwrap();
    let mut ui = mount(load(&mut provider, story), story);
    let track = ui.tree.find_by_key(ui.root(), "slider_track").unwrap();
    let lower = ui.tree.find_by_key(track, "slider_thumb").unwrap();
    let before = ui.tree.bounds(lower).unwrap();
    ui.drag(&Finder::Key("slider_thumb"), [80.0, 0.0], true)
        .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.tree.bounds(lower).unwrap().x > before.x);
    let range = ui.mounted().unwrap().namespace().qualify("range");
    let range = ui
        .store
        .get(ui.store.find_path(&range).unwrap())
        .unwrap()
        .as_list()
        .unwrap();
    assert!(range[0].as_f64().unwrap() > 25.0);
    assert_eq!(range[1].as_f64(), Some(75.0));

    let mut colors = Vec::new();
    for theme in ["light", "dark", "high_contrast"] {
        ui.with_mount(|tree, store, _, mount| mount.set_themes(tree, store, [theme.into()]))
            .unwrap()
            .unwrap();
        ui.pump(Duration::ZERO).unwrap();
        let color = ui.tree.style(track).unwrap().background;
        assert!(
            !colors.contains(&color),
            "{theme} should repaint the slider track"
        );
        colors.push(color);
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
        .unwrap_or_else(|| {
            let node = finder.find(&ui.snapshot())[0];
            let mounted = ui.mounted().unwrap();
            panic!(
                "no action for {finder:?} on {node:?}; bounds {:?}; press {:?}; click {:?}",
                ui.tree.visual_bounds(node),
                mounted.event_route(&ui.tree, node, &fret_core::EventKind::named("press")),
                mounted.event_route(&ui.tree, node, &fret_core::EventKind::Click),
            );
        })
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
        (Finder::Key("dialog_cancel"), "gallery.export.cancel", false),
        (launch(), "gallery.export", true),
        (
            Finder::Key("dialog_confirm"),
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
        let mount = ui.mounted().unwrap();
        let state = mount
            .write_binding(*id, "value")
            .or_else(|| {
                ui.tree
                    .parent(*id)
                    .and_then(|parent| mount.write_binding(parent, "value"))
            })
            .unwrap_or_else(|| panic!("missing writable toggle route for {path}"))
            .path;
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
            r#"@fret(1)
state {path}: Bool = false
export template Story {{
    {control} {{
        value <=> {path}
        box &alternate_trigger @part(trigger) {{
            key: "alternate_trigger"
            width: 236px
            height: 48px
            aria-label: "{label}"
        }}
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
            Finder::Key("alternate_trigger"),
            path,
            role,
        );
    }
}
