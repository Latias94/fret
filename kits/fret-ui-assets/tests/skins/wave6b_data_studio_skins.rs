use std::time::Duration;

use fret_core::{
    InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, PointerButton, PointerId, PseudoState,
    input::{NavDirection, PointerPhase},
    semantics::{SemanticsFlags, SemanticsRole},
};
use fret_data::{
    DataStore,
    asset::{
        AssetBytes, AssetProvider, AssetUri, CompositeAssetProvider, LoadOutcome,
        MemoryAssetProvider, load_blueprint,
    },
};
use fret_render::Color;
use fret_test::FretTester;
use fret_ui_assets::BuiltinAssetProvider;

fn mount(imports: &str, body: &str) -> FretTester {
    let source = format!(
        r#"@fret(1)
{imports}
template Fixture {{
    col {{
        width: 440px
        padding: 12px
        gap: 12px
        {body}
    }}
}}
"#
    );
    let builtin = BuiltinAssetProvider::new();
    let mut memory = MemoryAssetProvider::new(builtin.package_roots().clone());
    let uri = AssetUri::new("wave6b.fret").unwrap();
    memory
        .insert(uri.as_str(), AssetBytes::Shared(source.into_bytes().into()))
        .unwrap();
    let mut assets = CompositeAssetProvider::new(memory, builtin).unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &uri).unwrap() else {
        panic!("expected the embedded fixture to load");
    };
    let tags = [
        fret_base::CONTROL_TAGS,
        &[fret_grid::DATA_GRID_TAG],
        &[fret_table::DATA_TABLE_TAG],
        fret_devtools::DevToolsParts::TAGS,
    ]
    .concat();
    let mut ui = FretTester::mount_with_store(
        blueprint,
        "Fixture",
        (440.0, 420.0),
        &tags,
        DataStore::new(),
    )
    .unwrap();
    settle(&mut ui);
    ui
}

fn settle(ui: &mut FretTester) {
    for _ in 0..3 {
        ui.pump(Duration::from_millis(80)).unwrap();
    }
}

fn keyed(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn press_key(ui: &mut FretTester, code: KeyCode) {
    let stroke = KeyStroke::logical(code, Default::default());
    ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke });
    settle(ui);
}

fn contrast(first: Color, second: Color) -> f32 {
    let luminance = |color: Color| 0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b;
    let (first, second) = (luminance(first), luminance(second));
    (first.max(second) + 0.05) / (first.min(second) + 0.05)
}

const HC_APP: &str = r#"
import "@fret-ui/app/themes/high_contrast.fret"
import "@fret-ui/app/components/data_grid.fret"
import "@fret-ui/app/components/scroll_area.fret"
"#;

#[test]
fn high_contrast_grid_drop_target_wins_over_hover_and_selected_hover() {
    let mut ui = mount(
        HC_APP,
        r#"
        DataGrid() {
            slot tile {
                box {
                    key: "drop-target"
                    class: "app-data-grid-tile"
                    width: 70px
                    height: 42px
                }
            }
        }
        "#,
    );
    let tile = keyed(&ui, "drop-target");
    ui.tree.set_pseudo_state(tile, PseudoState::HOVERED, true);
    for selected in [false, true] {
        ui.tree
            .set_pseudo_state(tile, PseudoState::SELECTED, selected);
        ui.tree
            .set_pseudo_state(tile, PseudoState::DRAG_OVER, false);
        settle(&mut ui);
        let hover = ui.tree.style(tile).unwrap().border_color;
        ui.tree.set_pseudo_state(tile, PseudoState::DRAG_OVER, true);
        settle(&mut ui);
        let drop = ui.tree.style(tile).unwrap();
        assert_ne!(drop.border_color, hover);
        assert!(contrast(drop.border_color, drop.background) >= 3.0);
    }
}

