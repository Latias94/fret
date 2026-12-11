use std::{sync::Arc, time::Duration};

use fret_core::{
    NodeId, UiTree,
    layout::{Direction, Length, ViewportMetrics},
    semantics::{AriaCurrent, SemanticsRole},
    text::Blob,
    value::NodeKey,
};
use fret_data::asset::AssetProvider;
use fret_data::{ColorScheme, DataStore, SurfaceEnvironment, UiBlueprint, UiValue};
use fret_render::{Color, Rect};
use fret_test::{Finder, FretTester, golden::CpuGoldenRenderer};
use fret_ui_assets::{AssetKind, BuiltinAssetProvider};

const PACKAGE: &str = "@fret_ui/game";
const GAME_FIXTURE: &[u8] = br#"@fret(1)

import "@fret_ui/game/index.fret" as hud

import { HudViewport, desktop, handheld, tv } from "@fret_ui/game/index.fret"

extern teams: List<hud::ScoreboardTeam> = "teams"

extern damage: List<hud::DamageShare> = "damage"

extern title: String = "title"

extern covered: Bool = "covered"

extern readonly reduced_transparency: Bool

extern urgency: hud::ObjectiveUrgency = "urgency"

extern progress: Number = "progress"

extern viewport: HudViewport = "viewport"

action resume() = "game.resume"

