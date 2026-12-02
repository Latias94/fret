use std::time::Duration;

use fret_core::{
    EditMode, InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, NodeKind, PointerButton,
    PointerId, UiAction, UiValue,
    behaviors::LayerKind,
    input::PointerPhase,
    layout::{Display, Length},
    semantics::{Orientation, SemanticsFlags, SemanticsRole},
    text::TextVerticalAlign,
};
use fret_data::DataStore;
use fret_grid::{GridItem, GridMounts, GridSection};
use fret_render::{Color, DrawCmd, GlyphRunSource};
use fret_table::{ColumnDef, Row, TableRowKey, Tables, WindowRequest};
use fret_test::{Finder, FretTester};

use super::{mount_registry_fixture, record};

fn mount(
    registry: &'static str,
    theme: &str,
    imports: &str,
    body: &str,
    store: DataStore,
) -> FretTester {
    let source = format!(
        r#"
        import "@fret-ui/{registry}/themes/{theme}.fret"
        {imports}
        template Fixture {{
            box width=360 height=420 flex-direction=column align-items=start padding=8 gap=8 {{
                {body}
            }}
        }}
        "#
    );
    mount_registry_fixture(registry, "Fixture", source, (360.0, 420.0), store)
}

fn keyed(tester: &FretTester, key: &str) -> NodeId {
    tester
        .tree
        .find_by_key(tester.root(), key)
        .unwrap_or_else(|| panic!("missing fixture node `{key}`"))
}

fn only(tester: &FretTester, finder: &Finder<'_>) -> NodeId {
    let [node] = finder.find(&tester.snapshot()).try_into().unwrap();
    node
}

fn key(tester: &mut FretTester, key: KeyCode) {
    let response = tester.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(key.clone(), Default::default()),
        repeat: false,
    });
    assert!(response.consumed, "{key:?}");
}

fn center(tester: &FretTester, node: NodeId) -> [f32; 2] {
    let bounds = tester.tree.bounds(node).unwrap();
    [
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    ]
}

fn ring_width(tester: &FretTester, node: NodeId) -> f32 {
    tester
        .tree
        .style(node)
        .unwrap()
        .decoration
        .map_or(0.0, |decoration| decoration.ring_width)
}

fn records(rows: &[(&str, &str)]) -> UiValue {
    UiValue::List(
        rows.iter()
            .map(|&(id, label)| record([("id", id.into()), ("label", label.into())]))
            .collect(),
    )
}

#[test]
fn inspector_disclosure_uses_local_state_or_a_writable_host_path() {
    let mut store = DataStore::new();
    let expanded = store.path("host.expanded");
    assert!(store.set(expanded, false.into()));
    let mut tester = mount(
        "studio",
        "light",
        r#"import "@fret-ui/studio/components/inspector_section.fret""#,
        r#"
        use InspectorSection id=local label="Local" {
            text "Local body"
        }
        use InspectorSection id=controlled label="Controlled" expanded="{host.expanded}" {
            text "Controlled body"
        }
        "#,
        store,
    );
    tester.pump(Duration::ZERO).unwrap();
    let local = Finder::Label("Local").and(Finder::Role(SemanticsRole::Button));
    let controlled = Finder::Label("Controlled").and(Finder::Role(SemanticsRole::Button));
    let assert_expanded = |tester: &FretTester, finder: &Finder<'_>, expanded: bool| {
        let button = only(tester, finder);
        let header = tester.tree.parent(button).unwrap();
        let section = tester.tree.parent(header).unwrap();
        let body = tester.tree.find_by_key(section, "body").unwrap();
        let semantic = tester.tree.semantic_node(button).unwrap();
        assert_eq!(semantic.role, SemanticsRole::Button);
        assert_eq!(semantic.flags.contains(SemanticsFlags::EXPANDED), expanded);
        assert_eq!(
            semantic.flags.contains(SemanticsFlags::COLLAPSED),
            !expanded
        );
        assert_eq!(
            tester.tree.style(body).unwrap().display == Display::Flex,
            expanded
        );
    };
    assert_expanded(&tester, &local, true);
    assert_expanded(&tester, &controlled, false);

    tester.click(&local, true).unwrap();
    tester.pump(Duration::ZERO).unwrap();
    assert_expanded(&tester, &local, false);
    tester.click(&local, true).unwrap();
    tester.pump(Duration::ZERO).unwrap();
    assert_expanded(&tester, &local, true);
    assert!(tester.take_output().actions.is_empty());

    tester.click(&controlled, true).unwrap();
    tester.pump(Duration::ZERO).unwrap();
    assert_expanded(&tester, &controlled, false);
    assert!(matches!(
        tester.take_output().actions.as_slice(),
        [UiAction::SetPath { path, mode: EditMode::Absolute(UiValue::Bool(true)), .. }] if *path == expanded
    ));
    assert!(tester.store.set(expanded, true.into()));
    tester.pump(Duration::ZERO).unwrap();
    assert_expanded(&tester, &controlled, true);
}

