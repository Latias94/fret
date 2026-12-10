use std::{sync::Arc, time::Duration};

use fret_core::{
    NodeId, NodeKind, UiTree,
    layout::{Direction, Length, ViewportMetrics},
    semantics::{AriaCurrent, SemanticsRole},
    text::Blob,
};
use fret_data::{
    ColorScheme, DataStore, SurfaceEnvironment, UiBlueprint, UiValue,
    asset::{
        AssetBytes, AssetProvider, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        load_blueprint,
    },
};
use fret_render::{Color, Rect};
use fret_test::{Finder, FretTester, golden::CpuGoldenRenderer};
use fret_ui_assets::{AssetKind, BuiltinAssetProvider};

const PACKAGE: &str = "@fret-ui/game";
const GAME_FIXTURE: &[u8] = br#"@fret(1)
import "@fret-ui/game/index.fret" as hud

extern teams: List<hud::ScoreboardTeam> = "teams"
extern damage: List<hud::DamageShare> = "damage"
extern title: String = "title"
extern covered: Bool = "covered"
extern urgency: hud::ObjectiveUrgency = "urgency"
extern progress: Number = "progress"
action resume() = "game.resume"

template Surface {
    col {
        width: 100vw
        height: 100vh
        bg: #FFFFFF
        slot content
    }
}
template Scores {
    Surface {
        slot content {
            hud::Scoreboard(title: title, teams: teams, local_player: "local", rank_label: title)
        }
    }
}
template Paused {
    Surface {
        slot content {
            hud::PauseMenuShell(title: title, status: "Round halted", controller_hint: title, keyboard_hint: "Esc  Resume") {
                slot actions {
                    button {
                        key: "resume"
                        label: "Resume"
                        height: 32px
                        bg: #D0E6F5
                        color: #111B26
                        on click => emit resume()
                    }
                }
            }
        }
    }
}
template Recap {
    Surface {
        slot content {
            hud::DeathRecap(title: title, killer: "Northwind", lethal_source: title, damage: damage, respawn_countdown: "Respawn in 5 s")
        }
    }
}
template Objective {
    Surface {
        slot content {
            hud::ObjectiveBanner(title: title, urgency: urgency, progress: progress)
        }
    }
}
template Transition {
    Surface {
        slot content {
            hud::TransitionCurtain(tip: title, covered: covered) {
                slot loading {
                    text("Preparing scene") { key: "loading"; color: #FFFFFF }
                }
            }
        }
    }
}
"#;

fn load(assets: &mut dyn AssetProvider, uri: &str) -> UiBlueprint {
    let uri = assets.package_roots().resolve(uri).unwrap();
    match load_blueprint(assets, &uri).unwrap_or_else(|error| panic!("{uri}: {error}")) {
        LoadOutcome::Ready(blueprint) => blueprint,
        LoadOutcome::Pending { .. } => panic!("{uri} must load synchronously"),
    }
}

fn fixture(source: &'static [u8]) -> UiBlueprint {
    let builtin = BuiltinAssetProvider::new();
    let mut memory = MemoryAssetProvider::new(builtin.package_roots().clone());
    memory
        .insert("game-fixture.fret", AssetBytes::Static(source))
        .unwrap();
    let mut assets = CompositeAssetProvider::new(memory, builtin).unwrap();
    load(&mut assets, "game-fixture.fret")
}

fn record<const N: usize>(fields: [(&str, UiValue); N]) -> UiValue {
    UiValue::Object(Arc::new(
        fields
            .into_iter()
            .map(|(name, value)| (name.into(), value))
            .collect(),
    ))
}

fn player(id: &str, rank: i64, callsign: &str) -> UiValue {
    record([
        ("id", id.into()),
        ("rank", rank.into()),
        ("callsign", callsign.into()),
        ("kills", 12.into()),
        ("deaths", 2.into()),
        ("assists", 5.into()),
        ("ping_ms", 48.into()),
    ])
}

fn teams(callsign: &str, reverse: bool) -> UiValue {
    let mut friendly = [player("local", 1, callsign), player("wing", 2, "Vega")];
    if reverse {
        friendly.reverse();
    }
    UiValue::List(
        [
            record([
                ("id", "blue".into()),
                ("label", "Blue team".into()),
                ("faction", "Friendly".into()),
                ("affiliation", "Friendly".into()),
                ("players", UiValue::List(friendly.into())),
            ]),
            record([
                ("id", "red".into()),
                ("label", "Red team".into()),
                ("faction", "Enemy".into()),
                ("affiliation", "Enemy".into()),
                (
                    "players",
                    UiValue::List([player("rival", 1, "Northwind")].into()),
                ),
            ]),
        ]
        .into(),
    )
}

fn set(store: &mut DataStore, name: &str, value: impl Into<UiValue>) {
    let path = store.path(name);
    assert!(store.set(path, value.into()), "{name} must change");
}

fn game_store(title: &str) -> DataStore {
    let mut store = DataStore::new();
    set(&mut store, "title", title);
    set(&mut store, "teams", teams(title, false));
    set(
        &mut store,
        "damage",
        UiValue::List(
            [
                record([
                    ("id", "direct".into()),
                    ("label", title.into()),
                    ("share", 0.65.into()),
                ]),
                record([
                    ("id", "fall".into()),
                    ("label", "Fall damage".into()),
                    ("share", 0.35.into()),
                ]),
            ]
            .into(),
        ),
    );
    set(&mut store, "urgency", "Urgent");
    set(&mut store, "progress", 0.35);
    set(&mut store, "covered", true);
    store
}

fn mount(blueprint: UiBlueprint, name: &str, size: (f32, f32), store: DataStore) -> FretTester {
    FretTester::mount_with_store(blueprint, name, size, &[], store)
        .unwrap_or_else(|error| panic!("mount {name}: {error}"))
}

fn themes(ui: &mut FretTester, names: &[&str]) {
    ui.with_mount(|tree, store, _, mount| {
        mount
            .set_themes(tree, store, names.iter().map(|&name| name.into()))
            .unwrap();
    })
    .unwrap();
}

fn pump(ui: &mut FretTester) {
    ui.pump(Duration::ZERO).unwrap();
}

fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn matching_text(ui: &FretTester, label: &str) -> impl Iterator<Item = NodeId> {
    ui.mounted().unwrap().live_nodes().filter(
        move |&id| matches!(ui.tree.kind(id), Some(NodeKind::Text(text)) if text.as_str() == label),
    )
}

fn text_node(ui: &FretTester, label: &str) -> NodeId {
    matching_text(ui, label)
        .next()
        .unwrap_or_else(|| panic!("missing text {label:?}"))
}

fn assert_semantic_label(tree: &UiTree, id: NodeId, role: SemanticsRole, label: &str) {
    let semantic = tree.semantic_node(id).expect("node has semantics");
    assert!(semantic.role == role, "unexpected role for {label}");
    assert_eq!(semantic.label.as_deref(), Some(label));
}

fn assert_clean_layout(ui: &FretTester, context: &str) {
    let anomalies = ui.check_layout_anomalies();
    assert!(anomalies.is_empty(), "{context}: {anomalies:?}");
}

#[test]
fn game_is_an_embedded_package_without_runtime_kits() {
    let assets = BuiltinAssetProvider::new();
    let game = assets
        .manifest()
        .packages
        .iter()
        .find(|package| package.package_id == PACKAGE)
        .expect("game recipes must be published in the built-in manifest");
    assert!(game.required_kits.is_empty());
    for name in ["index", "tokens"] {
        let uri = format!("{PACKAGE}/{name}.fret");
        assert!(assets.package_roots().resolve(&uri).is_ok(), "{uri}");
        assert!(
            game.assets
                .iter()
                .any(|entry| entry.uri == uri && entry.kind == AssetKind::Blueprint),
            "{uri}"
        );
    }
}

#[test]
fn every_game_document_compiles_without_diagnostics() {
    let mut assets = BuiltinAssetProvider::new();
    let game = assets
        .manifest()
        .packages
        .iter()
        .find(|package| package.package_id == PACKAGE)
        .unwrap();
    for entry in &game.assets {
        assert_eq!(entry.kind, AssetKind::Blueprint);
        let program = load(&mut assets, &entry.uri)
            .compile(&[])
            .unwrap_or_else(|error| panic!("{}: {error}", entry.uri));
        let analysis = program.analyze();
        assert!(
            analysis.errors.is_empty(),
            "{}: {:?}",
            entry.uri,
            analysis.errors
        );
        assert!(
            analysis.warnings.is_empty(),
            "{}: {:?}",
            entry.uri,
            analysis.warnings
        );
    }
}

#[test]
fn all_recipes_fit_each_viewing_distance_and_long_locale() {
    const CJK: &[u8] = include_bytes!("../../../../crates/fret-wgpu/tests/fixtures/atlas_cjk.otf");
    let blueprint = fixture(GAME_FIXTURE);
    for (theme, scale, size) in [
        ("hud::desktop", 1.0_f32, (960., 540.)),
        ("hud::handheld", 1.25, (600., 400.)),
        ("hud::tv", 1.5, (1280., 720.)),
    ] {
        for (locale, title, fit) in [
            ("en-US", "Checkpoint", 1.0),
            (
                "de-DE",
                "Wiederherstellung der Verteidigungszentrale am Kontrollpunkt",
                0.8,
            ),
            (
                "ru",
                "Сверхдальняя радиолокационная станция на северном направлении",
                0.8,
            ),
            (
                "zh-Hans",
                "三千人上下一千人不下三千人上下一千人不下三千人上下一千人不下三千人上下一千人不下三千人上下一千人不下",
                0.8,
            ),
        ] {
            for (name, key, base_width) in [
                ("Scores", "game-scoreboard", Some(504.0)),
                ("Paused", "game-pause", None),
                ("Recap", "game-recap", Some(416.0)),
                ("Objective", "game-objective", Some(560.0)),
                ("Transition", "game-curtain", None),
            ] {
                let mut store = game_store(title);
                store.set_system_locale(Some(locale), Direction::Ltr);
                let mut ui = mount(blueprint.clone(), name, size, store);
                ui.text_cache().register_font_blob(Blob::new(Arc::new(CJK)));
                themes(&mut ui, &[theme]);
                pump(&mut ui);
                if name == "Transition" {
                    ui.pump(Duration::from_millis(180)).unwrap();
                }
                let context = format!("{name}/{theme}/{locale}");
                assert_clean_layout(&ui, &context);
                let bounds = ui.tree.bounds(node(&ui, key)).unwrap();
                assert!(bounds.width > 0.0 && bounds.height > 0.0, "{context}");
                if let Some(width) = base_width {
                    assert_eq!(bounds.width, (width * scale).min(size.0), "{context}");
                } else {
                    assert_eq!(bounds, Rect::new(0.0, 0.0, size.0, size.1), "{context}");
                }
                if name == "Paused" {
                    let panel = ui.tree.bounds(node(&ui, "game-pause-panel")).unwrap();
                    assert_eq!(panel.width, 360.0 * scale, "{context}");
                }
                for id in ui.mounted().unwrap().live_nodes() {
                    if !ui.tree.eligibility(id).is_painted() {
                        continue;
                    }
                    let bounds = ui.tree.bounds(id).unwrap();
                    let inside = bounds.x >= 0.0
                        && bounds.x + bounds.width <= size.0 + 0.01
                        && bounds.y >= 0.0
                        && bounds.y + bounds.height <= size.1 + 0.01;
                    assert!(
                        inside,
                        "{context}: {id:?} protrudes beyond the surface: {bounds:?}"
                    );
                }
                let heading = name != "Transition";
                let role = if heading {
                    SemanticsRole::Heading
                } else {
                    SemanticsRole::Text
                };
                let label = matching_text(&ui, title)
                    .find(|&id| {
                        ui.tree
                            .semantic_node(id)
                            .is_some_and(|node| node.role == role)
                    })
                    .unwrap_or_else(|| panic!("{context}: missing title"));
                let expected = (if heading { 1.25 } else { 0.875 }) * scale * fit;
                let Length::Rem(actual) = ui.tree.text_style(label).unwrap().font_size else {
                    panic!("{context}: expected a scalable label");
                };
                assert!(
                    (actual - expected).abs() < 0.001,
                    "{context}: {actual} != {expected}"
                );
                assert_semantic_label(&ui.tree, label, role, title);
            }
        }
    }
}

#[test]
fn game_palette_stays_legible_over_a_white_scene() {
    let mut ui = mount(
        fixture(GAME_FIXTURE),
        "Scores",
        (720., 400.),
        game_store("Checkpoint"),
    );
    let token = |ui: &FretTester, name: &str| {
        let mount = ui.mounted().unwrap();
        let name = mount.namespace().qualify(&format!("$hud::{name}"));
        match ui
            .store
            .find_path(&name)
            .and_then(|path| ui.store.get(path))
        {
            Some(UiValue::Color(color)) => *color,
            value => panic!("missing color token {name}: {value:?}"),
        }
    };
    let luminance = |color: Color| 0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b;
    let over_white = |color: Color| luminance(color) * color.a + (1.0 - color.a);
    for theme in ["hud::desktop", "hud::high_contrast"] {
        themes(&mut ui, &[theme]);
        pump(&mut ui);
        let panel = over_white(token(&ui, "hud.panel"));
        let track = over_white(token(&ui, "hud.track"));
        for name in [
            "hud.ink",
            "hud.muted",
            "hud.outline",
            "faction.friendly",
            "faction.enemy",
            "faction.neutral",
            "faction.squad",
            "rarity.common",
            "rarity.uncommon",
            "rarity.rare",
            "rarity.epic",
            "rarity.legendary",
            "resource.health",
            "resource.shield",
            "resource.stamina",
            "resource.mana",
            "signal.danger",
            "signal.warning",
        ] {
            let ink = token(&ui, name);
            assert_eq!(ink.a, 1.0, "{name}/{theme}");
            let contrast = (luminance(ink) + 0.05) / (panel + 0.05);
            assert!(contrast >= 4.5, "{name}/{theme}: {contrast}");
            let track_contrast = (luminance(ink) + 0.05) / (track + 0.05);
            assert!(
                track_contrast >= 3.0,
                "{name}/{theme} over track: {track_contrast}"
            );
        }
    }
}

#[test]
fn pause_projects_actions_and_honors_reduced_transparency() {
    let size = (720., 400.);
    let mut ui = mount(
        fixture(GAME_FIXTURE),
        "Paused",
        size,
        game_store("Game paused"),
    );
    pump(&mut ui);
    let pause = node(&ui, "game-pause");
    assert!(ui.tree.style(pause).unwrap().background.a < 1.0);
    let status = text_node(&ui, "Round halted");
    assert_semantic_label(&ui.tree, status, SemanticsRole::Status, "Round halted");
    assert!(ui.tree.eligibility(status).is_painted());
    assert_semantic_label(
        &ui.tree,
        node(&ui, "resume"),
        SemanticsRole::Button,
        "Resume",
    );
    ui.click(&Finder::Key("resume"), true).unwrap();
    pump(&mut ui);
    assert!(ui.take_output().actions.iter().any(|event| {
        matches!(event, fret_core::UiAction::Trigger { action, .. }
            if ui.store.action_interner().resolve(*action) == Some("game.resume"))
    }));
    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new(size.into()), 1.0, 1.0);
    environment.reduced_transparency = true;
    ui.store
        .set_surface_environment(&ui.tree, ui.root(), environment);
    pump(&mut ui);
    assert_eq!(ui.tree.style(pause).unwrap().background.a, 1.0);
    assert_clean_layout(&ui, "reduced transparency pause");
}