export component Surface() {
    col(w: 100vw, h: 100vh, bg: #FFFFFF)
        @theme(apply: match viewport { .Handheld => handheld, .Tv => tv, _ => desktop }) {
        slot content {}
    }
}

export component Scores() {
    Surface() {
        fill content {
            hud::Scoreboard(title: title, teams: teams, local_player: 1u64, rank_label: title)
        }
    }
}

export component Paused() {
    Surface() {
        fill content {
            hud::PauseMenuShell(
                title: title,
                status: "Round halted",
                controller_hint: title,
                keyboard_hint: "Esc  Resume",
                reduced_transparency: reduced_transparency,
            ) {
                fill actions {
                    hud::HudButton(key: "resume", label: "Resume", w: .fill, h: 32px) {
                        on press => emit resume()
                    }
                }
            }
        }
    }
}

export component Recap() {
    Surface() {
        fill content {
            hud::DeathRecap(
                title: title,
                killer: "Northwind",
                lethal_source: title,
                damage: damage,
                respawn_countdown: "Respawn in 5 s",
            )
        }
    }
}

export component Objective() {
    Surface() {
        fill content {
            hud::ObjectiveBanner(title: title, urgency: urgency, progress: progress)
        }
    }
}

export component Transition() {
    Surface() {
        fill content {
            hud::TransitionCurtain(tip: title, covered: covered) {
                fill loading {
                    text("Preparing scene", key: "loading", color: #FFFFFF)
                }
            }
        }
    }
}
"#;

fn fixture(source: &[u8]) -> UiBlueprint {
    crate::package_fixtures::fixture(std::str::from_utf8(source).unwrap())
}

fn record<const N: usize>(fields: [(&str, UiValue); N]) -> UiValue {
    UiValue::Object(Arc::new(
        fields
            .into_iter()
            .map(|(name, value)| (name.into(), value))
            .collect(),
    ))
}

fn player(id: u64, rank: i64, callsign: &str) -> UiValue {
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
    let mut friendly = [player(1, 1, callsign), player(2, 2, "Vega")];
    if reverse {
        friendly.reverse();
    }
    UiValue::List(
        [
            record([
                ("id", 11_u64.into()),
                ("label", "Blue team".into()),
                ("faction", 0_u64.into()),
                ("affiliation", "Friendly".into()),
                ("players", UiValue::List(friendly.into())),
            ]),
            record([
                ("id", 12_u64.into()),
                ("label", "Red team".into()),
                ("faction", 1_u64.into()),
                ("affiliation", "Enemy".into()),
                ("players", UiValue::List([player(3, 1, "Northwind")].into())),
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
                    ("id", 21_u64.into()),
                    ("label", title.into()),
                    ("share", 0.65.into()),
                ]),
                record([
                    ("id", 22_u64.into()),
                    ("label", "Fall damage".into()),
                    ("share", 0.35.into()),
                ]),
            ]
            .into(),
        ),
    );
    set(&mut store, "urgency", 1_u64);
    set(&mut store, "progress", 0.35);
    set(&mut store, "covered", true);
    set(&mut store, "reduced_transparency", false);
    set(&mut store, "viewport", 0_u64);
    store
}

fn mount(blueprint: UiBlueprint, name: &str, size: (f32, f32), store: DataStore) -> FretTester {
    FretTester::mount_with_store(blueprint, name, size, fret_base::CONTROL_TAGS, store)
        .unwrap_or_else(|error| panic!("mount {name}: {error}"))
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
        move |&id| matches!(ui.tree.text_content(id), Some(fret_core::text::TextContent::Plain(text)) if text == label),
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
        let uri = format!("{PACKAGE}/src/{name}.fret");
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
    let assets = BuiltinAssetProvider::new();
    let game = assets
        .manifest()
        .packages
        .iter()
        .find(|package| package.package_id == PACKAGE)
        .unwrap();
    for entry in game
        .assets
        .iter()
        .filter(|entry| entry.kind == AssetKind::Blueprint)
    {
        let program = crate::package_fixtures::load(&entry.uri)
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
    for (viewport, theme, scale, size) in [
        (0_u64, "desktop", 1.0_f32, (960., 540.)),
        (1_u64, "handheld", 1.25, (600., 400.)),
        (2_u64, "tv", 1.5, (1280., 720.)),
    ] {
        for (locale, title) in [
            ("en-US", "Checkpoint"),
            (
                "de-DE",
                "Wiederherstellung der Verteidigungszentrale am Kontrollpunkt",
            ),
            (
                "ru",
                "Сверхдальняя радиолокационная станция на северном направлении",
            ),
            (
                "zh-Hans",
                "三千人上下一千人不下三千人上下一千人不下三千人上下一千人不下三千人上下一千人不下三千人上下一千人不下",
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
                if viewport != 0 {
                    set(&mut store, "viewport", viewport);
                }
                store.set_system_locale(Some(locale), Direction::Ltr);
                let mut ui = mount(blueprint.clone(), name, size, store);
                ui.text_cache().register_font_blob(Blob::new(Arc::new(CJK)));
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
                    let panel = node(&ui, "game-pause-panel");
                    assert_eq!(
                        ui.tree.bounds(panel).unwrap().width,
                        360.0 * scale,
                        "{context}"
                    );
                    assert_eq!(ui.tree.scroll_limit(panel)[1], 0.0, "{context}");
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
                let expected = (if heading { 1.25 } else { 0.875 }) * scale;
                let Some(Length::Rem(actual)) = ui.tree.effective_font_size(label) else {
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
    use std::fmt::Write;

    let inks = [
        "ink",
        "muted",
        "outline",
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
    ];
    let mut source = r#"@fret(1)
import { GameTokens, hud_high_contrast } from "@fret_ui/game/index.fret"
export component Palette() {
    row(w: .fill, h: .fill, bg: #fff)
        @theme(apply: $env.prefers_high_contrast ? hud_high_contrast : null) {
"#
    .to_owned();
    for name in ["panel", "track"].into_iter().chain(inks) {
        writeln!(
            source,
            "frame(w: 16px, h: 16px, key: \"{name}\", bg: $GameTokens.{name})"
        )
        .unwrap();
    }
    source.push_str("    }\n}\n");
    let size = (720., 400.);
    let mut ui = mount(
        fixture(source.as_bytes()),
        "Palette",
        size,
        DataStore::new(),
    );
    let token = |ui: &FretTester, name: &str| ui.tree.style(node(ui, name)).unwrap().background;
    let luminance = |color: Color| 0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b;
    let over_white = |color: Color| luminance(color) * color.a + (1.0 - color.a);
    for (high_contrast, theme) in [(false, "desktop"), (true, "high_contrast")] {
        let mut environment = SurfaceEnvironment::new(ViewportMetrics::new(size.into()), 1.0, 1.0);
        environment.high_contrast = high_contrast;
        ui.store
            .set_surface_environment(&ui.tree, ui.root(), environment);
        pump(&mut ui);
        let panel = token(&ui, "panel");
        assert_eq!(
            panel,
            if high_contrast {
                Color::BLACK
            } else {
                Color::from_hex("#0B1420F5").unwrap()
            }
        );
        let panel = over_white(panel);
        let track = over_white(token(&ui, "track"));
        for name in inks {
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
    ui.pump_until_settled().unwrap();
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
    let output = ui.take_output();
    assert!(
        output.actions.iter().any(|event| {
            matches!(event, fret_core::UiAction::Trigger { action, .. }
                if ui.store.action_interner().resolve(*action) == Some("game.resume"))
        }),
        "resume action: {output:?}"
    );
    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new(size.into()), 1.0, 1.0);
    environment.reduced_transparency = true;
    ui.store
        .set_surface_environment(&ui.tree, ui.root(), environment);
    set(
        &mut ui.store,
        "reduced_transparency",
        environment.reduced_transparency,
    );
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
    let player_node = |ui: &FretTester, id| node(ui, &NodeKey::Unsigned(id).encode());
    let local = player_node(&ui, 1);
    let wing = player_node(&ui, 2);
    let rival = player_node(&ui, 3);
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
    assert_eq!(player_node(&ui, 1), local);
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
        (0_u64, -1.0, "In progress", 0.0),
        (1_u64, 1.2, "Urgent", 100.0),
        (2_u64, 0.0, "Complete", 100.0),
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
        assert_clean_layout(&ui, status);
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
    let opacity = |ui: &FretTester, curtain| ui.tree.style(curtain).unwrap().opacity;
    let live_curtain = |ui: &FretTester| ui.tree.find_by_key(ui.root(), "game-curtain");
    let mut renderer = CpuGoldenRenderer::default();
    let mut sample = |ui: &FretTester| renderer.capture(ui).unwrap().image.pixel(2, 2).unwrap()[0];
    assert_eq!(live_curtain(&ui), None);
    let clear = sample(&ui);
    assert_eq!(clear, 255);
    set(&mut ui.store, "covered", true);
    pump(&mut ui);
    let curtain = node(&ui, "game-curtain");
    let mut covered_pixel = 0;
    for (covered, end) in [(true, 1.0), (false, 0.0)] {
        if !covered {
            set(&mut ui.store, "covered", false);
            pump(&mut ui);
        }
        ui.pump(Duration::from_millis(90)).unwrap();
        assert!(opacity(&ui, curtain) > 0.0 && opacity(&ui, curtain) < 1.0);
        assert_eq!(ui.tree.eligibility(curtain).is_a11y_projected(), covered);
        let midpoint = sample(&ui);
        ui.pump(Duration::from_millis(90)).unwrap();
        assert!(!ui.tree.has_active_animations());
        if covered {
            assert_eq!(opacity(&ui, curtain), end);
            covered_pixel = sample(&ui);
        } else {
            assert_eq!(sample(&ui), clear);
            // A settled exit snapshot is reclaimed at the next frame boundary.
            pump(&mut ui);
            assert_eq!(live_curtain(&ui), None);
            assert!(ui.tree.kind(curtain).is_none());
        }
        assert!(
            covered_pixel < midpoint && midpoint < clear,
            "{covered}: {midpoint}"
        );
    }
    ui.tree.set_reduced_motion(true);
    set(&mut ui.store, "covered", true);
    pump(&mut ui);
    let curtain = node(&ui, "game-curtain");
    assert_eq!(opacity(&ui, curtain), 1.0);
    assert_eq!(sample(&ui), covered_pixel);
    assert!(!ui.tree.has_active_animations());
    assert_semantic_label(&ui.tree, curtain, SemanticsRole::Group, "Loading");
    assert!(ui.tree.is_available(node(&ui, "loading")));
    set(&mut ui.store, "covered", false);
    pump(&mut ui);
    assert_eq!(live_curtain(&ui), None);
    assert!(!ui.tree.eligibility(curtain).is_painted());
    assert_eq!(sample(&ui), clear);
    assert!(!ui.tree.has_active_animations());
}

#[test]
fn studio_and_game_resolve_independently_in_one_pie_tree() {
    let blueprint = fixture(
        br#"@fret(1)

import "@fret_ui/studio/components/status_bar.fret" as studio

import { GameTokens, tv, hud_high_contrast } from "@fret_ui/game/index.fret"

import "@fret_ui/game/index.fret" as hud

import { studio_dark } from "@fret_ui/studio/themes/dark.fret"

import { studio_light } from "@fret_ui/studio/themes/light.fret"

import { studio_high_contrast } from "@fret_ui/studio/themes/high_contrast.fret"

extern dark_palette: Bool = "dark_palette"
extern tv_viewport: Bool = "tv_viewport"

export component PIE() {
    col(w: 100vw, h: 100vh) {
        col(w: 100%) @theme(apply: $env.prefers_high_contrast ? studio_high_contrast : (dark_palette ? studio_dark : studio_light)) {
            studio::StatusBar(label: "Scene ready", metric: "60 fps")
        }
        col(w: 100%) @theme(apply: [tv_viewport ? tv : null, $env.prefers_high_contrast ? hud_high_contrast : null]) {
            hud::ObjectiveBanner(title: "Secure relay", progress: 0.4)
            frame(key: "game-token-sample", w: .fill, h: 8px, bg: $GameTokens.panel)
        }
    }
}
"#,
    );
    let size = (960.0, 540.0);
    let mut store = DataStore::new();
    set(&mut store, "dark_palette", true);
    set(&mut store, "tv_viewport", false);
    let mut ui = mount(blueprint, "PIE", size, store);
    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new(size.into()), 1.0, 1.0);
    environment.color_scheme = Some(ColorScheme::Dark);
    let root = ui.root();
    ui.store
        .set_surface_environment(&ui.tree, root, environment);
    pump(&mut ui);
    let status = text_node(&ui, "Scene ready");
    let studio = ui.tree.parent(status).unwrap();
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

    set(&mut ui.store, "tv_viewport", true);
    pump(&mut ui);
    assert_eq!(ui.tree.bounds(studio).unwrap(), studio_bounds);
    assert_eq!(ui.tree.bounds(game).unwrap().width, default_width * 1.5);
    assert_eq!(background(&ui, studio), studio_dark);
    environment.color_scheme = Some(ColorScheme::Light);
    set(&mut ui.store, "dark_palette", false);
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
    assert_eq!(text_node(&ui, "Scene ready"), status);
    assert_eq!(ui.tree.parent(status), Some(studio));
    assert_eq!(node(&ui, "game-objective"), game);
    assert_semantic_label(&ui.tree, status, SemanticsRole::Status, "Scene ready");
    assert_semantic_label(&ui.tree, game, SemanticsRole::Group, "Secure relay");
    assert_clean_layout(&ui, "single-tree PIE");
}

#[test]
fn transition_curtain_is_split_screen_contained_and_tv_safe_frame_applies_overscan() {
    let blueprint = fixture(
        br#"@fret(1)

import "@fret_ui/game/index.fret" as game
import { HudViewport } from "@fret_ui/game/index.fret"

extern viewport: HudViewport = "viewport"

export component SplitHud() {
    row(w: 960px, h: 540px) {
        stack(key: "p1-pane", w: 480px, h: 540px) {
            game::HudSafeFrame(band: .Title, viewport: viewport, label: "P1 Safe") {
                fill content {
                    col(gap: 8px) {
                        game::VitalBar(label: "HP", current: 0.7, ghost: 0.85, shield: 0.25)
                        game::ActionPromptChip(glyph: "A", action_label: "Interact")
                        game::InventorySlotCard(label: "Blade", quantity: 2, rarity: .Legendary)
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
    let mut store = DataStore::new();
    set(&mut store, "viewport", 0_u64);
    let mut ui = mount(blueprint, "SplitHud", (960.0, 540.0), store);
    pump(&mut ui);
    let curtain = node(&ui, "game-curtain");
    let curtain_bounds = ui.tree.bounds(curtain).unwrap();
    assert!(
        (curtain_bounds.width - 480.0).abs() <= 1.0 && (curtain_bounds.height - 540.0).abs() <= 1.0,
        "TransitionCurtain must stay within split-screen pane 480x540, got {curtain_bounds:?}"
    );

    set(&mut ui.store, "viewport", 2_u64);
    pump(&mut ui);
    let inner = node(&ui, "game-safe-inner");
    let inner_bounds = ui.tree.bounds(inner).unwrap();
    // 5% title-safe inset per edge -> 90% of 480x540 = 432x486.
    assert!(
        (inner_bounds.width - 432.0).abs() <= 2.0 && (inner_bounds.height - 486.0).abs() <= 2.0,
        "TV title-safe HudSafeFrame must leave 90% inner area (432x486), got {inner_bounds:?}"
    );
}
