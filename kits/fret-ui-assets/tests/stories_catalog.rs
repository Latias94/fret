#![cfg(feature = "manifest-json")]

use std::{collections::BTreeSet, time::Duration};

use fret_core::{
    SeatId, UiAction,
    layout::ViewportMetrics,
    semantics::{SemanticsFlags, SemanticsRole},
};
use fret_data::{
    DataStore, SurfaceEnvironment, UiBlueprint, UiValue,
    asset::{AssetProvider, AssetStatus},
    parse_blueprint,
    patch::MountOptions,
};
use fret_syntax::ast::{self, AstNode};
use fret_test::{Finder, FretTester};
use fret_tooling::{
    standard_descriptor_catalog, standard_tags,
    stories::{STORY_ENTRY, Story, StoryCatalog, StoryMotion},
};
use fret_ui_assets::BuiltinAssetProvider;

#[path = "fixtures/packages.rs"]
mod package_fixtures;

fn load(story: &Story<'_>) -> UiBlueprint {
    let project = package_fixtures::project(story.uri.as_str(), |_| None);
    let entry = project.entry_source().unwrap();
    assert_eq!(entry.uri(), story.uri.as_str());
    assert_eq!(entry.text(), story.source);
    package_fixtures::blueprint(&project)
}

fn mount(blueprint: UiBlueprint, story: &Story<'_>) -> FretTester {
    let mut store = DataStore::new();
    if let Some(fixture) = story.header.fixture {
        fixture.seed(&mut store);
    }
    let [width, height] = story.header.viewport.map(|dimension| dimension as f32);
    let input_roles = if story.header.id == "game.hud-kit-suite" {
        vec![("player_two".into(), SeatId(1))]
    } else {
        Vec::new()
    };
    let mut ui = FretTester::mount_with_options(
        blueprint,
        STORY_ENTRY,
        (width, height),
        &standard_tags(),
        store,
        MountOptions {
            input_roles,
            ..MountOptions::default()
        },
    )
    .unwrap_or_else(|error| panic!("{}: {error}", story.uri));
    ui.set_screen_overlay(true);
    if let Some(rows) = story
        .header
        .fixture
        .and_then(|fixture| fixture.outliner_rows_by_key())
    {
        let outline = ui.tree.find_by_key(ui.root(), "outline").unwrap();
        let control = ui.base.control(outline).unwrap();
        ui.with_mount(|tree, store, controls, _| {
            controls
                .set_tree_view_rows_by_key(tree, store, control, rows)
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
    let mut provider = BuiltinAssetProvider::new();
    let catalog = StoryCatalog::discover(provider.story_sources()).unwrap();
    let mut missing = BTreeSet::new();
    for (package, namespace, prefix) in [
        ("@fret_ui/app", "app", "src/components/"),
        ("@fret_ui/studio", "studio", "src/components/"),
        ("@fret_ui/game", "game", "src/components/"),
        ("@fret_ui/hud_recipes", "hud", "src/"),
    ] {
        let package = provider
            .manifest()
            .packages
            .iter()
            .find(|entry| entry.package_id == package)
            .unwrap();
        for asset in &package.assets {
            let relative = asset
                .uri
                .strip_prefix(&package.package_id)
                .unwrap()
                .trim_start_matches('/');
            if !relative.starts_with(prefix) || !relative.ends_with(".fret") {
                continue;
            }
            let AssetStatus::Ready { bytes, .. } = provider.fetch(&asset.uri) else {
                panic!("missing {}", asset.uri);
            };
            let syntax = fret_syntax::parse_bytes(bytes.as_ref()).unwrap();
            for component in syntax.root().children().filter_map(ast::Component::cast) {
                if !component.syntax().text().starts_with("export component ") {
                    continue;
                }
                let name = component.name().unwrap();
                let symbol = format!("{namespace}::{}", name.syntax().text());
                if catalog.for_symbol(&symbol).next().is_none() {
                    missing.insert((asset.uri.clone(), symbol));
                }
            }
        }
    }
    assert!(missing.is_empty(), "missing catalog coverage: {missing:#?}");
}

#[test]
fn every_catalog_story_compiles_mounts_and_uses_its_exact_source() {
    let provider = BuiltinAssetProvider::new();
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
        let blueprint = load(story);
        let mut ui = mount(blueprint.clone(), story);
        if ui.draw_list().commands().is_empty() {
            // An entering surface can start fully transparent.
            ui.pump_until_settled()
                .unwrap_or_else(|error| panic!("{}: {error}", story.uri));
        }
        assert!(story.snippet().starts_with("export component Story()"));
        let snapshot = ui.snapshot();
        fret_test::check_a11y_invariants(&snapshot).unwrap_or_else(|errors| {
            let mount = ui.mounted().unwrap();
            let sources: Vec<_> = snapshot
                .nodes
                .iter()
                .filter(|node| {
                    let prefix = format!("{:?} ", node.id);
                    errors.iter().any(|error| error.starts_with(&prefix))
                })
                .filter_map(|node| {
                    let span = mount.source_span(node.id)?;
                    let source = blueprint.source_snapshot(span.file_id)?;
                    let text = std::str::from_utf8(source.bytes()).ok()?;
                    Some((
                        node.id,
                        source.uri(),
                        text.get(span.start..span.start + span.len),
                    ))
                })
                .collect();
            panic!("{}: {errors:#?}\nSources: {sources:#?}", story.uri);
        });
        assert!(!ui.draw_list().commands().is_empty(), "{}", story.uri);
    }
}

#[test]
fn controls_story_drags_the_range_and_switches_palettes() {
    let provider = BuiltinAssetProvider::new();
    let catalog = StoryCatalog::discover(provider.story_sources()).unwrap();
    let story = catalog.get("app.controls").unwrap();
    let source = r#"@fret(1)
import "@fret_ui/stories/app/controls.fret" as controls
import { light, dark, high_contrast } from "@fret_ui/app/core.fret"
export component Story() {
    state dark_palette: Bool = false
    col(key: "story_scope", w: 100%, h: 100%)
        @theme(apply: $env.prefers_high_contrast ? high_contrast : (dark_palette ? dark : light)) {
        controls::Story()
    }
}
"#;
    let mut ui = mount(package_fixtures::fixture(source), story);
    let scope = ui.tree.find_by_key(ui.root(), "story_scope").unwrap();
    let [controls] = ui.tree.children(scope) else {
        panic!("expected the controls story inside its theme scope");
    };
    let controls = *controls;
    let track = package_fixtures::part(&ui, "track");
    let rail = ui.tree.children(track)[0];
    let thumb = Finder::Label("Minimum").and(Finder::Role(SemanticsRole::Slider));
    let [lower] = thumb.find(&ui.snapshot())[..] else {
        panic!("expected one minimum slider thumb");
    };
    let before = ui.tree.bounds(lower).unwrap();
    ui.drag(&thumb, [80.0, 0.0], true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.tree.bounds(lower).unwrap().x > before.x);
    let range = ui
        .mounted()
        .unwrap()
        .state_path(Some(controls), "range")
        .unwrap();
    let range = ui.store.get(range).unwrap().as_list().unwrap();
    assert!(range[0].as_f64().unwrap() > 25.0);
    assert_eq!(range[1].as_f64(), Some(75.0));

    let root = ui.root();
    let dark_palette = ui
        .mounted()
        .unwrap()
        .state_path(None, "dark_palette")
        .unwrap();
    let viewport = ViewportMetrics::new(story.header.viewport.map(|length| length as f32).into());
    let mut environment = SurfaceEnvironment::new(viewport, 1.0, 1.0);
    let mut colors = Vec::new();
    for (theme, dark, high_contrast) in [
        ("light", false, false),
        ("dark", true, false),
        ("high_contrast", true, true),
    ] {
        let _ = ui.store.set(dark_palette, UiValue::Bool(dark));
        environment.high_contrast = high_contrast;
        ui.store
            .set_surface_environment(&ui.tree, root, environment);
        ui.pump(Duration::ZERO).unwrap();
        let color = ui.tree.style(rail).unwrap().background;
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
    let provider = BuiltinAssetProvider::new();
    let catalog = StoryCatalog::discover(provider.story_sources()).unwrap();
    let story = catalog.get("app.workspace").unwrap();
    let mut ui = mount(load(story), story);
    let fixture = story.header.fixture.unwrap();
    let page = ui.tree.find_by_key(ui.root(), "workspace_page").unwrap();
    let open = ui
        .mounted()
        .unwrap()
        .state_path(Some(page), "export_open")
        .unwrap();
    let button = |label| Finder::Label(label).and(Finder::Role(SemanticsRole::Button));
    for (finder, name, is_open) in [
        (button("Export project…"), "gallery.export", true),
        (button("Cancel"), "gallery.export.cancel", false),
        (button("Export project…"), "gallery.export", true),
        (button("Export"), "gallery.export.confirm", false),
    ] {
        let (action, payload) = trigger(&mut ui, finder);
        assert_eq!(ui.store.action_interner().resolve(action), Some(name));
        ui.with_mount(|_, store, _, mount| {
            fixture.apply_action_at(store, action, payload.as_ref(), |_, name| {
                mount.state_path(Some(page), name)
            });
        })
        .unwrap();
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
    let mut ui = mount(load(story), story);
    let mut motion = StoryMotion::default();
    let (action, payload) = trigger(&mut ui, button("Play"));
    let name = ui.store.action_interner().resolve(action).unwrap();
    assert_eq!(name, "gallery.motion.play");
    assert!(payload.is_none());
    motion.apply_action(name, "");
    assert!(motion.playing());
    motion.advance(25.0);
    motion.publish(&mut ui.store);
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(button("Pause").find(&ui.snapshot()).len(), 1);
    let (action, payload) = trigger(
        &mut ui,
        Finder::Label("75 ms").and(Finder::Role(SemanticsRole::Button)),
    );
    let name = ui.store.action_interner().resolve(action).unwrap();
    assert_eq!(name, "gallery.motion.sample");
    motion.apply_action(name, payload.as_ref().and_then(UiValue::as_str).unwrap());
    motion.publish(&mut ui.store);
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(button("Play").find(&ui.snapshot()).len(), 1);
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
            use fret_a11y::accesskit::{Toggled, TreeId};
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
                .node_by_tree_local_id(bridge.published_id(*id).unwrap(), TreeId::ROOT)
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
    let provider = BuiltinAssetProvider::new();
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
        let mut official = mount(load(story), story);
        let minimal = format!(
            r#"@fret(1)
export component Story() wraps headless::{controller} {{
    state {path}: {value_type} = false
    frame(key: "alternate_trigger", w: 236px, h: 48px, a11y_label: "{label}", value <=> {path})
        as part trigger
}}
"#,
            controller = if control == "switch" {
                "Switch"
            } else {
                "Checkbox"
            },
            value_type = if control == "switch" { "Bool" } else { "Bool?" },
        );
        let mut independent = mount(parse_blueprint(&minimal).unwrap(), story);
        let finder = Finder::Label(label).and(Finder::Role(role));
        replay_toggle(&mut official, finder, path, role);
        replay_toggle(
            &mut independent,
            Finder::Key("alternate_trigger"),
            path,
            role,
        );
    }
}