#[test]
fn scoreboard_keeps_aligned_cells_and_local_identity_after_a_reorder() {
    let mut ui = mount(
        fixture(GAME_FIXTURE),
        "Scores",
        (720., 400.),
        game_store("Checkpoint"),
    );
    pump(&mut ui);
    let table = node(&ui, "game-scoreboard");
    assert_semantic_label(&ui.tree, table, SemanticsRole::Table, "Checkpoint");
    let local = node(&ui, "local");
    let wing = node(&ui, "wing");
    let rival = node(&ui, "rival");
    let cells = ui.tree.children(local);
    assert_eq!(cells.len(), 4);
    for (&cell, label) in cells
        .iter()
        .zip(["1", "You · Checkpoint", "12 / 2 / 5", "48"])
    {
        assert_semantic_label(&ui.tree, cell, SemanticsRole::Cell, label);
    }
    for row in [wing, rival] {
        for (&left, &right) in cells.iter().zip(ui.tree.children(row)) {
            let left = ui.tree.bounds(left).unwrap();
            let right = ui.tree.bounds(right).unwrap();
            assert_eq!((left.x, left.width), (right.x, right.width));
        }
    }
    assert!(
        ui.tree
            .semantic_node(local)
            .unwrap()
            .properties
            .unwrap()
            .current
            == Some(AriaCurrent::True)
    );
    assert_ne!(
        ui.tree.style(local).unwrap().background,
        ui.tree.style(wing).unwrap().background
    );
    let previous_y = ui.tree.bounds(local).unwrap().y;
    set(&mut ui.store, "teams", teams("Checkpoint", true));
    pump(&mut ui);
    assert_eq!(node(&ui, "local"), local);
    assert!(ui.tree.bounds(local).unwrap().y > previous_y);
    assert_clean_layout(&ui, "reordered scoreboard");
}

