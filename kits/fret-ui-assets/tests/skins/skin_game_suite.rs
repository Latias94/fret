use std::time::Duration;

use fret_base::CONTROL_TAGS;
use fret_core::{
    InputEvent, KeyCode, KeyStroke, PointerId,
    layout::{Direction, ViewportMetrics},
    semantics::SemanticsRole,
};
use fret_data::{
    DataStore, SurfaceEnvironment,
    asset::{AssetUri, LoadOutcome, load_blueprint},
};
use fret_test::{Finder, FretTester, check_a11y_invariants};
use fret_tooling::{
    DocumentIndex, catalog::TagScope, source_diagnostics, standard_descriptor_catalog,
    standard_tags,
};
use fret_ui_assets::BuiltinAssetProvider;

fn load_story(uri: &str) -> fret_data::UiBlueprint {
    let LoadOutcome::Ready(blueprint) = load_blueprint(
        &mut BuiltinAssetProvider::new(),
        &AssetUri::new(uri).unwrap(),
    )
    .unwrap() else {
        panic!("embedded story {uri} must load synchronously");
    };
    blueprint
}

#[test]
fn game_and_hud_sources_have_no_diagnostics_and_no_hardcoded_hex() {
    let catalog = standard_descriptor_catalog();
    let files: &[(&str, &str)] = &[
        (
            "fret-ui-game/index.fret",
            include_str!("../../../../registries/fret-ui-game/index.fret"),
        ),
        (
            "fret-ui-game/components/aura_strip.fret",
            include_str!("../../../../registries/fret-ui-game/components/aura_strip.fret"),
        ),
        (
            "fret-ui-game/components/cast_bar.fret",
            include_str!("../../../../registries/fret-ui-game/components/cast_bar.fret"),
        ),
        (
            "fret-ui-game/components/party_frame.fret",
            include_str!("../../../../registries/fret-ui-game/components/party_frame.fret"),
        ),
        (
            "fret-ui-game/components/perf_overlay.fret",
            include_str!("../../../../registries/fret-ui-game/components/perf_overlay.fret"),
        ),
        (
            "fret-ui-game/components/prompt_legend.fret",
            include_str!("../../../../registries/fret-ui-game/components/prompt_legend.fret"),
        ),
        (
            "fret-ui-game/components/stat_diff_card.fret",
            include_str!("../../../../registries/fret-ui-game/components/stat_diff_card.fret"),
        ),
        (
            "fret-ui-game/components/subtitle_overlay.fret",
            include_str!("../../../../registries/fret-ui-game/components/subtitle_overlay.fret"),
        ),
        (
            "fret-ui-game/components/toast_queue.fret",
            include_str!("../../../../registries/fret-ui-game/components/toast_queue.fret"),
        ),
        (
            "fret-ui-game/components/turn_timeline.fret",
            include_str!("../../../../registries/fret-ui-game/components/turn_timeline.fret"),
        ),
        (
            "recipes/hud/index.fret",
            include_str!("../../../../registries/recipes/hud/index.fret"),
        ),
        (
            "recipes/hud/quest_tracker.fret",
            include_str!("../../../../registries/recipes/hud/quest_tracker.fret"),
        ),
        (
            "recipes/hud/resource_bar.fret",
            include_str!("../../../../registries/recipes/hud/resource_bar.fret"),
        ),
        (
            "recipes/hud/compass_bar.fret",
            include_str!("../../../../registries/recipes/hud/compass_bar.fret"),
        ),
        (
            "recipes/hud/threat_ring.fret",
            include_str!("../../../../registries/recipes/hud/threat_ring.fret"),
        ),
        (
            "recipes/hud/damage_numbers.fret",
            include_str!("../../../../registries/recipes/hud/damage_numbers.fret"),
        ),
        (
            "recipes/hud/combat_feed.fret",
            include_str!("../../../../registries/recipes/hud/combat_feed.fret"),
        ),
        (
            "recipes/hud/world_markers.fret",
            include_str!("../../../../registries/recipes/hud/world_markers.fret"),
        ),
        (
            "recipes/hud/minimap_frame.fret",
            include_str!("../../../../registries/recipes/hud/minimap_frame.fret"),
        ),
        (
            "recipes/hud/nameplate_pool.fret",
            include_str!("../../../../registries/recipes/hud/nameplate_pool.fret"),
        ),
        (
            "recipes/hud/cross_hotbar.fret",
            include_str!("../../../../registries/recipes/hud/cross_hotbar.fret"),
        ),
        (
            "recipes/hud/chat_overlay.fret",
            include_str!("../../../../registries/recipes/hud/chat_overlay.fret"),
        ),
        (
            "recipes/hud/seat_modal_host.fret",
            include_str!("../../../../registries/recipes/hud/seat_modal_host.fret"),
        ),
        (
            "recipes/hud/touch_controls.fret",
            include_str!("../../../../registries/recipes/hud/touch_controls.fret"),
        ),
        (
            "stories/game/combat_and_rpg.fret",
            include_str!("../../../../registries/stories/game/combat_and_rpg.fret"),
        ),
        (
            "stories/game/hud_kit_suite.fret",
            include_str!("../../../../registries/stories/game/hud_kit_suite.fret"),
        ),
    ];

    for (name, source) in files {
        let diagnostics = source_diagnostics(
            &DocumentIndex::new(*name, source),
            &catalog,
            &TagScope::default(),
        );
        assert!(diagnostics.is_empty(), "{name}: {diagnostics:#?}");
    }

    let quest = include_str!("../../../../registries/recipes/hud/quest_tracker.fret");
    assert!(
        !quest.contains("#ade8d9"),
        "quest_tracker.fret must use game HUD semantic tokens instead of hardcoded #ade8d9"
    );
}