#[test]
fn embedded_toast_paints_its_dismiss_icon_on_the_first_frame() {
    let mut tester = mount(
        "app",
        "light",
        r#"import "@fret-ui/app/components/toast.fret""#,
        r#"use Toast open=#true on_dismiss="test.dismiss""#,
        DataStore::new(),
    );
    tester.pump(Duration::ZERO).unwrap();
    let panel = keyed(&tester, "toast-panel");
    let dismiss = keyed(&tester, "toast-dismiss");
    let bounds = tester.tree.bounds(dismiss).unwrap();
    assert_eq!(tester.tree.style(panel).unwrap().opacity, 1.0);
    assert!(!tester.tree.animation_running(panel));
    assert!(tester.draw_list().commands().iter().any(|command| {
        matches!(command, DrawCmd::GlyphRun { source: GlyphRunSource::Icon { bounds: icon, .. }, .. }
            if bounds.contains(icon.x + icon.width * 0.5, icon.y + icon.height * 0.5))
    }));
}

#[test]
fn vertical_slider_drags_up_and_fills_from_the_bottom() {
    let mut store = DataStore::new();
    let value = store.path("host.level");
    assert!(store.set(value, 25.0.into()));
    let mut tester = mount(
        "app",
        "light",
        r#"import "@fret-ui/app/components/slider.fret""#,
        r#"use Slider value="{host.level}" orientation=vertical"#,
        store,
    );
    tester.pump(Duration::ZERO).unwrap();
    let slider = keyed(&tester, "slider");
    let track = tester.tree.bounds(keyed(&tester, "slider-track")).unwrap();
    let thumb = tester.tree.bounds(keyed(&tester, "slider-thumb")).unwrap();
    let fill = tester.tree.bounds(keyed(&tester, "slider-fill")).unwrap();
    assert_eq!(
        tester.tree.semantic_node(slider).unwrap().orientation,
        Some(Orientation::Vertical)
    );
    assert_eq!(track.width, 6.0);
    assert!(track.height >= 120.0);
    assert_eq!(fill.width, track.width);
    assert!((fill.height - track.height * 0.25).abs() < 0.01);
    assert!(((fill.y + fill.height) - (track.y + track.height)).abs() < 0.01);

    tester
        .drag(
            &Finder::Key("slider-thumb"),
            [0.0, -0.5 * (track.height - thumb.height)],
            true,
        )
        .unwrap();
    assert!(tester.take_output().actions.iter().any(|action| {
        matches!(action, UiAction::SetPath { path, mode: EditMode::Absolute(UiValue::F64(new)), .. }
            if *path == value && *new == 75.0)
    }));
}

#[test]
fn field_text_is_centered_and_only_keyboard_focus_draws_the_frame_ring() {
    let mut store = DataStore::new();
    let name = store.path("host.name");
    let count = store.path("host.count");
    assert!(store.set(name, "Atlas".into()));
    assert!(store.set(count, 8.into()));
    let mut tester = mount(
        "app",
        "light",
        r#"import "@fret-ui/app/components/field.fret""#,
        r#"
        button id=before width=70 height=28 aria-label="Before"
        use Input label="Project" value="{host.name}"
        use NumberField label="Samples" value="{host.count}"
        "#,
        store,
    );
    tester.pump(Duration::ZERO).unwrap();
    let input = keyed(&tester, "input");
    let frame = tester.tree.parent(input).unwrap();
    for id in [input, keyed(&tester, "number-input")] {
        assert_eq!(
            tester.tree.text_vertical_align(id),
            TextVerticalAlign::Center
        );
        assert_eq!(tester.tree.style(id).unwrap().padding.top, Length::Px(0.0));
    }
    tester.click(&Finder::Key("input"), true).unwrap();
    tester.pump(Duration::ZERO).unwrap();
    assert_eq!(tester.tree.focused(), Some(input));
    assert_eq!(ring_width(&tester, frame), 0.0);

    tester.click(&Finder::Key("before"), true).unwrap();
    key(&mut tester, KeyCode::Tab);
    tester.pump(Duration::ZERO).unwrap();
    assert_eq!(tester.tree.focused(), Some(input));
    assert_eq!(ring_width(&tester, frame), 2.0);
}

