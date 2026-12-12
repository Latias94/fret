use std::time::Duration;

use fret_core::{
    ChangeReason, ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NavDirection,
    NodeId, NodeKind, PointerButton, PointerId, PseudoState, UiAction, UiValue,
    behaviors::LayerKind,
    input::{CursorIcon, PointerPhase},
    layout::Length,
    semantics::{Orientation, SemanticsFlags, SemanticsRole},
    text::TextVerticalAlign,
};
use fret_data::{DataStore, PathPrivacy};
use fret_grid::{GridItem, GridMounts, GridSection};
use fret_render::{DrawCmd, GlyphRunSource};
use fret_table::{ColumnDef, Row, TableRowKey, Tables, WindowRequest};
use fret_test::{Finder, FretTester};

use super::{
    ExpectedWrite, accept_write, contrast_over, mount_registry_fixture,
    package_fixtures::{part, parts},
    record, registry_palette,
    visual_qa::quad,
};

fn mount(
    registry: &'static str,
    theme: &str,
    imports: &str,
    body: &str,
    store: DataStore,
) -> FretTester {
    let imports = imports
        .trim_start()
        .strip_prefix("@fret(1)")
        .unwrap_or(imports);
    let theme = theme.replace('-', "_");
    let theme_name = match (registry, theme.as_str()) {
        ("studio", "light") => "studio_light",
        ("studio", "dark") => "studio_dark",
        ("studio", "high_contrast") => "studio_high_contrast",
        _ => &theme,
    };
    let source = format!(
        r#"
        @fret(1)

        import {{ {theme_name} }} from "@fret_ui/{registry}/themes/{theme}.fret"
        {imports}
        export component Fixture() {{
            col(w: 360px, h: 420px, align_x: .start, pad: 8px, gap: 8px) @theme(apply: {theme_name}) {{
                {body}
            }}
        }}
        "#
    );
    mount_registry_fixture(registry, "Fixture", source, (360.0, 420.0), store)
}

#[track_caller]
fn keyed(tester: &FretTester, key: &str) -> NodeId {
    let Some(node) = tester.tree.find_by_key(tester.root(), key) else {
        panic!("missing fixture node `{key}`");
    };
    node
}

#[track_caller]
fn only(tester: &FretTester, finder: &Finder<'_>) -> NodeId {
    let found = finder.find(&tester.snapshot());
    let [node] = found.as_slice() else {
        panic!("{finder:?} matched {found:?}");
    };
    *node
}

#[track_caller]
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

fn records(rows: &[(u64, &str)]) -> UiValue {
    UiValue::List(
        rows.iter()
            .map(|&(id, label)| record([("id", id.into()), ("label", label.into())]))
            .collect(),
    )
}

#[test]
fn number_field_stepper_uses_the_uncommitted_display_value() {
    let mut store = DataStore::new();
    let amount = store.path("amount");
    assert!(store.set(amount, 5.0.into()));
    let mut ui = mount(
        "app",
        "light",
        r#"import "@fret_ui/app/components/field.fret"
        extern amount: Number?"#,
        "NumberField(value <=> amount, min: 0, max: 5)",
        store,
    );
    ui.pump(Duration::ZERO).unwrap();
    let input = only(&ui, &Finder::Role(SemanticsRole::SpinButton));
    let increase = part(&ui, "increase");
    assert!(
        ui.tree
            .pseudo_state(increase)
            .contains(PseudoState::DISABLED)
    );
    assert!(ui.tree.set_focus_in(ui.root(), input));
    assert!(ui.tree.set_text_selection_utf16(input, [0, 1]));
    assert!(ui.dispatch(InputEvent::TextCommit("3".into())).consumed);
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.text_edit(input).unwrap().draft(), "3");
    assert_eq!(ui.store.get(amount).and_then(UiValue::as_f64), Some(5.0));
    assert!(
        !ui.tree
            .pseudo_state(increase)
            .contains(PseudoState::DISABLED)
    );
    ui.click(&Finder::Id(increase), true).unwrap();
    assert!(ui.take_output().actions.iter().any(|action| matches!(
        action,
        UiAction::SetPath { path, mode: EditMode::Absolute(value), phase: fret_core::EditPhase::Commit, .. }
            if *path == amount && value.as_f64() == Some(4.0)
    )));
}

#[test]
fn app_hover_overlays_delay_dismissal_for_the_authored_duration() {
    for body in [
        r#"Tooltip(message: "Delayed tooltip", delay: 0ms, close_delay: 150ms)"#,
        r#"HoverCard(title: "Delayed hover card", delay: 0ms, close_delay: 150ms) {
            fill trigger { text("Preview", selectable: false) }
        }"#,
    ] {
        let mut ui = mount(
            "app",
            "light",
            r#"import "@fret_ui/app/components/tooltip.fret""#,
            body,
            DataStore::new(),
        );
        ui.tree.set_reduced_motion(true);
        ui.pump(Duration::ZERO).unwrap();
        ui.hover(&Finder::Id(part(&ui, "trigger")), true).unwrap();
        ui.pump(Duration::ZERO).unwrap();
        let layer = ui.tree.layers().paint_order().next().unwrap().root;
        ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [350.0, 415.0]));
        ui.pump(Duration::from_millis(149)).unwrap();
        assert!(ui.tree.layers().contains(layer));
        ui.pump(Duration::from_millis(1)).unwrap();
        assert!(!ui.tree.layers().contains(layer));
    }
}