#[test]
fn combat_and_rpg_story_mounts_without_optional_kits_and_passes_a11y() {
    let blueprint = load_story("@fret-ui/stories/game/combat_and_rpg.fret");
    let mut ui = FretTester::mount_with_store(
        blueprint,
        "Story",
        (912.0, 810.0),
        CONTROL_TAGS,
        DataStore::new(),
    )
    .expect("@fret-ui/game story must mount with CONTROL_TAGS alone (zero kits)");
    ui.pump(Duration::from_millis(16)).unwrap();
    check_a11y_invariants(&ui.snapshot()).unwrap();

    // Verify reduced-motion & high-contrast toggles keep clean topology and layout.
    let mut env = SurfaceEnvironment::new(ViewportMetrics::new([912.0, 810.0]), 1.0, 1.0);
    env.high_contrast = true;
    env.reduced_motion = Some(true);
    ui.store.set_surface_metrics(&ui.tree, ui.root(), env);
    ui.tree.set_reduced_motion(true);
    ui.pump(Duration::from_millis(16)).unwrap();
    check_a11y_invariants(&ui.snapshot()).unwrap();
}

#[test]
fn hud_kit_suite_mounts_interacts_and_sends_chat_message() {
    let blueprint = load_story("@fret-ui/stories/game/hud_kit_suite.fret");
    let mut ui = FretTester::mount_with_store(
        blueprint,
        "Story",
        (1024.0, 816.0),
        &standard_tags(),
        DataStore::new(),
    )
    .expect("@fret-ui/hud kit suite story must mount with standard_tags()");
    ui.pump(Duration::from_millis(16)).unwrap();
    check_a11y_invariants(&ui.snapshot()).unwrap();

    // Send a chat message through ChatOverlay's text_input -> Enter submission.
    let composer = ui
        .tree
        .find_by_key(ui.root(), "hud-chat-input")
        .expect("hud-chat-input");
    assert!(ui.tree.set_focus_in(ui.root(), composer));
    assert!(
        ui.dispatch(InputEvent::TextCommit("Ready for boss phase".into()))
            .consumed
    );
    ui.pump(Duration::from_millis(16)).unwrap();
    let enter = KeyStroke::logical(KeyCode::Enter, Default::default());
    let _ = ui.dispatch(InputEvent::KeyDown {
        stroke: enter.clone(),
        repeat: false,
    });
    let _ = ui.dispatch(InputEvent::KeyUp { stroke: enter });
    ui.pump(Duration::from_millis(16)).unwrap();
    check_a11y_invariants(&ui.snapshot()).unwrap();

    // Verify the new message rendered inside the chat log.
    let labels = Finder::Label("Ready for boss phase").find(&ui.snapshot());
    assert!(
        !labels.is_empty(),
        "submitted chat message must appear in ChatOverlay log"
    );
}