#[test]
fn objective_status_and_damage_meters_publish_clamped_values() {
    let blueprint = fixture(GAME_FIXTURE);
    let mut ui = mount(
        blueprint.clone(),
        "Objective",
        (720., 400.),
        game_store("Secure relay"),
    );
    let semantic_value = |ui: &FretTester, role, label: &str| {
        ui.mounted()
            .unwrap()
            .live_nodes()
            .filter_map(|id| ui.tree.semantic_node(id))
            .find(|node| node.role == role && node.label.as_deref() == Some(label))
            .and_then(|node| node.numeric)
            .expect("named numeric range")
            .value
    };
    for (urgency, progress, status, value) in [
        ("Normal", -1.0, "In progress", 0.0),
        ("Urgent", 1.2, "Urgent", 100.0),
        ("Complete", 0.0, "Complete", 100.0),
    ] {
        set(&mut ui.store, "urgency", urgency);
        set(&mut ui.store, "progress", progress);
        pump(&mut ui);
        assert_semantic_label(
            &ui.tree,
            text_node(&ui, status),
            SemanticsRole::Status,
            status,
        );
        assert_eq!(
            semantic_value(&ui, SemanticsRole::ProgressIndicator, "Secure relay"),
            value,
            "{urgency}"
        );
        assert_clean_layout(&ui, urgency);
    }
    let mut ui = mount(blueprint, "Recap", (720., 400.), game_store("Impact"));
    pump(&mut ui);
    assert_eq!(semantic_value(&ui, SemanticsRole::Meter, "Impact"), 65.0);
    assert_eq!(
        semantic_value(&ui, SemanticsRole::Meter, "Fall damage"),
        35.0
    );
    assert!(ui.tree.eligibility(text_node(&ui, "65%")).is_painted());
    assert!(ui.tree.is_available(text_node(&ui, "Respawn in 5 s")));
}