#[test]
fn app_dialog_nonmodal_and_popover_autofocus_opt_out_reach_base() {
    let mut ui = mount(
        "app",
        "light",
        r#"import "@fret_ui/app/components/dialog.fret"
        import "@fret_ui/app/components/popover.fret"
        state opened: Bool = false
        action outside_pressed()"#,
        r#"
button(key: "outside", a11y_label: "Outside", w: 80px, h: 24px) {
    on click => emit outside_pressed()
}
Dialog(trigger_label: "Open nonmodal dialog", modal: false)
Popover(open <=> opened, auto_focus: false) {
    fill body {
        text_input(key: "pop_input", w: 180px, h: 28px, autofocus: true)
    }
}
"#,
        DataStore::new(),
    );
    ui.tree.set_reduced_motion(true);
    ui.pump(Duration::ZERO).unwrap();
    ui.click(&Finder::Key("dialog_trigger"), true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let layer = ui.tree.layers().paint_order().next().unwrap();
    assert_eq!(layer.kind, LayerKind::Popover);
    assert_eq!(layer.scrim_color, fret_render::Color::TRANSPARENT);
    ui.click(&Finder::Key("outside"), true).unwrap();
    assert!(ui.take_output().actions.iter().any(|action| matches!(action,
        UiAction::Trigger { action, .. } if ui.store.action_interner().resolve(*action) == Some("outside_pressed")
    )));
    let popover_trigger = Finder::Label("Show details").and(Finder::Role(SemanticsRole::Button));
    ui.click(&popover_trigger, true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let trigger = only(&ui, &popover_trigger);
    let popover = keyed(&ui, "popover");
    let panel = parts(&ui, "content")
        .find(|&node| ui.tree.parent(node) == Some(popover))
        .expect("the Popover content part");
    let popup = ui.tree.semantic_node(panel).unwrap();
    assert_eq!(popup.role, SemanticsRole::Dialog);
    assert_eq!(
        popup
            .labelled_by
            .and_then(|title| ui.tree.text_content(title))
            .map(|text| text.as_str()),
        Some("Details")
    );
    assert!(ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.focused(), Some(trigger));
    ui.click(&Finder::Key("pop_input"), true).unwrap();
    assert_eq!(ui.tree.focused(), Some(keyed(&ui, "pop_input")));
}

#[test]
fn studio_split_panel_caps_both_panes() {
    let mut ui = mount(
        "studio",
        "dark",
        r#"import "@fret_ui/studio/components/split_panel.fret""#,
        r#"SplitPanel(max_first: 230, max_second: 195, w: 320px, h: 100px)"#,
        DataStore::new(),
    );
    ui.pump(Duration::ZERO).unwrap();
    let divider = part(&ui, "handle");
    for (delta, pane, limit) in [
        ([250.0, 0.0], "first", 230.0),
        ([-250.0, 0.0], "second", 195.0),
    ] {
        ui.drag(&Finder::Id(divider), delta, true).unwrap();
        ui.pump(Duration::ZERO).unwrap();
        let width = ui.tree.bounds(part(&ui, pane)).unwrap().width;
        assert!((width - limit).abs() <= 1.0, "{pane} width: {width}");
    }
}

#[test]
fn studio_log_console_collapses_adjacent_duplicates_and_retains_the_first_row() {
    let mut ui = mount(
        "studio",
        "dark",
        r#"import "@fret_ui/studio/components/log_console.fret""#,
        r#"
LogConsole(
    collapsible: true,
    view_height: 140px,
    rows: [
            { id: 1, time: "11:00", message: "Loaded", repeats: 2 },
            { id: 2, time: "11:01", message: "Loaded" },
            { id: 3, message: "Loaded", detail: "Materials" },
            { id: 4, message: "Loaded" },
        ],
)
"#,
        DataStore::new(),
    );
    ui.pump(Duration::ZERO).unwrap();
    let messages = |ui: &FretTester| {
        let mount = ui.mounted().unwrap();
        ui.snapshot()
            .nodes
            .into_iter()
            .filter_map(|node| (mount.part(node.id) == Some("message")).then_some(node.id))
            .collect::<Vec<_>>()
    };
    let [first, duplicate, detail, last] = messages(&ui).try_into().unwrap();
    let occupant = ui.tree.occupant_id(first);
    let collapse =
        Finder::Label("Collapse repeated messages").and(Finder::Role(SemanticsRole::Button));
    ui.click(&collapse, true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(messages(&ui), [first, detail, last]);
    assert!(ui.tree.kind(duplicate).is_none());
    assert_eq!(ui.tree.occupant_id(first), occupant);
    let repeats = part(&ui, "repeats");
    assert_eq!(
        ui.tree.text_content(repeats).map(|text| text.as_str()),
        Some("×2")
    );
    ui.click(&collapse, true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let [still_first, _, still_detail, still_last] = messages(&ui).try_into().unwrap();
    assert_eq!(
        [still_first, still_detail, still_last],
        [first, detail, last]
    );
    assert_eq!(ui.tree.occupant_id(still_first), occupant);
}

fn capture_projection(tester: &FretTester, name: &str) {
    if let Some(dir) = std::env::var_os("FRET_REGISTRY_CAPTURE_DIR") {
        fret_test::golden::CpuGoldenRenderer::default()
            .capture(tester)
            .unwrap()
            .assert_golden(&std::path::Path::new(&dir).join(name))
            .unwrap();
    }
}

#[test]
fn studio_property_projection_reveals_actions_without_retargeting_focus() {
    let mut ui = mount(
        "studio",
        "light",
        r#"@fret(1)

import "@fret_ui/studio/components/property_row.fret"

action reset_exposure(String)

action key_exposure(String)
"#,
        r#"
PropertyRow(label: "Exposure", overridden: true, can_reset: true, can_keyframe: true) {
    on reset => emit reset_exposure("exposure")
    on keyframe => emit key_exposure("exposure")
    fill control(field_label, field_reason, field_disabled, field_readonly) {
        button &editor(key: "editor", a11y_label: "Edit", w: 70px, h: 22px)
    }
}
"#,
        DataStore::new(),
    );
    ui.pump(Duration::ZERO).unwrap();
    let editor = keyed(&ui, "editor");
    let property = part(&ui, "property");
    let reset = only(&ui, &Finder::Label("Revert Exposure"));
    let keyframe = only(&ui, &Finder::Label("Keyframe Exposure"));
    let opacity =
        |ui: &FretTester| [reset, keyframe].map(|node| ui.tree.style(node).unwrap().opacity);
    assert_eq!(opacity(&ui), [0.0; 2]);
    let tap = |ui: &mut FretTester, node| {
        let point = center(ui, node);
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            ui.dispatch(phase.at(PointerId::Touch(1), point));
        }
        let output = ui.take_output();
        output
            .actions
            .into_iter()
            .filter_map(|action| match action {
                UiAction::Trigger { action, .. } => ui
                    .store
                    .action_interner()
                    .resolve(action)
                    .map(str::to_owned),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    ui.tree
        .set_pseudo_state(property, PseudoState::SELECTED, true);
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(tap(&mut ui, reset), ["reset_exposure"]);
    assert_eq!(tap(&mut ui, keyframe), ["key_exposure"]);
    ui.tree
        .set_pseudo_state(property, PseudoState::SELECTED, false);
    ui.pump(Duration::ZERO).unwrap();
    ui.tree.set_focus(Some(editor));
    let point = center(&ui, property);
    ui.dispatch(PointerPhase::Move([8.0, 0.0]).at(PointerId::Mouse, point));
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(opacity(&ui), [1.0; 2]);
    assert_eq!(ui.tree.focused(), Some(editor));
    capture_projection(&ui, "studio-property-hover.png");
    ui.dispatch(InputEvent::PointerLeave {
        id: PointerId::Mouse,
    });
    ui.tree
        .set_pseudo_state(property, PseudoState::SELECTED, true);
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(opacity(&ui), [1.0; 2]);
    ui.tree
        .set_pseudo_state(property, PseudoState::SELECTED, false);
    key(&mut ui, KeyCode::Tab);
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.focused(), Some(reset));
    assert_eq!(opacity(&ui), [1.0; 2]);
    assert_eq!(
        ui.tree
            .state_attr(reset, "data-visual-focus-visible-within"),
        Some("true")
    );
    assert!(
        !ui.tree
            .semantic_flags(reset)
            .intersects(SemanticsFlags::EXPANDED | SemanticsFlags::COLLAPSED)
    );
    key(&mut ui, KeyCode::Enter);
    assert!(ui.take_output().actions.iter().any(|action| matches!(action,
        UiAction::Trigger { source, action, payload: Some(payload), .. }
        if *source == reset && ui.store.action_interner().resolve(*action) == Some("reset_exposure")
            && payload.as_str() == Some("exposure")
    )));
}

#[test]
fn studio_dirty_dock_tab_projects_hover_and_focus_without_moving_focus() {
    let mut store = DataStore::new();
    let tabs = store.path("tabs");
    let active = store.path("active");
    assert!(
        store.set(
            tabs,
            vec![record([
                ("id", 1u64.into()),
                ("label", "Shader".into()),
                ("dirty", true.into()),
                ("closable", true.into()),
                ("close_label", UiValue::Null),
                ("disabled", false.into()),
                ("reorder_target", UiValue::Null),
            ])]
            .into()
        )
    );
    assert!(store.set(active, 1u64.into()));
    let mut ui = mount(
        "studio",
        "light",
        r#"@fret(1)

import "@fret_ui/studio/components/dock_tab_bar.fret"
extern readonly tabs: List<DockTab>
extern readonly active: RowKey?
"#,
        r#"DockTabBar(tabs: tabs, active: active)"#,
        store,
    );
    ui.pump(Duration::ZERO).unwrap();
    let tab = part(&ui, "tab");
    let dot = part(&ui, "dirty_indicator");
    let close = part(&ui, "close");
    let [close_icon] = *ui.tree.children(close) else {
        panic!("expected a close glyph");
    };
    let close_painted = |ui: &FretTester| {
        let icon = ui.tree.content_bounds(close_icon).unwrap();
        ui.draw_list().commands().iter().any(|cmd| {
            matches!(
                cmd,
                DrawCmd::GlyphRun {
                    source: fret_render::GlyphRunSource::Icon { bounds, .. },
                    color,
                    ..
                } if *bounds == icon && color.a > 0.0
            )
        })
    };
    assert_eq!(ui.tree.style(dot).unwrap().opacity, 1.0);
    assert!(
        !close_painted(&ui),
        "dirty tabs show their indicator at rest"
    );
    capture_projection(&ui, "studio-dock-dirty.png");
    ui.hover(&Finder::Id(tab), true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert!(close_painted(&ui), "hover reveals the close glyph");
    assert_eq!(ui.tree.style(dot).unwrap().opacity, 0.0);
    assert_ne!(ui.tree.focused(), Some(close));
    capture_projection(&ui, "studio-dock-close.png");
    ui.dispatch(InputEvent::PointerLeave {
        id: PointerId::Mouse,
    });
    ui.tree.set_focus(Some(tab));
    ui.pump(Duration::ZERO).unwrap();
    assert!(close_painted(&ui), "focus reveals the close glyph");
    assert_eq!(ui.tree.style(dot).unwrap().opacity, 0.0);
    assert_eq!(ui.tree.focused(), Some(tab));
    assert!(
        !ui.tree
            .semantic_flags(dot)
            .intersects(SemanticsFlags::FOCUSABLE | SemanticsFlags::EXPANDED)
    );
}

#[test]
fn studio_dirty_nonclosable_tab_keeps_its_dot_on_hover_and_focus() {
    let mut store = DataStore::new();
    let tabs = store.path("tabs");
    let active = store.path("active");
    assert!(
        store.set(
            tabs,
            vec![record([
                ("id", 1u64.into()),
                ("label", "Shader".into()),
                ("dirty", true.into()),
                ("closable", false.into()),
                ("close_label", UiValue::Null),
                ("disabled", false.into()),
                ("reorder_target", UiValue::Null),
            ])]
            .into()
        )
    );
    assert!(store.set(active, 1u64.into()));
    let mut ui = mount(
        "studio",
        "light",
        r#"@fret(1)

import "@fret_ui/studio/components/dock_tab_bar.fret"
extern readonly tabs: List<DockTab>
extern readonly active: RowKey?
"#,
        r#"DockTabBar(tabs: tabs, active: active)"#,
        store,
    );
    ui.pump(Duration::ZERO).unwrap();
    let tab = part(&ui, "tab");
    let dot = part(&ui, "dirty_indicator");
    assert!(parts(&ui, "close").next().is_none());
    ui.hover(&Finder::Id(tab), true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.style(dot).unwrap().opacity, 1.0);
    capture_projection(&ui, "studio-dock-dirty-nonclosable-hover.png");
    ui.dispatch(InputEvent::PointerLeave {
        id: PointerId::Mouse,
    });
    ui.tree.set_focus(Some(tab));
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.focused(), Some(tab));
    assert_eq!(ui.tree.style(dot).unwrap().opacity, 1.0);
    capture_projection(&ui, "studio-dock-dirty-nonclosable-focus.png");
}

#[test]
fn app_accordion_and_field_project_controller_and_authored_state() {
    let mut store = DataStore::new();
    let sections = [(1u64, "North"), (2, "South")].map(|(id, label)| {
        record([
            ("id", id.into()),
            ("label", label.into()),
            ("disabled", false.into()),
            ("content", "".into()),
        ])
    });
    for (path, value) in [
        ("sections", UiValue::List(sections.into())),
        (
            "expanded",
            vec![UiValue::from(1u64), UiValue::from(2u64)].into(),
        ),
        ("error", "Try again".into()),
        ("disabled", false.into()),
    ] {
        let key = store.path(path);
        assert!(store.set(key, value));
    }
    let mut ui = mount(
        "app",
        "light",
        r#"@fret(1)

import "@fret_ui/app/components/accordion.fret"

import "@fret_ui/app/components/field.fret"
extern readonly sections: List<AccordionItem>
extern expanded: List<RowKey>?
extern readonly error: String
extern readonly disabled: Bool
"#,
        r#"
Accordion::<List<RowKey>>(items: sections, multiple: true, expanded <=> expanded)
Field(label: "Name", description: "Use a short name", error: error, disabled: disabled) {
    fill(invalid) {
        text_input &input(key: "input", w: 140px, h: 24px,
            aria_invalid: invalid)
    }
}
"#,
        store,
    );
    ui.pump(Duration::ZERO).unwrap();
    ui.pump(Duration::from_millis(200)).unwrap();
    let marks = parts(&ui, "indicator").collect::<Vec<_>>();
    assert_eq!(marks.len(), 2);
    let assert_mark = |ui: &FretTester, mark, open: bool| {
        let trigger = ui.tree.parent(mark).unwrap();
        assert_eq!(
            ui.tree.pseudo_state(trigger).contains(PseudoState::OPEN),
            open
        );
        let direction = ui.tree.world_affine(mark).unwrap().to_cols_array()[0];
        let expected = if open { -1.0 } else { 1.0 };
        assert!(
            (direction - expected).abs() < 0.01,
            "{trigger:?}: {direction}"
        );
    };
    for &mark in &marks {
        assert_mark(&ui, mark, true);
        assert!(
            !ui.tree
                .semantic_flags(mark)
                .intersects(SemanticsFlags::EXPANDED | SemanticsFlags::FOCUSABLE)
        );
    }
    let palette = registry_palette("app", "light");
    let feedback = [keyed(&ui, "field_label"), keyed(&ui, "field_hint")];
    for part in feedback {
        assert_eq!(
            ui.tree.style(part).unwrap().text_color,
            palette("$status.danger")
        );
        assert!(
            !ui.tree
                .semantic_flags(part)
                .intersects(SemanticsFlags::INVALID | SemanticsFlags::FOCUSABLE)
        );
    }
    capture_projection(&ui, "app-accordion-and-field.png");
    let expanded = ui.store.find_path("expanded").unwrap();
    for remaining in [vec![UiValue::from(2u64)], vec![]] {
        let has_south = !remaining.is_empty();
        assert!(ui.store.set(expanded, remaining.into()));
        ui.pump(Duration::ZERO).unwrap();
        ui.pump(Duration::from_millis(200)).unwrap();
        for &mark in &marks {
            let trigger = ui.tree.parent(mark).unwrap();
            let title = ui.tree.find_by_key(trigger, "accordion_title").unwrap();
            let open =
                has_south && ui.tree.text_content(title).map(|text| text.as_str()) == Some("South");
            assert_mark(&ui, mark, open);
        }
    }
    assert!(
        ui.store
            .set(ui.store.find_path("error").unwrap(), "".into())
    );
    assert!(
        ui.store
            .set(ui.store.find_path("disabled").unwrap(), true.into())
    );
    ui.pump(Duration::ZERO).unwrap();
    for part in feedback {
        let ink = ui.tree.style(part).unwrap().text_color;
        assert_ne!(ink, palette("$status.danger"));
        assert_eq!(ink, palette("$text.disabled"));
    }
}

#[test]
fn app_flipped_popover_keeps_the_bottom_pivot_and_title_on_close() {
    use fret_core::behaviors::PlacementSide;

    let mut store = DataStore::new();
    let open = store.path("open");
    let title = store.path("title");
    assert!(store.set(open, false.into()));
    assert!(store.set(title, "Last title".into()));
    let mut ui = mount(
        "app",
        "light",
        r#"@fret(1)

import "@fret_ui/app/components/popover.fret"
extern open: Bool
extern readonly title: String
"#,
        r#"
stack(w: 100%, h: 400px) {
    frame(anchor: .bottom_start, h: 30px) {
        Popover(open <=> open, title: title) {
            fill body {
                text("Content")
            }
        }
    }
}
"#,
        store,
    );
    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.store.set(open, true.into()));
    ui.pump(Duration::ZERO).unwrap();
    ui.pump(Duration::from_millis(150)).unwrap();
    let popup = part(&ui, "content");
    let [label] = ui
        .mounted()
        .unwrap()
        .live_nodes()
        .filter(|&node| ui.tree.text_content(node).map(|text| text.as_str()) == Some("Last title"))
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let placement = ui.tree.layer_placement(popup).unwrap();
    assert_eq!(placement.side, PlacementSide::Above);
    assert!(ui.store.set(title, "".into()));
    assert!(ui.store.set(open, false.into()));
    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.tree.pseudo_state(popup).contains(PseudoState::EXITING));
    assert_eq!(
        ui.tree.text_content(label).map(|text| text.as_str()),
        Some("Last title")
    );
    ui.pump(Duration::from_millis(60)).unwrap();
    let visible = ui.tree.visual_bounds(popup).unwrap();
    assert!(visible.height < placement.bounds.height);
    assert!(
        (visible.y + visible.height - placement.bounds.y - placement.bounds.height).abs() < 0.01
    );
    capture_projection(&ui, "app-flipped-popover-exit.png");
}

#[test]
fn inspector_disclosure_uses_local_state_or_a_writable_host_path() {
    let mut store = DataStore::new();
    let expanded = store.path("host.expanded");
    assert!(store.set(expanded, false.into()));
    let mut tester = mount(
        "studio",
        "light",
        r#"@fret(1)

import "@fret_ui/studio/components/inspector_section.fret"
extern expanded: Bool = "host.expanded"
"#,
        r#"
        InspectorSection &local(label: "Local") {
            text("Local body")
        }
        InspectorSection &controlled(label: "Controlled", expanded <=> expanded) {
            text("Controlled body")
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
        let [body] = parts(tester, "content")
            .filter(|&node| tester.tree.parent(node) == Some(section))
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let semantic = tester.tree.semantic_node(button).unwrap();
        assert_eq!(semantic.role, SemanticsRole::Button);
        assert_eq!(semantic.flags.contains(SemanticsFlags::EXPANDED), expanded);
        assert_eq!(
            semantic.flags.contains(SemanticsFlags::COLLAPSED),
            !expanded
        );
        assert_eq!(tester.tree.is_available(body), expanded, "{finder:?}");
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
    let controlled_button = only(&tester, &controlled);
    let controlled_section = tester
        .tree
        .parent(tester.tree.parent(controlled_button).unwrap())
        .unwrap();
    accept_write(
        &mut tester,
        controlled_section,
        expanded,
        true,
        ExpectedWrite::AtomicBase,
        (ChangeSource::Mouse, ChangeReason::TriggerToggle),
    );
    assert_expanded(&tester, &controlled, true);
}

#[test]
fn embedded_toast_paints_its_dismiss_icon_on_the_first_frame() {
    let mut tester = mount(
        "app",
        "light",
        r#"@fret(1)

import "@fret_ui/app/components/toast.fret"
"#,
        r#"Toast(open: true, show_dismiss: true) as part close = close"#,
        DataStore::new(),
    );
    tester.pump(Duration::ZERO).unwrap();
    let panel = part(&tester, "panel");
    let dismiss = part(&tester, "close");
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
        r#"@fret(1)

import "@fret_ui/app/components/slider.fret"

extern slider_level: Number = "host.level"
"#,
        r#"Slider(value <=> slider_level, orientation: "vertical")"#,
        store,
    );
    tester.pump(Duration::ZERO).unwrap();
    let thumb_node = part(&tester, "thumb");
    let track = tester.tree.bounds(keyed(&tester, "slider_track")).unwrap();
    let thumb = tester.tree.bounds(thumb_node).unwrap();
    let fill = tester.tree.bounds(part(&tester, "fill")).unwrap();
    assert_eq!(
        tester.tree.semantic_node(thumb_node).unwrap().orientation,
        Some(Orientation::Vertical)
    );
    assert_eq!(track.width, 5.0);
    assert!(track.height >= 120.0);
    assert_eq!(fill.width, track.width);
    let expected_fill = (track.y + track.height) - (thumb.y + thumb.height * 0.5);
    assert!((fill.height - expected_fill).abs() < 0.5);
    assert!(((fill.y + fill.height) - (track.y + track.height)).abs() < 0.01);

    tester
        .drag(
            &Finder::Id(thumb_node),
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
fn field_text_is_centered_and_invalid_border_survives_keyboard_focus() {
    let mut store = DataStore::new();
    let name = store.path("host.name");
    let count = store.path("host.count");
    assert!(store.set(name, "Atlas".into()));
    assert!(store.set(count, 8.0.into()));
    let mut tester = mount(
        "app",
        "light",
        r#"@fret(1)

import "@fret_ui/app/components/field.fret"
extern name: String = "host.name"
extern count: Number? = "host.count"
"#,
        r#"
button &before(key: "before", w: 70px, h: 28px, a11y_label: "Before")
Input(label: "Project", value <=> name, error: "Use a unique name")
NumberField(label: "Samples", value <=> count)
"#,
        store,
    );
    tester.pump(Duration::ZERO).unwrap();
    let input = only(
        &tester,
        &Finder::Label("Project").and(Finder::Role(SemanticsRole::TextInput)),
    );
    let frame = tester.tree.parent(input).unwrap();
    let number = only(
        &tester,
        &Finder::Label("Samples").and(Finder::Role(SemanticsRole::SpinButton)),
    );
    for id in [input, number] {
        assert_eq!(
            tester.tree.text_vertical_align(id),
            TextVerticalAlign::Center
        );
        assert_eq!(tester.tree.style(id).unwrap().padding.top, Length::Px(0.0));
    }
    tester.click(&Finder::Id(input), true).unwrap();
    tester.pump(Duration::ZERO).unwrap();
    assert_eq!(tester.tree.focused(), Some(input));
    assert_eq!(ring_width(&tester, frame), 3.0);

    tester.click(&Finder::Key("before"), true).unwrap();
    key(&mut tester, KeyCode::Tab);
    tester.pump(Duration::ZERO).unwrap();
    assert_eq!(tester.tree.focused(), Some(input));
    assert_eq!(ring_width(&tester, frame), 3.0);
    let style = tester.tree.style(frame).unwrap();
    assert_eq!(
        quad(&tester, tester.tree.visual_bounds(frame).unwrap()).1,
        fret_render::BorderWidths::all(1.0)
    );
    let palette = registry_palette("app", "light");
    assert_eq!(style.border_color, palette("$status.danger"));
    let decoration = style.decoration.unwrap();
    assert_eq!(decoration.ring_offset, 0.0);
    assert!(decoration.shadows.is_empty());
}

#[test]
fn studio_scrub_and_vec3_keep_invalid_borders_inside_keyboard_focus_rings() {
    for (body, input_label, ring_part) in [
        (
            r#"ScrubNumber(value <=> exposure, accessible_name: "Exposure")"#,
            "Exposure",
            None,
        ),
        (
            r#"Vec3Row(value <=> position) as part axes = axes"#,
            "Position X",
            Some("axes"),
        ),
    ] {
        let mut store = DataStore::new();
        let exposure = store.path("host.exposure");
        let position = store.path("host.position");
        assert!(store.set(exposure, 5.0.into()));
        assert!(store.set(position, UiValue::Vec3([0.0; 3])));
        let mut tester = mount(
            "studio",
            "dark",
            r#"@fret(1)

import "@fret_ui/studio/components/scrub_number.fret"

import "@fret_ui/studio/components/vec3_row.fret"
extern exposure: Number? = "host.exposure"
extern position: Vec3 = "host.position"
"#,
            body,
            store,
        );
        tester.pump(Duration::ZERO).unwrap();
        let input = only(
            &tester,
            &Finder::Label(input_label).and(Finder::Role(SemanticsRole::SpinButton)),
        );
        let frame = ring_part.map_or(input, |name| part(&tester, name));
        key(&mut tester, KeyCode::Tab);
        assert_eq!(tester.tree.focused(), Some(input));
        key(&mut tester, KeyCode::Enter);
        let edit = tester.dispatch(InputEvent::TextCommit("4.3.2".into()));
        assert!(edit.consumed);
        key(&mut tester, KeyCode::Enter);
        tester.pump(Duration::ZERO).unwrap();
        let state = tester.tree.pseudo_state(input);
        assert!(
            state.contains(PseudoState::INVALID | PseudoState::FOCUS_VISIBLE),
            "{input_label}"
        );
        let palette = registry_palette("studio", "dark");
        assert_eq!(
            tester.tree.style(input).unwrap().border_color,
            palette("$status.danger")
        );
        assert_eq!(ring_width(&tester, frame), 2.0);
        let decoration = tester.tree.style(frame).unwrap().decoration.unwrap();
        assert_eq!(decoration.ring_color, palette("$border.focus"));
    }
}

#[test]
fn segments_tabs_and_password_submit_paint_press_without_advancing_time() {
    for theme in ["light", "dark", "high-contrast"] {
        let mut store = DataStore::new();
        let password = store.path("host.password");
        assert!(store.set_privacy(password, PathPrivacy::Secret));
        assert!(store.set(password, "".into()));
        let mut tester = mount(
            "app",
            theme,
            r#"@fret(1)

import "@fret_ui/app/components/segmented_control.fret"

import "@fret_ui/app/components/tabs.fret"

import "@fret_ui/app/components/password_input.fret"

import { AppTokens } from "@fret_ui/app/themes/light.fret"
extern password: Secret<String> = "host.password"
action test_submit() = "test.submit"
"#,
            r#"
button &before(key: "before", w: 70px, h: 28px, a11y_label: "Before")
SegmentedControl(items: [{ id: 1, label: "Preview" }, { id: 2, label: "Export" }], selected: 1)
Tabs(items: [{ id: 1, label: "Overview" }, { id: 2, label: "History" }], selected: 1)
PasswordInput(value <=> password, show_submit: true, submit_label: "Submit password")
    as part submit = submit {
    on submit => emit test_submit()
}
frame(key: "hover_color", w: 0dp, h: 0dp, bg: $AppTokens.surface.hover, hit: .none, a11y: .decorative)
frame(key: "press_color", w: 0dp, h: 0dp, bg: $AppTokens.surface.pressed, hit: .none, a11y: .decorative)
frame(key: "primary_ink", w: 0dp, h: 0dp, bg: $AppTokens.text.primary, hit: .none, a11y: .decorative)
"#,
            store,
        );
        tester.pump(Duration::ZERO).unwrap();
        let swatch = |key| tester.tree.style(keyed(&tester, key)).unwrap().background;
        let [hover_color, press_color, primary_ink] =
            ["hover_color", "press_color", "primary_ink"].map(swatch);
        let segment = |ui: &FretTester, label| {
            only(
                ui,
                &Finder::Label(label).and(Finder::Role(SemanticsRole::RadioButton)),
            )
        };
        let item = segment(&tester, "Export");
        let tab = only(
            &tester,
            &Finder::Label("History").and(Finder::Role(SemanticsRole::Tab)),
        );
        let submit = part(&tester, "submit");
        for (target, control) in [("item", item), ("tab", tab), ("submit", submit)] {
            let bounds = tester.tree.visual_bounds(control).unwrap();
            let resting = tester.tree.style(control).unwrap().background;
            tester.hover(&Finder::Id(control), true).unwrap();
            tester.pump(Duration::ZERO).unwrap();
            let hovered_frame = tester.pump(Duration::from_millis(120)).unwrap();
            let hovered = quad(&tester, bounds).0;
            assert_ne!(hovered, resting, "{theme}/{target}");
            assert_eq!(hovered, hover_color, "{theme}/{target}");

            let point = center(&tester, control);
            let button = PointerButton::Primary;
            tester.dispatch(PointerPhase::Down(button).at(PointerId::Mouse, point));
            let pressed_frame = tester.pump(Duration::ZERO).unwrap();
            let pressed = quad(&tester, bounds).0;
            assert_eq!(pressed_frame.elapsed, hovered_frame.elapsed);
            assert_ne!(pressed, hovered, "{theme}/{target}: delayed press");
            assert_eq!(pressed, press_color, "{theme}/{target}");
            if target == "tab" && theme == "high-contrast" {
                assert!(contrast_over(primary_ink, pressed) >= 7.0);
            }
            assert_eq!(ring_width(&tester, control), 0.0);
            tester.dispatch(PointerPhase::Up(button).at(PointerId::Mouse, [-1.0, -1.0]));
        }

        tester.click(&Finder::Key("before"), true).unwrap();
        key(&mut tester, KeyCode::Tab);
        tester.pump(Duration::ZERO).unwrap();
        let segment = segment(&tester, "Preview");
        assert_eq!(tester.tree.focused(), Some(segment));
        assert!(
            tester
                .tree
                .pseudo_state(segment)
                .contains(PseudoState::CHECKED | PseudoState::FOCUS_VISIBLE)
        );
        let (fill, _, paint) = quad(&tester, tester.tree.visual_bounds(segment).unwrap());
        let decoration = tester
            .draw_list()
            .decoration(paint.unwrap().decoration.unwrap())
            .unwrap();
        assert_eq!(
            decoration.ring_width,
            if theme == "high-contrast" { 2.0 } else { 3.0 }
        );
        assert_eq!(decoration.ring_offset, 0.0);
        assert!(
            decoration.shadows.iter().any(|mark| {
                mark.inset
                    && mark.blur == 0.0
                    && mark.spread >= 2.0
                    && contrast_over(mark.color, fill) >= 3.0
            }),
            "{theme}"
        );
    }
}

#[test]
fn datagrid_tiles_keep_selected_fill_and_border_on_hover() {
    let mut tester = mount(
        "app",
        "light",
        r#"@fret(1)

import "@fret_ui/app/components/data_grid.fret"
"#,
        r#"
DataGrid() {
    fill tile {
        frame &tile(key: "tile", w: 92px, h: 54px, skin: GridTileSkin) as part tile
    }
}
"#,
        DataStore::new(),
    );
    tester.pump(Duration::ZERO).unwrap();
    let tile = keyed(&tester, "tile");
    tester
        .tree
        .set_pseudo_state(tile, PseudoState::SELECTED, true);
    tester.pump(Duration::from_millis(120)).unwrap();
    let palette = registry_palette("app", "light");
    let assert_selected_paint = |tester: &FretTester| {
        let (fill, _, paint) = quad(tester, tester.tree.visual_bounds(tile).unwrap());
        assert_eq!(fill, palette("$accent.selection_subtle"));
        assert_eq!(paint.unwrap().border_color, palette("$accent.selection"));
    };
    assert_selected_paint(&tester);

    tester.hover(&Finder::Key("tile"), true).unwrap();
    tester.pump(Duration::from_millis(120)).unwrap();
    let state = tester.tree.pseudo_state(tile);
    assert!(state.contains(PseudoState::SELECTED | PseudoState::HOVERED));
    assert_selected_paint(&tester);
}

#[test]
fn split_panel_paints_a_one_pixel_resting_divider_with_a_wider_hit_target() {
    for (theme, orientation, expected_border, cursor) in [
        (
            "light",
            "Horizontal",
            [1.0, 0.0, 0.0, 0.0],
            CursorIcon::ColResize,
        ),
        (
            "dark",
            "Vertical",
            [0.0, 0.0, 1.0, 0.0],
            CursorIcon::RowResize,
        ),
    ] {
        let mut tester = mount(
            "studio",
            theme,
            r#"@fret(1)

import "@fret_ui/studio/components/split_panel.fret"
"#,
            &format!("SplitPanel(orientation: .{orientation}, w: 320px, h: 100px)"),
            DataStore::new(),
        );
        tester.pump(Duration::ZERO).unwrap();
        let divider = part(&tester, "handle");
        let bounds = tester.tree.visual_bounds(divider).unwrap();
        let [offset_x, offset_y] = if orientation == "Horizontal" {
            assert_eq!(bounds.width, 1.0);
            [-3.0, bounds.height / 2.0]
        } else {
            assert_eq!(bounds.height, 1.0);
            [bounds.width / 2.0, -3.0]
        };
        let (_, border, paint) = quad(&tester, bounds);
        assert_eq!(border.0, expected_border, "{theme}");
        let palette = registry_palette("studio", theme);
        assert_eq!(paint.unwrap().border_color, palette("$border.separator"));
        let hit_slop_point = [bounds.x + offset_x, bounds.y + offset_y];
        assert_eq!(
            tester.tree.hit_test(tester.root(), hit_slop_point),
            Some(divider)
        );
        tester.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, hit_slop_point));
        assert_eq!(tester.tree.cursor_icon(PointerId::Mouse), cursor);
    }
}

#[test]
fn studio_checked_checkbox_keeps_its_keyboard_focus_stroke_visible() {
    for theme in ["dark", "light", "high-contrast"] {
        let mut ui = mount(
            "studio",
            theme,
            r#"import "@fret_ui/studio/components/workbench_inspector.fret""#,
            r#"
WorkbenchInspector(model: {
    groups: [{
        id: 1u64,
        label: "Display",
        fields: [{ id: 2u64, label: "Visible", value: .Boolean(true) }],
    }],
})
"#,
            DataStore::new(),
        );
        ui.pump(Duration::ZERO).unwrap();
        let section = only(
            &ui,
            &Finder::Label("Display").and(Finder::Role(SemanticsRole::Button)),
        );
        assert!(ui.tree.set_focus_in(ui.root(), section));
        key(&mut ui, KeyCode::Tab);
        ui.pump(Duration::ZERO).unwrap();
        let checkbox = only(
            &ui,
            &Finder::Label("Visible").and(Finder::Role(SemanticsRole::CheckBox)),
        );
        assert_eq!(ui.tree.focused(), Some(checkbox));
        let style = ui.tree.style(checkbox).unwrap();
        let decoration = style.decoration.unwrap();
        let palette = registry_palette("studio", theme);
        assert_eq!(decoration.ring_width, 2.0);
        assert_eq!(decoration.ring_offset, -2.0);
        assert_eq!(decoration.ring_color, palette("$text.on-accent"));
        assert!(
            contrast_over(decoration.ring_color, style.background) >= 3.0,
            "{theme}"
        );
    }
}

#[test]
fn studio_destructive_menu_option_paints_its_press_with_readable_ink() {
    for theme in ["dark", "light", "high-contrast"] {
        let mut ui = mount(
            "studio",
            theme,
            r#"import "@fret_ui/studio/components/context_menu.fret""#,
            r#"
ContextMenu(label: "Actions", items: [{ id: 1, label: "Delete selection", destructive: true }]) {
    fill target {
        text("Actions", selectable: false)
    }
}
"#,
            DataStore::new(),
        );
        ui.pump(Duration::ZERO).unwrap();
        let trigger = part(&ui, "trigger");
        let point = center(&ui, trigger);
        for phase in [
            PointerPhase::Down(PointerButton::Secondary),
            PointerPhase::Up(PointerButton::Secondary),
        ] {
            ui.dispatch(phase.at(PointerId::Mouse, point));
        }
        ui.pump_until_settled().unwrap();
        let option = only(
            &ui,
            &Finder::Label("Delete selection").and(Finder::Role(SemanticsRole::MenuItem)),
        );
        let label = ui
            .tree
            .children(option)
            .iter()
            .flat_map(|&node| ui.tree.children(node))
            .copied()
            .find(|&node| {
                ui.tree.text_content(node).map(|text| text.as_str()) == Some("Delete selection")
            })
            .unwrap();
        let rect = ui.tree.visual_bounds(option).unwrap();
        let point = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
        ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
        ui.pump(Duration::ZERO).unwrap();
        ui.pump(Duration::from_millis(80)).unwrap();
        let palette = registry_palette("studio", theme);
        assert_eq!(
            ui.tree.style(option).unwrap().background,
            palette("$status.danger-tint")
        );
        ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point));
        ui.pump(Duration::ZERO).unwrap();
        let background = ui.tree.style(option).unwrap().background;
        let ink = ui.tree.style(label).unwrap().text_color;
        assert_eq!(ink, palette("$status.danger"));
        assert_ne!(background, palette("$status.danger-tint"));
        assert!(contrast_over(ink, background) >= 4.5, "{theme}");
    }
}

#[test]
fn studio_palette_launcher_focus_and_result_highlight_paint_independently() {
    let mut ui = mount(
        "studio",
        "dark",
        r#"
        import "@fret_ui/studio/components/command_palette.fret"
        state open: Bool = false
        state query: String = ""
        "#,
        r#"CommandPalette(open <=> open, query <=> query, commands: [{ id: 1u64, label: "Snap to grid" }])"#,
        DataStore::new(),
    );
    ui.pump(Duration::ZERO).unwrap();
    key(&mut ui, KeyCode::Tab);
    ui.pump(Duration::ZERO).unwrap();
    let launcher = part(&ui, "trigger");
    assert_eq!(ui.tree.focused(), Some(launcher));
    let style = ui.tree.style(launcher).unwrap();
    let decoration = style.decoration.unwrap();
    let palette = registry_palette("studio", "dark");
    assert_eq!(decoration.ring_width, 2.0);
    assert_eq!(decoration.ring_offset, -2.0);
    assert_eq!(decoration.ring_color, palette("$border.focus"));

    key(&mut ui, KeyCode::Enter);
    ui.pump(Duration::from_millis(200)).unwrap();
    let search = part(&ui, "input");
    assert_eq!(ui.tree.focused(), Some(search));
    let option = only(
        &ui,
        &Finder::Label("Snap to grid").and(Finder::Role(SemanticsRole::Option)),
    );
    assert_eq!(
        ui.tree.style(option).unwrap().background,
        palette("$accent.subtle")
    );
}

#[test]
fn datagrid_viewport_is_a_tab_stop_and_routes_arrow_navigation() {
    let mut tester = mount(
        "app",
        "light",
        r#"@fret(1)

import "@fret_ui/app/components/data_grid.fret"
"#,
        r#"
button &before(key: "before", w: 70px, h: 28px, a11y_label: "Before")
DataGrid()
button &after(key: "after", w: 70px, h: 28px, a11y_label: "After")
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
    let viewport = keyed(&tester, "data_grid_viewport");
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
        grid.selection_cursor().and_then(fret_grid::RowKey::as_str),
        Some("atlas")
    );
    key(&mut tester, KeyCode::Tab);
    assert_eq!(tester.tree.focused(), Some(keyed(&tester, "after")));
}

#[test]
fn command_palette_shows_empty_state_only_when_the_query_has_no_matches() {
    let mut store = DataStore::new();
    let commands = [(1u64, "Export PNG"), (2, "Export JPEG")];
    let command_records = |matches: &[(u64, &str)]| {
        UiValue::List(
            matches
                .iter()
                .map(|&(id, label)| {
                    record([
                        ("id", id.into()),
                        ("label", label.into()),
                        ("disabled", false.into()),
                        ("shortcut", UiValue::Null),
                        ("detail", UiValue::Null),
                    ])
                })
                .collect(),
        )
    };
    let query = store.path("host.query");
    let matches = store.path("host.matches");
    assert!(store.set(query, "".into()));
    assert!(store.set(matches, command_records(&commands)));
    let mut tester = mount(
        "app",
        "light",
        r#"@fret(1)

import "@fret_ui/app/components/command_palette.fret"
extern query: String = "host.query"
extern readonly matches: List<CommandItem> = "host.matches"
"#,
        r#"CommandPalette(presentation: "embedded", open: true, query <=> query, matches: matches)"#,
        store,
    );
    tester.pump(Duration::ZERO).unwrap();
    let results = |ui: &FretTester| parts(ui, "option").collect::<Vec<_>>();
    let empty = |ui: &FretTester| {
        parts(ui, "empty")
            .filter(|&node| ui.tree.eligibility(node).is_painted())
            .collect::<Vec<_>>()
    };
    assert_eq!(results(&tester).len(), 2);
    assert!(empty(&tester).is_empty());

    let input = part(&tester, "input");
    tester.click(&Finder::Id(input), true).unwrap();
    let update_matches = |ui: &mut FretTester, expected: &str| {
        let output = ui.take_output();
        let [action] = output
            .actions
            .iter()
            .filter(|action| {
                matches!(action,
                    UiAction::SetPath { path, phase: EditPhase::Commit, .. } if *path == query
                )
            })
            .collect::<Vec<_>>()
            .try_into()
            .unwrap_or_else(|_| panic!("query actions: {:?}", output.actions));
        assert!(
            matches!(action, UiAction::SetPath { mode: EditMode::Absolute(value), .. }
            if value.as_str() == Some(expected))
        );
        assert!(ui.store.set(query, expected.into()));
        let query = ui
            .store
            .get(query)
            .unwrap()
            .as_str()
            .unwrap()
            .trim()
            .to_lowercase();
        let filtered: Vec<_> = commands
            .into_iter()
            .filter(|(_, label)| label.to_lowercase().contains(&query))
            .collect();
        let filtered = command_records(&filtered);
        let _ = ui.store.set(matches, filtered.clone());
        assert_eq!(ui.store.get(matches), Some(&filtered));
        ui.pump(Duration::ZERO).unwrap();
    };
    assert!(
        tester
            .dispatch(InputEvent::TextCommit("zzz".into()))
            .consumed
    );
    update_matches(&mut tester, "zzz");
    assert!(results(&tester).is_empty());
    assert_eq!(empty(&tester).len(), 1);

    for remaining in ["zz", "z", ""] {
        key(&mut tester, KeyCode::Backspace);
        update_matches(&mut tester, remaining);
    }
    assert!(
        tester
            .dispatch(InputEvent::TextCommit("  PNG  ".into()))
            .consumed
    );
    update_matches(&mut tester, "  PNG  ");
    let [result] = results(&tester).try_into().unwrap();
    assert_eq!(
        tester.tree.semantic_node(result).unwrap().label.as_deref(),
        Some("Export PNG")
    );
    assert!(empty(&tester).is_empty());
}

#[test]
fn custom_tooltip_trigger_has_one_tab_stop_and_shows_on_focus_or_hover() {
    let mut tester = mount(
        "app",
        "light",
        r#"@fret(1)

import "@fret_ui/app/components/tooltip.fret"
"#,
        r#"
Tooltip(message: "Open document settings", attached: true) {
    fill trigger(_) {
        button &custom(key: "custom", w: 120px, h: 28px, a11y_label: "Settings")
    }
}
button &after(key: "after", w: 70px, h: 28px, a11y_label: "After")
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
            tester
                .tree
                .text_content(layer.root)
                .map(|text| text.as_str()),
            Some("Open document settings")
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
    assert!(store.set(columns, records(&[(1, "File"), (2, "Status")])));
    assert!(
        store.set(
            rows,
            UiValue::List(
                [record([
                    ("id", 1u64.into()),
                    ("cells", records(&[(1, "atlas.png"), (2, "Ready")])),
                ])]
                .into()
            )
        )
    );
    let mut tester = mount(
        "app",
        "light",
        r#"import "@fret_ui/app/components/data_table.fret"
        extern readonly columns: List<DataTableColumn> = "host.columns"
        extern readonly rows: List<DataTableRow> = "host.rows""#,
        r#"DataTable(label: "Exports", columns: columns, rows: rows, viewport_height: 48)"#,
        store,
    );
    tester.pump(Duration::ZERO).unwrap();
    let table = Finder::Role(SemanticsRole::Table);
    let table_node = only(&tester, &table);
    let header = keyed(&tester, "data_table_columns");
    let viewport = keyed(&tester, "data_table_viewport");
    let row = part(&tester, "row");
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
    let columns = Finder::Role(SemanticsRole::ColumnHeader)
        .within(Finder::Id(header))
        .find(&tester.snapshot());
    let cells = Finder::Role(SemanticsRole::Cell)
        .within(Finder::Id(row))
        .find(&tester.snapshot());
    assert_eq!(columns.len(), 2);
    assert_eq!(cells.len(), 2);
    let header = tester.tree.bounds(header).unwrap();
    let viewport = tester.tree.bounds(viewport).unwrap();
    assert_eq!(viewport.height, 48.0);
    assert!(header.y + header.height <= viewport.y);
}

#[test]
fn datatable_publishes_the_virtual_row_count_on_the_table_with_the_fixed_header() {
    let mut store = DataStore::new();
    let columns = store.path("host.columns");
    assert!(store.set(columns, records(&[(1, "File")])));
    let mut tester = mount(
        "app",
        "light",
        r#"import "@fret_ui/app/components/data_table.fret"
        extern readonly columns: List<DataTableColumn> = "host.columns""#,
        r#"DataTable(label: "Exports", columns: columns, viewport_height: 30)"#,
        store,
    );
    let mut tables = Tables::default();
    tester
        .pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
            tables.apply_delta(tree, store, Some(mount), delta, |_, _| {});
        })
        .unwrap();
    let viewport = keyed(&tester, "data_table_viewport");
    let bounds = tester.tree.bounds(viewport).unwrap();
    let runtime = tables.get_mut(viewport).unwrap();
    runtime
        .table
        .set_rows(["atlas", "forest", "river"].map(Row::new).into())
        .unwrap();
    runtime
        .table
        .set_columns(vec![ColumnDef::new(
            fret_base::RowKey::Uint(1).focus_key(),
            bounds.width,
        )])
        .unwrap();
    let window = runtime.table.window(WindowRequest {
        viewport: [f64::from(bounds.width), f64::from(bounds.height)],
        ..Default::default()
    });
    runtime
        .reconcile_nodes(&mut tester.tree, &window, |_, _| {})
        .unwrap();
    tester.pump(Duration::ZERO).unwrap();

    let header = keyed(&tester, "data_table_columns");
    let row = runtime
        .row_node(&TableRowKey::Data("atlas".into()))
        .unwrap();
    let table = Finder::Role(SemanticsRole::Table);
    let node = only(&tester, &table);
    assert_eq!(
        tester.tree.semantic_node(node).unwrap().size_of_set,
        Some(4)
    );
    assert_eq!(
        Finder::Role(SemanticsRole::Row)
            .within(table)
            .find(&tester.snapshot()),
        [header, row]
    );
}

#[test]
fn app_button_variants_press_immediately_and_keep_legible_affordances() {
    for theme in ["light", "dark", "high-contrast"] {
        let mut tester = mount(
            "app",
            theme,
            r#"@fret(1)

import "@fret_ui/app/components/button.fret"
"#,
            r#"
            Button &solid(label: "Apply")
            Button &secondary(label: "Secondary", variant: .Secondary)
            Button &outline(label: "Outline", variant: .Outline)
            Button &ghost(label: "Ghost", variant: .Ghost, size: .Lg)
            Button &danger(label: "Delete", variant: .Destructive)
            Button &danger_solid(label: "Purge", variant: .DestructiveSolid)
            "#,
            DataStore::new(),
        );
        tester.pump(Duration::ZERO).unwrap();
        let ghost = only(
            &tester,
            &Finder::Label("Ghost").and(Finder::Role(SemanticsRole::Button)),
        );
        assert_eq!(tester.tree.bounds(ghost).unwrap().height, 36.0);
        let outline = only(
            &tester,
            &Finder::Label("Outline").and(Finder::Role(SemanticsRole::Button)),
        );
        let outline_style = tester.tree.style(outline).unwrap();
        let resting_minimum = if theme == "high-contrast" { 3.0 } else { 1.15 };
        assert!(
            contrast_over(outline_style.border_color, outline_style.background) >= resting_minimum
        );
        let secondary = only(
            &tester,
            &Finder::Label("Secondary").and(Finder::Role(SemanticsRole::Button)),
        );
        let secondary_style = tester.tree.style(secondary).unwrap();
        let palette = registry_palette("app", theme);
        assert_eq!(secondary_style.border_color, palette("$border.subtle"));
        assert_ne!(secondary_style.background, outline_style.background);

        for (which, label) in [
            ("solid", "Apply"),
            ("secondary", "Secondary"),
            ("outline", "Outline"),
            ("ghost", "Ghost"),
            ("danger", "Delete"),
            ("danger_solid", "Purge"),
        ] {
            let finder = Finder::Label(label).and(Finder::Role(SemanticsRole::Button));
            let id = only(&tester, &finder);
            let point = center(&tester, id);
            let caption = tester.tree.children(id)[0];
            let button = PointerButton::Primary;
            let assert_paint = |tester: &FretTester| {
                let style = tester.tree.style(id).unwrap();
                let ink = tester.tree.style(caption).unwrap().text_color;
                let raised = palette("$surface.raised");
                let fill = super::composite_over(style.background, raised);
                assert!(
                    contrast_over(ink, fill) >= 4.5,
                    "{theme}/{which} state {:?} ink {ink:?} over {fill:?}",
                    tester.tree.pseudo_state(id)
                );
                match which {
                    "ghost" => assert_eq!(style.border_color.a, 0.0),
                    "solid" | "danger_solid" => {
                        assert!(
                            contrast_over(style.background, raised) >= 3.0,
                            "{theme}/{which}"
                        );
                        assert_eq!(style.border_color, style.background);
                    }
                    _ => {}
                }
            };
            assert_paint(&tester);
            if which == "danger" {
                let style = tester.tree.style(id).unwrap();
                assert_eq!(style.background, palette("$status.danger-tint"));
                assert_eq!(style.border_color, palette("$status.danger-border"));
                assert_eq!(
                    tester.tree.style(caption).unwrap().text_color,
                    palette("$status.danger-ink")
                );
            }
            if which == "danger_solid" {
                let style = tester.tree.style(id).unwrap();
                assert_eq!(style.background, palette("$status.danger-solid"));
                assert_eq!(
                    tester.tree.style(caption).unwrap().text_color,
                    palette("$status.danger-on-solid")
                );
            }
            tester.hover(&finder, true).unwrap();
            tester.pump(Duration::ZERO).unwrap();
            tester.pump(Duration::from_millis(120)).unwrap();
            assert_paint(&tester);
            let hovered = tester.tree.style(id).unwrap().background;
            if which == "outline" {
                assert_eq!(
                    tester.tree.style(id).unwrap().border_color,
                    palette("$border.strong")
                );
            }
            tester.dispatch(PointerPhase::Down(button).at(PointerId::Mouse, point));
            tester.pump(Duration::ZERO).unwrap();
            let pressed = tester.tree.style(id).unwrap().background;
            assert_ne!(pressed, hovered, "{theme}/{which}: delayed press");
            assert_paint(&tester);
            tester.dispatch(PointerPhase::Up(button).at(PointerId::Mouse, point));
        }
    }
}

#[test]
fn wave2c_dialog_embedded_confirm_dialog_root_style_and_icon_button_regressions() {
    use fret_core::layout::{AxisSizing, ContainerTopology};

    // 1. Embedded Dialog renders inline (not modal), toggles via `open`, and ConfirmDialog
    //    retains its full-width column layout (`W138` + `W140` regression).
    let mut store = DataStore::new();
    let open = store.path("embedded_open");
    let confirm_open = store.path("confirm_open");
    assert!(store.set(open, true.into()));
    assert!(store.set(confirm_open, false.into()));
    let mut ui = mount(
        "app",
        "dark",
        r#"
        import "@fret_ui/app/components/dialog.fret"
        import "@fret_ui/app/components/confirm_dialog.fret"
        extern embedded_open: Bool
        extern confirm_open: Bool
        action confirmed()
        "#,
        r#"
Dialog(
    open <=> embedded_open,
    presentation: .Embedded,
    title: "Inline settings",
    description: "Embedded panel body",
    show_cancel: true,
    show_confirm: true,
) {
    on confirm => emit confirmed()
}
ConfirmDialog(open <=> confirm_open, title: "Archive project")
"#,
        store,
    );
    ui.pump(Duration::ZERO).unwrap();
    let dialog_root = keyed(&ui, "dialog");
    let panel = keyed(&ui, "dialog_panel");
    assert!(
        ui.with_mount(|_, _, base, _| base.control(dialog_root).is_none())
            .unwrap(),
        "embedded Dialog should mount a plain inline box instead of a modal dialog controller"
    );
    assert!(
        ui.tree.layers().paint_order().next().is_none() && ui.tree.layer_surface(panel).is_none(),
        "embedded Dialog panel must render inline, not in a modal overlay layer"
    );
    let panel_bounds = ui.tree.bounds(panel).unwrap();
    assert!(
        panel_bounds.width > 100.0 && panel_bounds.height > 40.0,
        "embedded Dialog panel must have visible inline bounds: {panel_bounds:?}"
    );
    let confirm = Finder::Label("Save changes")
        .and(Finder::Role(SemanticsRole::Button))
        .within(Finder::Id(panel));
    let confirm_btn = only(&ui, &confirm);
    ui.click(&confirm, true).unwrap();
    let actions = ui.take_output().actions;
    assert!(
        actions.iter().any(
            |action| matches!(action, UiAction::Trigger { source, .. } if *source == confirm_btn)
        ),
        "clicking embedded dialog confirm button should emit confirm action: {actions:?}"
    );

    let confirm_root = keyed(&ui, "confirm_dialog");
    let confirm_style = ui.tree.style(confirm_root).unwrap();
    assert_eq!(confirm_style.w, Some(AxisSizing::Percent(100.0)));
    assert_eq!(confirm_style.topology, Some(ContainerTopology::Col));

    // Closing `embedded_open` unmounts the inline panel (only ConfirmDialog's parked panel remains).
    assert!(ui.store.set(open, false.into()));
    ui.pump(Duration::ZERO).unwrap();
    assert!(
        ui.tree.find_by_key(dialog_root, "dialog_panel").is_none(),
        "embedded Dialog panel should hide when `open` becomes false"
    );

    // 2. `Button(size: Icon)` with a prefix slot hides the inner text caption while preserving
    //    its accessible label, whereas `Button(size: Icon)` without icon slots keeps fallback text
    //    (`W138` lowercase `size != icon` regression).
    let mut ui = mount(
        "app",
        "dark",
        r#"import "@fret_ui/app/components/button.fret""#,
        r#"
Button(label: "Close panel", size: .Icon, variant: .Ghost, test_id: "icon_with_prefix") {
    fill prefix {
        frame(w: 14px, h: 14px)
    }
}
Button(label: "Fallback", size: .Icon, variant: .Outline, test_id: "icon_fallback")
"#,
        DataStore::new(),
    );
    ui.pump(Duration::ZERO).unwrap();
    let with_prefix = only(&ui, &Finder::TestId("icon_with_prefix"));
    let prefix_bounds = ui.tree.bounds(with_prefix).unwrap();
    assert_eq!(
        prefix_bounds.width, prefix_bounds.height,
        "icon-size button should be square: {prefix_bounds:?}"
    );
    let has_text_descendant = |root: NodeId| {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if matches!(ui.tree.kind(node), Some(NodeKind::Text(_))) {
                return true;
            }
            stack.extend_from_slice(ui.tree.children(node));
        }
        false
    };
    assert!(
        !has_text_descendant(with_prefix),
        "Button(size: Icon) with prefix slot must suppress the visible caption text"
    );
    assert_eq!(
        only(
            &ui,
            &Finder::Label("Close panel").and(Finder::Role(SemanticsRole::Button))
        ),
        with_prefix
    );
    let fallback = only(&ui, &Finder::TestId("icon_fallback"));
    assert!(
        has_text_descendant(fallback),
        "Button(size: Icon) without prefix/suffix slots should retain fallback caption text"
    );
}