#[test]
fn game_stories_keep_party_members_and_touch_controls_reachable_at_double_text_scale() {
    for (story, scroll_key, labels) in [
        ("hud_kit_suite", "hud-kit-suite-scroll", ["Dash", "Ping"]),
        ("combat_and_rpg", "combat-and-rpg-scroll", ["Iris", "Moss"]),
    ] {
        let viewport = ViewportMetrics::new([720.0, 480.0]);
        let mut ui = FretTester::mount_with_store(
            load_story(&format!("@fret-ui/stories/game/{story}.fret")),
            "Story",
            viewport.size.into(),
            &standard_tags(),
            DataStore::new(),
        )
        .unwrap();
        let environment = SurfaceEnvironment::new(viewport, 1.0, 1.0).with_font_scale(2.0);
        ui.set_viewport(environment.viewport);
        ui.store
            .set_surface_environment(&ui.tree, ui.root(), environment);
        ui.pump(Duration::ZERO).unwrap();
        let scroll = ui.tree.find_by_key(ui.root(), scroll_key).unwrap();
        let limits = ui.tree.scroll_limit(scroll);
        assert!(limits[1] > 0.0, "{story} should scroll at 2x");
        let view = ui.tree.visual_bounds(scroll).unwrap();
        for label in labels {
            let role = if story == "hud_kit_suite" {
                SemanticsRole::Button
            } else {
                SemanticsRole::ListItem
            };
            let finder = Finder::Label(label).and(Finder::Role(role));
            let hits = finder.find(&ui.snapshot());
            let [node] = hits.as_slice() else {
                panic!("{story}: expected one {role:?} named {label}, got {hits:?}");
            };
            let node = *node;
            let target = ui.tree.visual_bounds(node).unwrap();
            ui.dispatch(InputEvent::Wheel {
                id: PointerId::Mouse,
                point: [view.x + 5.0, view.y + 5.0],
                delta: [
                    0.0,
                    target.y + target.height - (view.y + view.height) + 16.0,
                ],
                modifiers: Default::default(),
            });
            ui.pump(Duration::ZERO).unwrap();
            let target = ui.tree.visual_bounds(node).unwrap();
            assert!(
                target.height > 0.0
                    && target.y >= view.y
                    && target.y + target.height <= view.y + view.height,
                "{story}: {label} {target:?} in {view:?}"
            );
            if story == "hud_kit_suite" {
                ui.click(&finder, true).unwrap();
            }
        }
        if story == "hud_kit_suite" {
            let bars = Finder::Role(SemanticsRole::ProgressIndicator)
                .and(Finder::Label("Cooldown"))
                .find(&ui.snapshot());
            assert_eq!(bars.len(), 2);
            for bar in bars {
                let track = ui.tree.bounds(bar).unwrap();
                let cell = ui.tree.bounds(ui.tree.parent(bar).unwrap()).unwrap();
                assert!(track.width > 0.0 && track.height > 0.0, "{track:?}");
                assert!(
                    cell.height > 54.0 && track.y + track.height <= cell.y + cell.height,
                    "{cell:?} contains {track:?}"
                );
            }
        }
    }
}