#[test]
fn curtain_fades_in_both_directions_and_snaps_with_reduced_motion() {
    let mut store = game_store("Loading checkpoint");
    set(&mut store, "covered", false);
    let mut ui = mount(fixture(GAME_FIXTURE), "Transition", (720., 400.), store);
    pump(&mut ui);
    let curtain = node(&ui, "game-curtain");
    let opacity = |ui: &FretTester| ui.tree.style(curtain).unwrap().opacity;
    let mut renderer = CpuGoldenRenderer::default();
    let mut sample = |ui: &FretTester| renderer.capture(ui).unwrap().image.pixel(2, 2).unwrap()[0];
    assert_eq!(opacity(&ui), 0.0);
    let clear = sample(&ui);
    assert_eq!(clear, 255);
    let mut covered_pixel = 0;
    for (covered, end) in [(true, 1.0), (false, 0.0)] {
        set(&mut ui.store, "covered", covered);
        pump(&mut ui);
        ui.pump(Duration::from_millis(90)).unwrap();
        assert!((0.0..1.0).contains(&opacity(&ui)) && opacity(&ui) > 0.0);
        assert_eq!(ui.tree.eligibility(curtain).is_a11y_projected(), covered);
        let midpoint = sample(&ui);
        ui.pump(Duration::from_millis(90)).unwrap();
        assert_eq!(opacity(&ui), end);
        assert!(!ui.tree.has_active_animations());
        if covered {
            covered_pixel = sample(&ui);
        } else {
            assert_eq!(sample(&ui), clear);
        }
        assert!(
            covered_pixel < midpoint && midpoint < clear,
            "{covered}: {midpoint}"
        );
    }
    ui.tree.set_reduced_motion(true);
    set(&mut ui.store, "covered", true);
    pump(&mut ui);
    assert_eq!(opacity(&ui), 1.0);
    assert_eq!(sample(&ui), covered_pixel);
    assert!(!ui.tree.has_active_animations());
    assert_semantic_label(&ui.tree, curtain, SemanticsRole::Group, "Loading");
    assert!(ui.tree.is_available(node(&ui, "loading")));
    set(&mut ui.store, "covered", false);
    pump(&mut ui);
    assert!(!ui.tree.eligibility(curtain).is_painted());
    assert_eq!(sample(&ui), clear);
    assert!(!ui.tree.has_active_animations());
}