#[test]
fn hovered_scroll_track_keeps_three_to_one_contrast_with_idle_thumb() {
    let mut ui = mount(
        HC_APP,
        r#"
        ScrollArea(orientation: "both", visibility: "always") {
            root { width: 180px; height: 96px }
            style (::part(viewport)) { bg: #000000 }
            box { width: 540px; height: 320px; flex-shrink: 0 }
        }
        "#,
    );
    for key in ["scroll_area_track", "scroll_area_horizontal_track"] {
        let track = keyed(&ui, key);
        let thumb = ui.tree.children(track)[0];
        let rect = ui.tree.bounds(track).unwrap();
        let thumb_rect = ui.tree.bounds(thumb).unwrap();
        let point = [rect.x + rect.width - 2.0, rect.y + rect.height - 2.0];
        assert!(
            point[0] > thumb_rect.x + thumb_rect.width
                || point[1] > thumb_rect.y + thumb_rect.height
        );
        ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
        settle(&mut ui);
        assert!(ui.tree.pseudo_state(track).contains(PseudoState::HOVERED));
        assert!(!ui.tree.pseudo_state(thumb).contains(PseudoState::HOVERED));
        let track_fill = ui.tree.style(track).unwrap().background;
        assert!(contrast(track_fill, Color::BLACK) >= 3.0);
        assert!(contrast(ui.tree.style(thumb).unwrap().background, track_fill) >= 3.0);
    }
}

#[test]
fn combobox_option_keeps_its_active_indicator_during_pointer_press() {
    let mut ui = mount(
        r#"
        import "@fret-ui/app/themes/light.fret"
        import "@fret-ui/app/components/combobox.fret"
        "#,
        r#"Combobox(value: null, open: true, items: [{ id: "a", label: "Scene" }])"#,
    );
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Down));
    let option = keyed(&ui, "combobox_option");
    let edge = |ui: &FretTester| {
        ui.tree
            .style(option)
            .unwrap()
            .decoration
            .and_then(|decoration| {
                decoration
                    .shadows
                    .iter()
                    .find(|shadow| shadow.inset && shadow.spread > 0.0)
                    .copied()
            })
    };
    assert_eq!(ui.tree.state_attr(option, "data-active"), Some("true"));
    let highlighted = edge(&ui).unwrap();
    let rect = ui.tree.visual_bounds(option).unwrap();
    let point = [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5];
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point));
    settle(&mut ui);
    assert!(ui.tree.pseudo_state(option).contains(PseudoState::ACTIVE));
    assert_eq!(ui.tree.state_attr(option, "data-active"), Some("true"));
    assert_eq!(edge(&ui).unwrap(), highlighted);
}

#[test]
fn table_selection_stays_visible_when_hovered_without_keyboard_focus() {
    for theme in ["light", "dark", "high_contrast"] {
        let mut ui = mount(
            &format!(
                r#"
                import "@fret-ui/app/themes/{theme}.fret"
                import "@fret-ui/app/components/data_table.fret"
                "#
            ),
            r#"
            DataTable(viewport_height: 120) {
                slot row {
                    box {
                        key: "row"
                        class: "app-data-table-row"
                        height: 30px
                        text("Readme") {
                            key: "cell"
                            class: "app-data-table-cell"
                        }
                    }
                }
            }
            "#,
        );
        for key in ["row", "cell"] {
            let node = keyed(&ui, key);
            ui.tree.set_pseudo_state(node, PseudoState::HOVERED, true);
            settle(&mut ui);
            let hovered = ui.tree.style(node).unwrap().background;
            ui.tree.set_pseudo_state(node, PseudoState::SELECTED, true);
            settle(&mut ui);
            let selection = ui.tree.style(node).unwrap();
            assert_ne!(selection.background, hovered, "{theme}/{key}");
            assert!(
                selection.decoration.as_ref().is_some_and(|decoration| {
                    decoration.shadows.iter().any(|shadow| {
                        shadow.inset
                            && shadow.spread > 0.0
                            && contrast(shadow.color, hovered) >= 3.0
                            && contrast(shadow.color, selection.background) >= 3.0
                    })
                }),
                "{theme}/{key}: selection needs a distinguishable edge"
            );
            if key == "cell" {
                assert!(
                    contrast(selection.text_color, selection.background) >= 4.5,
                    "{theme}: selected cell text must remain readable"
                );
            }
        }
    }
}

#[test]
fn studio_property_exposes_state_and_a_copyable_reason() {
    let ui = mount(
        r#"
        import "@fret-ui/studio/themes/light.fret"
        import "@fret-ui/studio/components/property_row.fret"
        "#,
        r#"
        PropertyRow(label: "Exposure", mixed: true, keyframe_state: Driven,
            reason: "Driven by lighting rig")
        PropertyRow(label: "Gain", keyframed: true)
        "#,
    );
    let assert_status = |label: &str| {
        assert!(
            ui.tree.node_ids().any(|node| {
                ui.tree.semantic_node(node).is_some_and(|semantic| {
                    semantic.role == SemanticsRole::Status
                        && semantic.label.as_deref() == Some(label)
                })
            }),
            "missing status {label}"
        );
    };
    for label in [
        "Exposure: Driven",
        "Exposure: Mixed values",
        "Gain: Animated",
    ] {
        assert_status(label);
    }
    let reason = ui
        .tree
        .node_ids()
        .find(|&node| {
            matches!(ui.tree.kind(node), Some(NodeKind::Text(text)) if text == "Driven by lighting rig")
        })
        .unwrap();
    assert!(ui.tree.is_text_selectable(reason));
    let bounds = ui.tree.visual_bounds(reason).unwrap();
    assert!(bounds.width > 0.0 && bounds.height >= 12.0);
}