#[test]
fn hud_kit_suite_projected_telemetry_remains_painted_and_field_does_not_collapse() {
    let blueprint = load_story("@fret-ui/stories/game/hud_kit_suite.fret");
    let mut ui = FretTester::mount_with_store(
        blueprint,
        "Story",
        (960.0, 640.0),
        &standard_tags(),
        DataStore::new(),
    )
    .expect("@fret-ui/hud kit suite story must mount on compact 960x640 viewport");
    ui.pump(Duration::from_millis(16)).unwrap();

    // Compact viewports must not flex-shrink the 316px HUD field down to 2px.
    let field = ui
        .tree
        .find_by_key(ui.root(), "hud-story-field")
        .expect("hud-story-field");
    let field_bounds = ui.tree.bounds(field).expect("hud-story-field bounds");
    assert!(
        field_bounds.height >= 315.0,
        "hud-story-field must keep its 316px height on compact viewports, got {field_bounds:?}"
    );

    // Projected HUD telemetry roots and slots must remain paint-eligible (`is_painted() == true`),
    // never silenced by static `aria-hidden: true` (`SemanticsFlags::HIDDEN`).
    for key in [
        "hud-threat-ring",
        "hud-threat-0",
        "hud-world-markers",
        "hud-marker-0",
        "hud-damage-numbers",
        "hud-damage-0",
        "hud-compass-0",
    ] {
        let node = ui
            .tree
            .find_by_key(ui.root(), key)
            .unwrap_or_else(|| panic!("missing HUD key {key}"));
        assert!(
            ui.tree.is_painted(node),
            "projected HUD node `{key}` must stay paint-eligible so GameHudMount projections draw"
        );
    }
}

#[test]
fn cross_hotbar_preserves_physical_gamepad_ltr_geometry_in_rtl() {
    let blueprint = load_story("@fret-ui/stories/game/hud_kit_suite.fret");
    let mut ui = FretTester::mount_with_store(
        blueprint,
        "Story",
        (1024.0, 816.0),
        &standard_tags(),
        DataStore::new(),
    )
    .expect("@fret-ui/hud kit suite story must mount");
    ui.tree.set_root_language(Direction::Rtl, None);
    ui.pump(Duration::from_millis(16)).unwrap();

    let bounds_by_label = |label: &str| {
        let node = ui
            .mounted()
            .unwrap()
            .live_nodes()
            .find(|&id| {
                ui.tree
                    .semantic_node(id)
                    .is_some_and(|sem| sem.label.as_deref() == Some(label))
            })
            .unwrap_or_else(|| panic!("missing CrossHotbar node labelled `{label}`"));
        ui.tree.bounds(node).expect("node bounds")
    };

    // Physical left trigger (LT) must stay left of right trigger (RT) even under RTL.
    let lt = bounds_by_label("LT");
    let rt = bounds_by_label("RT");
    assert!(
        lt.x < rt.x,
        "LT trigger cluster must remain physically left of RT in RTL (lt={lt:?}, rt={rt:?})"
    );

    // Physical West face button (X / Ward) must stay left of East face button (B / Roll) under RTL.
    let west = bounds_by_label("X, Ward");
    let east = bounds_by_label("B, Roll");
    assert!(
        west.x < east.x,
        "West face button must remain physically left of East face button in RTL (west={west:?}, east={east:?})"
    );
}

#[test]
fn inventory_slot_card_stacks_label_quantity_and_cooldown_vertically() {
    let blueprint = load_story("@fret-ui/stories/game/tactical_hud.fret");
    let mut ui = FretTester::mount_with_store(
        blueprint,
        "Story",
        (960.0, 720.0),
        &standard_tags(),
        DataStore::new(),
    )
    .expect("tactical HUD story must mount");
    ui.pump(Duration::from_millis(16)).unwrap();

    let text_bounds = |needle: &str| {
        let node = ui
            .mounted()
            .unwrap()
            .live_nodes()
            .find(|&id| {
                matches!(
                    ui.tree.kind(id),
                    Some(fret_core::NodeKind::Text(text)) if text.as_str() == needle
                )
            })
            .unwrap_or_else(|| panic!("missing text node `{needle}`"));
        ui.tree.bounds(node).expect("text bounds")
    };

    let label = text_bounds("Medkit");
    let qty = text_bounds("x3");
    assert!(
        qty.y >= label.y + label.height,
        "InventorySlotCard must stack quantity below label vertically instead of squishing horizontally (label={label:?}, qty={qty:?})"
    );
}
