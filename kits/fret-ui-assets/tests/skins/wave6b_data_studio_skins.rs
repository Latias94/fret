use std::time::Duration;

use fret_core::{
    InputEvent, KeyCode, KeyStroke, NodeId, PointerButton, PointerId, PseudoState,
    input::{NavDirection, PointerPhase},
    semantics::{SemanticsFlags, SemanticsRole},
};
use fret_data::DataStore;
use fret_render::Color;
use fret_test::{Finder, FretTester};

use super::common::unique;
use crate::package_fixtures::part;

fn mount(imports: &str, body: &str) -> FretTester {
    let source = format!(
        r#"@fret(1)
{imports}
export component Fixture() {{
    col(w: 440px, pad: 12px, gap: 12px) {{
        {body}
    }}
}}
"#
    );
    let blueprint = crate::package_fixtures::fixture(&source);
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
import "@fret_ui/app/themes/high_contrast.fret"
import "@fret_ui/app/components/data_grid.fret"
import "@fret_ui/app/components/scroll_area.fret"
"#;

#[test]
fn high_contrast_grid_drop_target_wins_over_hover_and_selected_hover() {
    let mut ui = mount(
        HC_APP,
        r#"
DataGrid() @theme(apply: high_contrast) {
    fill tile {
        frame(key: "drop-target", skin: GridTileSkin, w: 70px, h: 42px)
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
ScrollArea(orientation: "both", visibility: "always", w: 180px, h: 96px) @theme(apply: high_contrast) {
    override part viewport { bg: #000000 }
    frame(w: 540px, h: 320px)
}
"#,
    );
    for (axis, track, thumb) in [
        (1, "vertical_track", "vertical_thumb"),
        (0, "horizontal_track", "horizontal_thumb"),
    ] {
        let track = part(&ui, track);
        let thumb = part(&ui, thumb);
        let rect = ui.tree.bounds(track).unwrap();
        let thumb_rect = ui.tree.bounds(thumb).unwrap();
        let mut point = [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5];
        let track_end = [rect.x + rect.width, rect.y + rect.height][axis];
        let thumb_end = [
            thumb_rect.x + thumb_rect.width,
            thumb_rect.y + thumb_rect.height,
        ][axis];
        // Avoid the corner where both tracks overlap.
        point[axis] = (thumb_end + track_end) * 0.5;
        assert!(point[axis] > thumb_end && point[axis] < track_end);
        assert_eq!(ui.tree.hit_test(ui.root(), point), Some(track));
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
        import "@fret_ui/app/themes/light.fret"
        import "@fret_ui/app/components/combobox.fret"
        "#,
        r#"Combobox(value: null, open: true, items: [{ id: 1u64, label: "Scene" }])"#,
    );
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Down));
    let option = part(&ui, "option");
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
                import "@fret_ui/app/themes/{theme}.fret"
                import "@fret_ui/app/components/data_table.fret"
                "#
            ),
            &format!(
                r#"
DataTable(viewport_height: 120, rows: [{{ id: 1u64, cells: [{{ id: 1u64, label: "Readme" }}] }}])
    @theme(apply: {theme})
"#
            ),
        );
        for key in ["row", "cell"] {
            let node = part(&ui, key);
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
        import "@fret_ui/studio/themes/light.fret"
        import "@fret_ui/studio/components/property_row.fret"
        "#,
        r#"
PropertyRow(label: "Exposure", mixed: true, keyframe_state: .Driven, reason: "Driven by lighting rig")
PropertyRow(label: "Gain", keyframe_state: .Animated)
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
            matches!(ui.tree.text_content(node), Some(fret_core::text::TextContent::Plain(text)) if text == "Driven by lighting rig")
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
        import "@fret_ui/studio/themes/light.fret"
        import "@fret_ui/studio/components/dock_tab_bar.fret"
        "#,
        r#"
DockTabBar(
    active: 1u64,
    group_focused: false,
    tabs: [{ id: 1u64, label: "Scene", dirty: true, closable: true }],
)
"#,
    );
    let tab = part(&ui, "tab");
    let dirty = part(&ui, "dirty_indicator");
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
        import "@fret_ui/studio/themes/light.fret"
        import "@fret_ui/studio/components/command_palette.fret"
        "#,
        r#"
CommandPalette(open: false, query: "") {
    fill trigger {
        button(value: "Commands", a11y_label: "Commands", key: "custom-trigger", w: 96px, h: 24px)
    }
}
button(value: "Next", a11y_label: "Next", key: "after-trigger", w: 96px, h: 24px)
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
        import "@fret_ui/studio/themes/light.fret"
        import "@fret_ui/studio/components/asset_grid.fret"
        "#,
        r#"
AssetGrid(virtualized: true, content_height: 112px) {
    fill virtual_rows {
        row() {
            AssetTile(asset_key: 1u64, label: "Scene", w: 90px, h: 54px) as part option = option
            AssetTile(asset_key: 2u64, label: "Texture", w: 90px, h: 54px) as part option = option
        }
    }
}
button(a11y_label: "Next", key: "after-grid", h: 24px)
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
        import "@fret_ui/studio/themes/light.fret"
        import "@fret_ui/studio/components/devtools.fret"
        "#,
        "DevTools()",
    );
    for (key, tab, panel) in [
        (KeyCode::Tab, "Elements", "elements"),
        (KeyCode::Arrow(NavDirection::Right), "Cascade", "cascade"),
        (KeyCode::End, "Performance", "performance"),
        (KeyCode::Arrow(NavDirection::Left), "Events", "events"),
        (KeyCode::Home, "Elements", "elements"),
    ] {
        press_key(&mut ui, key);
        let node = unique(
            &ui,
            Finder::Role(SemanticsRole::Tab).and(Finder::Label(tab)),
        );
        assert_eq!(ui.tree.focused(), Some(node), "{tab}");
        assert!(
            ui.tree.pseudo_state(node).contains(PseudoState::SELECTED),
            "{tab}"
        );
        let panel = part(&ui, panel);
        assert!(
            !ui.tree
                .semantic_flags(panel)
                .contains(SemanticsFlags::HIDDEN),
            "{tab} panel is hidden"
        );
    }
    press_key(&mut ui, KeyCode::Tab);
    assert_eq!(
        ui.tree.focused(),
        Some(unique(
            &ui,
            Finder::Role(SemanticsRole::Button).and(Finder::Label("Pick an element"))
        ))
    );
}