#[test]
fn studio_dock_tab_announces_unsaved_changes_and_centers_the_dot() {
    let ui = mount(
        r#"
        import "@fret-ui/studio/themes/light.fret"
        import "@fret-ui/studio/components/dock_tab_bar.fret"
        "#,
        r#"
        DockTabBar(active: "scene", group_focused: false,
            tabs: [{ id: "scene", label: "Scene", dirty: true, closable: true }])
        "#,
    );
    let tab = keyed(&ui, "tab");
    let dirty = keyed(&ui, "dirty");
    let sem = ui.tree.semantic_node(tab).unwrap();
    assert_eq!(sem.role, SemanticsRole::Tab);
    assert!(sem.label.unwrap().contains("unsaved changes"));
    let tab = ui.tree.visual_bounds(tab).unwrap();
    let dirty = ui.tree.visual_bounds(dirty).unwrap();
    assert!((tab.y + tab.height * 0.5 - (dirty.y + dirty.height * 0.5)).abs() <= 1.0);
}

#[test]
fn studio_command_palette_custom_trigger_is_the_only_tab_stop() {
    let mut ui = mount(
        r#"
        import "@fret-ui/studio/themes/light.fret"
        import "@fret-ui/studio/components/command_palette.fret"
        "#,
        r#"
        CommandPalette(open: false, query: "") {
            slot trigger {
                button("Commands") { key: "custom-trigger"; height: 24px }
            }
        }
        button("Next") { key: "after-trigger"; height: 24px }
        "#,
    );
    let trigger = keyed(&ui, "custom-trigger");
    let after = keyed(&ui, "after-trigger");
    press_key(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(trigger));
    press_key(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(after));
}

#[test]
fn studio_virtual_asset_grid_keeps_one_tab_stop_and_moves_its_active_option() {
    let mut ui = mount(
        r#"
        import "@fret-ui/studio/themes/light.fret"
        import "@fret-ui/studio/components/asset_grid.fret"
        "#,
        r#"
        AssetGrid(virtualized: true, content_height: 112) {
            row {
                AssetTile(asset_key: "a", label: "Scene") {
                    root { width: 90px; height: 54px }
                }
                AssetTile(asset_key: "b", label: "Texture") {
                    root { width: 90px; height: 54px }
                }
            }
        }
        button("Next") { key: "after-grid"; height: 24px }
        "#,
    );
    let grid = keyed(&ui, "assets-listbox");
    press_key(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(grid));
    let active = |ui: &FretTester| ui.tree.semantic_node(grid).unwrap().active_descendant;
    press_key(&mut ui, KeyCode::Home);
    let first = active(&ui).unwrap();
    let first = ui.tree.semantic_node(first).unwrap();
    assert_eq!(first.position_in_set, Some(1));
    assert_eq!(first.size_of_set, Some(2));
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Down));
    let second = active(&ui).unwrap();
    assert_eq!(
        ui.tree.semantic_node(second).unwrap().position_in_set,
        Some(2)
    );
    press_key(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(keyed(&ui, "after-grid")));
}

#[test]
fn studio_devtools_tabs_use_roving_keyboard_focus() {
    let mut ui = mount(
        r#"
        import "@fret-ui/studio/themes/light.fret"
        import "@fret-ui/studio/components/devtools.fret"
        "#,
        "DevTools()",
    );
    for (key, tab) in [
        (KeyCode::Tab, "elements"),
        (KeyCode::Arrow(NavDirection::Right), "cascade"),
        (KeyCode::End, "perf"),
        (KeyCode::Arrow(NavDirection::Left), "events"),
        (KeyCode::Home, "elements"),
    ] {
        press_key(&mut ui, key);
        let node = keyed(&ui, &format!("devtools-tab-{tab}"));
        assert_eq!(ui.tree.focused(), Some(node), "{tab}");
        assert!(
            ui.tree.pseudo_state(node).contains(PseudoState::SELECTED),
            "{tab}"
        );
        let panel = keyed(&ui, &format!("devtools-panel-{tab}"));
        assert!(
            !ui.tree
                .semantic_flags(panel)
                .contains(SemanticsFlags::HIDDEN),
            "{tab} panel is hidden"
        );
    }
    press_key(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(keyed(&ui, "devtools_pick")));
}