#[test]
fn studio_and_game_resolve_independently_in_one_pie_tree() {
    let blueprint = fixture(
        br#"@fret(1)
import "@fret-ui/studio/components/status_bar.fret" as studio
import "@fret-ui/game/tokens.fret" as game
import "@fret-ui/game/index.fret" as hud
theme dark @theme(palette: "dark") {
    import "@fret-ui/studio/themes/dark.fret" as studio
}
theme light @theme(palette: "light") {
    import "@fret-ui/studio/themes/light.fret" as studio
}
theme contrast @theme(contrast: true) {
    import "@fret-ui/studio/themes/high_contrast.fret" as studio
    import "@fret-ui/game/themes/high_contrast.fret" as hud
    import "@fret-ui/game/themes/high_contrast.fret" as game
}
template PIE {
    col {
        width: 100vw
        height: 100vh
        studio::StatusBar(label: "Scene ready", metric: "60 fps")
        hud::ObjectiveBanner(title: "Secure relay", progress: 0.4)
        box { key: "game-token-sample"; height: 8px; bg: $(game::hud.panel) }
    }
}
"#,
    );
    let size = (960.0, 540.0);
    let mut ui = mount(blueprint, "PIE", size, DataStore::new());
    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new(size.into()), 1.0, 1.0);
    environment.color_scheme = Some(ColorScheme::Dark);
    let root = ui.root();
    ui.store
        .set_surface_environment(&ui.tree, root, environment);
    pump(&mut ui);
    let studio = ui.tree.parent(node(&ui, "indicator")).unwrap();
    let game = node(&ui, "game-objective");
    let swatch = node(&ui, "game-token-sample");
    let background = |ui: &FretTester, id| ui.tree.style(id).unwrap().background;
    let game_panel = Color::from_hex("#0B1420F5").unwrap();
    let studio_dark = Color::from_hex("#1B1B1B").unwrap();
    assert_eq!(background(&ui, studio), studio_dark);
    assert_eq!(background(&ui, game), game_panel);
    assert_eq!(background(&ui, swatch), game_panel);
    let studio_bounds = ui.tree.bounds(studio).unwrap();
    let default_width = ui.tree.bounds(game).unwrap().width;

    themes(&mut ui, &["hud::tv"]);
    pump(&mut ui);
    assert_eq!(ui.tree.bounds(studio).unwrap(), studio_bounds);
    assert_eq!(ui.tree.bounds(game).unwrap().width, default_width * 1.5);
    assert_eq!(background(&ui, studio), studio_dark);
    environment.color_scheme = Some(ColorScheme::Light);
    ui.store
        .set_surface_environment(&ui.tree, root, environment);
    pump(&mut ui);
    assert_eq!(background(&ui, studio), Color::from_hex("#DFDFE3").unwrap());
    assert_eq!(background(&ui, game), game_panel);
    assert_eq!(background(&ui, swatch), game_panel);

    environment.high_contrast = true;
    ui.store
        .set_surface_environment(&ui.tree, root, environment);
    pump(&mut ui);
    assert_eq!(background(&ui, studio), Color::from_hex("#050506").unwrap());
    assert_eq!(background(&ui, game), Color::BLACK);
    assert_eq!(background(&ui, swatch), Color::BLACK);
    assert_eq!(ui.tree.bounds(game).unwrap().width, default_width * 1.5);
    assert_eq!(ui.tree.parent(node(&ui, "indicator")), Some(studio));
    assert_eq!(node(&ui, "game-objective"), game);
    assert_semantic_label(&ui.tree, studio, SemanticsRole::Status, "Scene ready");
    assert_semantic_label(&ui.tree, game, SemanticsRole::Group, "Secure relay");
    assert_clean_layout(&ui, "single-tree PIE");
}

