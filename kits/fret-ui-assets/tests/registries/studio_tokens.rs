use std::time::Duration;

use fret_core::input::{PointerButton, PointerId, PointerPhase};
use fret_core::{layout::Direction, semantics::SemanticsRole};
use fret_data::DataStore;
use fret_render::Color;
use fret_test::Finder;

use super::{
    contrast_over, keyed, mount_registry_fixture, package_fixtures::part, record, registry_palette,
    set_list, text,
};

#[test]
fn studio_dark_inspector_divider_contrasts_with_adjacent_surfaces() {
    let mut ui = mount_registry_fixture(
        "studio",
        "Fixture",
        r#"@fret(1)

import { studio_dark } from "@fret_ui/studio/themes/dark.fret"

import { InspectorSection } from "@fret_ui/studio/components/inspector_section.fret"

export component Fixture() {
    InspectorSection(label: "Transform", expanded: false) @theme(apply: studio_dark)
}
"#
        .into(),
        (280.0, 80.0),
        DataStore::new(),
    );
    ui.pump(Duration::ZERO).unwrap();
    let [toggle] = Finder::Label("Transform")
        .and(Finder::Role(SemanticsRole::Button))
        .find(&ui.snapshot())
        .try_into()
        .unwrap();
    let header = ui.tree.parent(toggle).unwrap();
    let panel = ui.tree.parent(header).unwrap();
    assert_eq!(ui.mounted().unwrap().part(toggle), Some("trigger"));
    let section = ui.tree.style(header).unwrap();
    let panel = ui.tree.style(panel).unwrap();
    let palette = registry_palette("studio", "dark");
    assert_eq!(section.border_color, palette("$border.default"));
    for (name, background) in [("section", section.background), ("panel", panel.background)] {
        let ratio = contrast_over(section.border_color, background);
        assert!(
            (1.15..=1.75).contains(&ratio),
            "dark/{name}: divider {ratio:.2}:1"
        );
    }
}

#[test]
fn studio_chrome_and_density_layers_resolve_in_the_registry_namespace() {
    let mut store = DataStore::new();
    set_list(
        &mut store,
        "breadcrumbs",
        [(1_u64, "Assets"), (2, "Meshes")]
            .map(|(id, label)| record([("id", id.into()), ("label", text(label))])),
    );
    let mut ui = mount_registry_fixture(
        "studio",
        "Fixture",
        r#"@fret(1)

import { StudioTokens, studio_dark } from "@fret_ui/studio/themes/dark.fret"

import { StudioDensityTokens, compact, studio_comfortable } from "@fret_ui/studio/themes/density.fret"

import { BreadcrumbItem } from "@fret_ui/studio/components/breadcrumb.fret"

import { Icons } from "@fret_ui/icons"

import "@fret_ui/studio/index.fret" as studio

extern readonly breadcrumbs: List<BreadcrumbItem>

theme fixture_colors for StudioTokens {
    surface { frame = #CCCCCC }
}

theme fixture_density for StudioDensityTokens {
    density { row = 34px }
}

export component DensityProbe() {
    frame(key: "input-section", w: $StudioDensityTokens.density.input, h: $StudioDensityTokens.density.section)
    frame(key: "chrome-status", w: $StudioDensityTokens.density.chrome, h: $StudioDensityTokens.density.status)
}

export component Fixture() {
    col(w: 260px) @theme(apply: studio_dark) {
        frame &outer(key: "outer", h: $StudioDensityTokens.density.row, bg: $StudioTokens.surface.frame)
            @theme(apply: [fixture_colors, fixture_density])
        studio::MenuBar(key: "menu_bar")
        frame &tools(key: "tools") {
            studio::ToolStrip(tools: [{ id: 1u64, label: "Move", icon: null, shortcut: null, checked: null }])
        }
        studio::InspectorSection()
        frame &status(key: "status") {
            studio::StatusBar()
        }
        studio::Breadcrumb(items: breadcrumbs) {
            fill separator {
                icon($Icons.chevron_right, key: "custom_separator", size: 12dp, color: $StudioTokens.text.muted) {
                    when .rtl { scale_x: -1.0 }
                }
            }
        }
        row &default_density(key: "default_density") {
            studio::IconButton(key: "icon_button", label: "Reset", icon: $Icons.reset)
            DensityProbe()
        }
        row &compact(key: "compact") @theme(apply: compact) {
            studio::IconButton(key: "icon_button", label: "Reset", icon: $Icons.reset)
            DensityProbe()
        }
        row &comfortable(key: "comfortable") @theme(apply: studio_comfortable) {
            studio::IconButton(key: "icon_button", label: "Reset", icon: $Icons.reset)
            DensityProbe()
        }
    }
}
"#
        .into(),
        (260.0, 260.0),
        store,
    );
    ui.pump(Duration::ZERO).unwrap();
    let [inspector_toggle] = Finder::Label("Inspector")
        .and(Finder::Role(SemanticsRole::Button))
        .find(&ui.snapshot())
        .try_into()
        .unwrap();
    let inspector_header = ui.tree.parent(inspector_toggle).unwrap();
    assert_eq!(ui.tree.bounds(inspector_header).unwrap().height, 26.0);
    assert_eq!(ui.tree.bounds(keyed(&ui, "outer")).unwrap().height, 34.0);
    assert_eq!(ui.tree.bounds(keyed(&ui, "menu_bar")).unwrap().height, 28.0);
    for (parent, height) in [("tools", 28.0), ("status", 22.0)] {
        let [component] = ui.tree.children(keyed(&ui, parent)) else {
            panic!("expected one component in {parent}");
        };
        assert_eq!(
            ui.tree.bounds(*component).unwrap().height,
            height,
            "{parent}"
        );
    }
    for (key, [row, input, section, chrome, status]) in [
        ("default_density", [24.0, 22.0, 26.0, 28.0, 22.0]),
        ("compact", [20.0, 20.0, 24.0, 26.0, 20.0]),
        ("comfortable", [28.0, 26.0, 30.0, 32.0, 24.0]),
    ] {
        let parent = keyed(&ui, key);
        for (part, expected) in [
            ("icon_button", [row, row]),
            ("input-section", [input, section]),
            ("chrome-status", [chrome, status]),
        ] {
            let node = ui.tree.find_by_key(parent, part).unwrap();
            let bounds = ui.tree.bounds(node).unwrap();
            assert_eq!([bounds.width, bounds.height], expected, "{key}/{part}");
        }
    }
    let frame = ui.tree.style(keyed(&ui, "menu_bar")).unwrap().background;
    assert_eq!(frame, Color::from_hex("#1B1B1B").unwrap());
    let outer = ui.tree.style(keyed(&ui, "outer")).unwrap().background;
    assert_eq!(outer, Color::from_hex("#CCCCCC").unwrap());
    assert_ne!(frame, outer);

    let separator = ui.tree.find_by_key(ui.root(), "custom_separator").unwrap();
    let bounds = ui.tree.bounds(separator).unwrap();
    assert_eq!([bounds.width, bounds.height], [12.0, 12.0]);
    let palette = registry_palette("studio", "dark");
    assert_eq!(
        ui.tree.style(separator).unwrap().text_color,
        palette("$text.muted")
    );
    ui.tree.set_root_language(Direction::Rtl, Some("ar".into()));
    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.tree.world_affine(separator).unwrap().to_cols_array()[0] < -0.99);
}