#[test]
fn segmented_control_paints_press_immediately_and_reserves_the_ring_for_keyboard() {
    let mut store = DataStore::new();
    let selected = store.path("host.selected");
    let items = store.path("host.items");
    assert!(store.set(selected, "preview".into()));
    assert!(store.set(items, records(&[("preview", "Preview")])));
    let mut tester = mount(
        "app",
        "light",
        r#"import "@fret-ui/app/components/segmented_control.fret""#,
        r#"
        button id=before width=70 height=28 aria-label="Before"
        use SegmentedControl items="{host.items}" selected="{host.selected}"
        "#,
        store,
    );
    tester.pump(Duration::ZERO).unwrap();
    let segment = keyed(&tester, "segment");
    tester.hover(&Finder::Key("segment"), true).unwrap();
    tester.pump(Duration::from_millis(120)).unwrap();
    let point = center(&tester, segment);
    let button = PointerButton::Primary;
    tester.dispatch(PointerPhase::Down(button).at(PointerId::Mouse, point));
    tester.pump(Duration::ZERO).unwrap();
    assert_eq!(
        tester.tree.style(segment).unwrap().background,
        Color::from_srgb8(250, 250, 250, 255)
    );
    assert_eq!(tester.tree.focused(), Some(segment));
    assert_eq!(ring_width(&tester, segment), 0.0);
    tester.dispatch(PointerPhase::Up(button).at(PointerId::Mouse, point));

    tester.click(&Finder::Key("before"), true).unwrap();
    key(&mut tester, KeyCode::Tab);
    tester.pump(Duration::ZERO).unwrap();
    assert_eq!(tester.tree.focused(), Some(segment));
    assert_eq!(ring_width(&tester, segment), 2.0);
}

#[test]
fn datagrid_viewport_is_a_tab_stop_and_routes_arrow_navigation() {
    let mut tester = mount(
        "app",
        "light",
        r#"import "@fret-ui/app/components/data_grid.fret""#,
        r#"
        button id=before width=70 height=28 aria-label="Before"
        use DataGrid
        button id=after width=70 height=28 aria-label="After"
        "#,
        DataStore::new(),
    );
    let mut grids = GridMounts::default();
    tester
        .pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
            assert!(
                grids
                    .apply_delta(tree, store, Some(mount), delta, |_, _| {})
                    .is_empty()
            );
        })
        .unwrap();
    let viewport = keyed(&tester, "data-grid-viewport");
    let grid = grids.get_mut(viewport).unwrap();
    grid.set_sections(vec![GridSection {
        category: None,
        items: vec![GridItem {
            key: "atlas".into(),
            value: "Atlas".into(),
        }],
    }])
    .unwrap();
    let bounds = tester.tree.bounds(viewport).unwrap();
    grid.set_viewport([f64::from(bounds.width), f64::from(bounds.height)])
        .unwrap();
    grid.sync_nodes(&mut tester.tree, viewport, &[], |_, _| {})
        .unwrap();
    tester.pump(Duration::ZERO).unwrap();

    key(&mut tester, KeyCode::Tab);
    assert_eq!(tester.tree.focused(), Some(keyed(&tester, "before")));
    key(&mut tester, KeyCode::Tab);
    assert_eq!(tester.tree.focused(), Some(viewport));
    let response = tester.dispatch_with(
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Arrow(NavDirection::Right), Default::default()),
            repeat: false,
        },
        |tree, event, response| assert!(grid.handle_selection_input(tree, event, response)),
    );
    assert!(response.consumed);
    assert_eq!(
        grid.selection_cursor().map(|key| key.as_str()),
        Some("atlas")
    );
    key(&mut tester, KeyCode::Tab);
    assert_eq!(tester.tree.focused(), Some(keyed(&tester, "after")));
}