#[test]
fn transition_curtain_is_split_screen_contained_and_tv_safe_frame_applies_overscan() {
    let blueprint = fixture(
        br#"@fret(1)
import "@fret-ui/game/index.fret" as game

template SplitHud {
    row {
        width: 960px
        height: 540px
        box {
            key: "p1-pane"
            position: "relative"
            width: 480px
            height: 540px
            game::HudSafeFrame(band: "title", label: "P1 Safe") {
                slot content {
                    col {
                        gap: 8px
                        game::VitalBar(label: "HP", current: 0.7, ghost: 0.85, shield: 0.25)
                        game::ActionPromptChip(glyph: "A", action_label: "Interact")
                        game::InventorySlotCard(label: "Blade", quantity: 2, rarity: "legendary")
                        game::WorldMarkerPin(label: "Beacon", distance: "42m", offscreen: true)
                    }
                }
            }
            game::TransitionCurtain(covered: true, label: "Loading P1")
        }
    }
}
"#,
    );
    let mut ui = mount(blueprint, "SplitHud", (960.0, 540.0), DataStore::new());
    pump(&mut ui);
    let curtain = node(&ui, "game-curtain");
    let curtain_bounds = ui.tree.bounds(curtain).unwrap();
    assert!(
        (curtain_bounds.width - 480.0).abs() <= 1.0 && (curtain_bounds.height - 540.0).abs() <= 1.0,
        "TransitionCurtain must stay within split-screen pane 480x540, got {curtain_bounds:?}"
    );

    themes(&mut ui, &["game::tv"]);
    pump(&mut ui);
    let inner = node(&ui, "game-safe-inner");
    let inner_bounds = ui.tree.bounds(inner).unwrap();
    // 5% title-safe inset per edge -> 90% of 480x540 = 432x486.
    assert!(
        (inner_bounds.width - 432.0).abs() <= 2.0 && (inner_bounds.height - 486.0).abs() <= 2.0,
        "TV title-safe HudSafeFrame must leave 90% inner area (432x486), got {inner_bounds:?}"
    );
}