#[test]
fn studio_split_divider_animates_only_the_hover_paint() {
    let mut ui = mount_registry_fixture(
        "studio",
        "Fixture",
        r#"@fret(1)

import { studio_dark } from "@fret_ui/studio/themes/dark.fret"

import { SplitPanel } from "@fret_ui/studio/components/split_panel.fret"

export component Fixture() {
    SplitPanel(w: 240px, h: 100px) @theme(apply: studio_dark)
}
"#
        .into(),
        (240.0, 100.0),
        DataStore::new(),
    );
    ui.pump(Duration::ZERO).unwrap();
    let divider = part(&ui, "handle");
    let rect = ui.tree.bounds(divider).unwrap();
    let middle = rect.y + rect.height * 0.5;
    let center = [rect.x + rect.width * 0.5, middle];
    let paint = |ui: &fret_test::FretTester| ui.tree.style(divider).unwrap().border_color;
    assert_eq!(rect.width, 1.0);
    let palette = registry_palette("studio", "dark");
    let resting = palette("$border.separator");
    let hover = palette("$accent.text");
    assert_eq!(
        ui.tree.hit_test(ui.root(), [rect.x - 3.25, middle]),
        Some(divider)
    );
    assert_ne!(
        ui.tree.hit_test(ui.root(), [rect.x - 3.75, middle]),
        Some(divider)
    );

    let target = Finder::Id(divider);
    ui.hover(&target, true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(paint(&ui), resting);
    ui.pump(Duration::from_millis(45)).unwrap();
    assert_ne!(paint(&ui), resting);
    assert_ne!(paint(&ui), hover);
    assert_eq!(ui.tree.bounds(divider).unwrap(), rect);
    ui.pump(Duration::from_millis(45)).unwrap();
    assert_eq!(paint(&ui), hover);
    ui.pump(Duration::from_millis(50)).unwrap();
    assert_eq!(paint(&ui), hover);

    let away = PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [4.0, middle]);
    ui.dispatch(away.clone());
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(paint(&ui), resting);
    ui.hover(&target, true).unwrap();
    ui.pump(Duration::from_millis(45)).unwrap();
    ui.dispatch(away.clone());
    ui.pump(Duration::from_millis(200)).unwrap();
    assert_eq!(paint(&ui), resting);

    ui.hover(&target, true).unwrap();
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, center));
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(paint(&ui), palette("$border.focus"));
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, center));
    ui.dispatch(away);
    ui.pump(Duration::ZERO).unwrap();

    ui.tree.set_reduced_motion(true);
    ui.hover(&target, true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(paint(&ui), hover);
}