#[test]
fn command_palette_shows_empty_state_only_when_the_query_has_no_matches() {
    let mut store = DataStore::new();
    let items = store.path("host.commands");
    assert!(store.set(
        items,
        records(&[("png", "Export PNG"), ("jpg", "Export JPEG")])
    ));
    let mut tester = mount(
        "app",
        "light",
        r#"import "@fret-ui/app/components/command_palette.fret""#,
        r#"use CommandPalette presentation=embedded open=#true items="{host.commands}""#,
        store,
    );
    tester.pump(Duration::ZERO).unwrap();
    let results = Finder::Key("command-palette-item");
    let empty = Finder::Label("No matching commands");
    assert_eq!(results.find(&tester.snapshot()).len(), 2);
    assert!(empty.find(&tester.snapshot()).is_empty());

    tester
        .click(&Finder::Key("command-palette-search"), true)
        .unwrap();
    tester.dispatch(InputEvent::TextCommit("zzz".into()));
    tester.pump(Duration::ZERO).unwrap();
    assert!(results.find(&tester.snapshot()).is_empty());
    assert_eq!(empty.find(&tester.snapshot()).len(), 1);

    for _ in 0..3 {
        key(&mut tester, KeyCode::Backspace);
    }
    tester.dispatch(InputEvent::TextCommit("  PNG  ".into()));
    tester.pump(Duration::ZERO).unwrap();
    let result = only(&tester, &results);
    assert_eq!(
        tester.tree.semantic_node(result).unwrap().label.as_deref(),
        Some("Export PNG")
    );
    assert!(empty.find(&tester.snapshot()).is_empty());
}

#[test]
fn custom_tooltip_trigger_has_one_tab_stop_and_shows_on_focus_or_hover() {
    let mut tester = mount(
        "app",
        "light",
        r#"import "@fret-ui/app/components/tooltip.fret""#,
        r#"
        use Tooltip message="Open document settings" {
            slot trigger {
                button id=custom width=120 height=28 aria-label="Settings"
            }
        }
        button id=after width=70 height=28 aria-label="After"
        "#,
        DataStore::new(),
    );
    tester.pump(Duration::ZERO).unwrap();
    let assert_visible = |tester: &FretTester| {
        let layer = tester
            .tree
            .layers()
            .paint_order_in(tester.root())
            .find(|layer| layer.kind == LayerKind::Tooltip)
            .unwrap();
        assert_eq!(
            tester.tree.kind(layer.root),
            Some(&NodeKind::Text("Open document settings".into()))
        );
    };

    tester.hover(&Finder::Key("custom"), true).unwrap();
    tester.pump(Duration::from_millis(500)).unwrap();
    assert_visible(&tester);
    tester.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [342.0, 400.0]));
    tester.pump(Duration::from_secs(1)).unwrap();
    assert!(
        tester
            .tree
            .layers()
            .paint_order_in(tester.root())
            .next()
            .is_none()
    );

    key(&mut tester, KeyCode::Tab);
    tester.pump(Duration::ZERO).unwrap();
    assert_eq!(tester.tree.focused(), Some(keyed(&tester, "custom")));
    assert_visible(&tester);
    key(&mut tester, KeyCode::Tab);
    assert_eq!(tester.tree.focused(), Some(keyed(&tester, "after")));
}

#[test]
fn datatable_keeps_its_fixed_header_in_the_same_semantic_table_as_its_rows() {
    let mut store = DataStore::new();
    let columns = store.path("host.columns");
    let rows = store.path("host.rows");
    assert!(store.set(columns, records(&[("file", "File"), ("status", "Status")])));
    assert!(
        store.set(
            rows,
            UiValue::List(
                [record([
                    ("id", "atlas".into()),
                    (
                        "cells",
                        records(&[("file", "atlas.png"), ("status", "Ready")])
                    ),
                ])]
                .into()
            )
        )
    );
    let mut tester = mount(
        "app",
        "light",
        r#"import "@fret-ui/app/components/data_table.fret""#,
        r#"use DataTable label="Exports" columns="{host.columns}" rows="{host.rows}" viewport_height=48"#,
        store,
    );
    tester.pump(Duration::ZERO).unwrap();
    let table = Finder::Role(SemanticsRole::Table);
    let table_node = only(&tester, &table);
    let header = keyed(&tester, "data-table-columns");
    let viewport = keyed(&tester, "data-table-viewport");
    let row = keyed(&tester, "data-table-row");
    assert_eq!(
        tester
            .tree
            .semantic_node(table_node)
            .unwrap()
            .label
            .as_deref(),
        Some("Exports")
    );
    assert_eq!(
        Finder::Role(SemanticsRole::Row)
            .within(table)
            .find(&tester.snapshot()),
        [header, row]
    );
    let columns = tester.tree.children(header);
    let cells = tester.tree.children(row);
    assert_eq!(columns.len(), 2);
    assert_eq!(cells.len(), 2);
    for (&column, &cell) in columns.iter().zip(cells) {
        assert_eq!(
            tester.tree.semantic_node(column).unwrap().role,
            SemanticsRole::ColumnHeader
        );
        assert_eq!(
            tester.tree.semantic_node(cell).unwrap().role,
            SemanticsRole::Cell
        );
    }
    let header = tester.tree.bounds(header).unwrap();
    let viewport = tester.tree.bounds(viewport).unwrap();
    assert_eq!(viewport.height, 48.0);
    assert!(header.y + header.height <= viewport.y);
}

#[test]
fn datatable_publishes_the_virtual_row_count_on_the_table_with_the_fixed_header() {
    let mut store = DataStore::new();
    let columns = store.path("host.columns");
    assert!(store.set(columns, records(&[("file", "File")])));
    let mut tester = mount(
        "app",
        "light",
        r#"import "@fret-ui/app/components/data_table.fret""#,
        r#"use DataTable label="Exports" columns="{host.columns}" viewport_height=30"#,
        store,
    );
    let mut tables = Tables::default();
    tester
        .pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
            tables.apply_delta(tree, store, Some(mount), delta, |_, _| {});
        })
        .unwrap();
    let viewport = keyed(&tester, "data-table-viewport");
    let bounds = tester.tree.bounds(viewport).unwrap();
    let runtime = tables.get_mut(viewport).unwrap();
    runtime
        .table
        .set_rows(["atlas", "forest", "river"].map(Row::new).into())
        .unwrap();
    runtime
        .table
        .set_columns(vec![ColumnDef::new("file", bounds.width)])
        .unwrap();
    let window = runtime.table.window(WindowRequest {
        viewport: [f64::from(bounds.width), f64::from(bounds.height)],
        ..Default::default()
    });
    runtime
        .reconcile_nodes(&mut tester.tree, &window, |_, _| {})
        .unwrap();
    tester.pump(Duration::ZERO).unwrap();

    let header = keyed(&tester, "data-table-columns");
    let row = runtime
        .row_node(&TableRowKey::Data("atlas".into()))
        .unwrap();
    let table = Finder::Role(SemanticsRole::Table);
    let node = only(&tester, &table);
    assert_eq!(
        tester.tree.semantic_node(node).unwrap().size_of_set,
        Some(3)
    );
    assert_eq!(
        Finder::Role(SemanticsRole::Row)
            .within(table)
            .find(&tester.snapshot()),
        [header, row]
    );
}

#[test]
fn large_button_and_dark_control_borders_match_the_theme_contract() {
    let mut tester = mount(
        "app",
        "dark",
        r#"import "@fret-ui/app/components/button.fret""#,
        r#"
        use Button test-id=ghost label="Ghost" variant=ghost size=lg
        use Button test-id=danger label="Delete" variant=destructive
        use Button test-id=outline label="Outline" variant=outline
        box id=overlay width=30 height=30 bg=$surface.overlay
        "#,
        DataStore::new(),
    );
    tester.pump(Duration::ZERO).unwrap();
    let ghost = only(&tester, &Finder::TestId("ghost"));
    assert_eq!(tester.tree.bounds(ghost).unwrap().height, 40.0);
    let border = tester
        .tree
        .style(only(&tester, &Finder::TestId("outline")))
        .unwrap()
        .border_color;
    let surface = tester
        .tree
        .style(keyed(&tester, "overlay"))
        .unwrap()
        .background;
    let luminance = |color: Color| 0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b;
    let backdrop = luminance(surface);
    let edge = luminance(border) * border.a + backdrop * (1.0 - border.a);
    assert!((edge + 0.05) / (backdrop + 0.05) >= 3.0);

    for which in ["ghost", "danger"] {
        let finder = Finder::TestId(which);
        let id = only(&tester, &finder);
        let point = center(&tester, id);
        let button = PointerButton::Primary;
        let assert_border = |tester: &FretTester| {
            let border = tester.tree.style(id).unwrap().border_color;
            if which == "ghost" {
                assert_eq!(border.a, 0.0);
            } else {
                assert_eq!(border, Color::from_srgb8(248, 113, 113, 255));
            }
        };
        tester.hover(&finder, true).unwrap();
        tester.pump(Duration::from_millis(120)).unwrap();
        assert_border(&tester);
        tester.dispatch(PointerPhase::Down(button).at(PointerId::Mouse, point));
        tester.pump(Duration::from_millis(120)).unwrap();
        assert_border(&tester);
        tester.dispatch(PointerPhase::Up(button).at(PointerId::Mouse, point));
    }
}
