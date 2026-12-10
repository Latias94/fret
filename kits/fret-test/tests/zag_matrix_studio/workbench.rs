use std::{sync::Arc, time::Duration};

use fret_a11y::accesskit::{Action, Role, Toggled};
use fret_core::{
    EditMode, EditPhase, KeyCode, NavDirection, NodeKind, PointerId, PseudoState, SeatId, UiAction,
    input::CommandDescriptor,
    layout::{Direction, ViewportMetrics},
    semantics::SemanticsRole,
};
use fret_data::{SurfaceEnvironment, UiValue};
use fret_render::Color;
use fret_test::FretTester;

use super::{
    AccessFrame, center, click, down, keyed, labelled_role, mount, move_to, press, replace_text,
    tick, up,
};

#[path = "../zag_matrix_game_hud/paint_probe.rs"]
mod paint_probe;

fn commit(ui: &mut FretTester, path: &str) -> UiAction {
    let path = ui.store.path(path);
    let actions = ui.take_output().actions;
    let mut commits = actions.iter().filter(|action| {
        matches!(
            action,
            UiAction::SetPath {
                phase: EditPhase::Commit,
                ..
            }
        )
    });
    let write = commits
        .next()
        .unwrap_or_else(|| panic!("missing commit: {actions:?}"));
    assert!(commits.next().is_none(), "duplicate commits: {actions:?}");
    assert!(
        matches!(write, UiAction::SetPath { path: target, seat: SeatId::PRIMARY, .. } if *target == path)
    );
    write.clone()
}

#[test]
fn split_panel_disabled_drag_and_double_click_reset_share_host_ratio() {
    let mut ui = mount(
        r#"
import "@fret-ui/studio/components/split_panel.fret"
extern ratio: Number
extern disabled: Bool
"#,
        r#"
col { disabled: disabled
    SplitPanel(ratio <=> ratio, reset_ratio: 0.5, label: "Resize views", min_first: 60, min_second: 60) {
        root { width: 400px; height: 100px }
        slot first { text("Source") }
        slot second { text("Preview") }
    }
}
"#,
        &[("ratio", 0.25.into()), ("disabled", true.into())],
    );
    let divider = keyed(&ui, "divider");
    let first = keyed(&ui, "first");
    let point = center(&ui, divider);
    assert!(AccessFrame::read(&ui).node(divider).is_disabled());
    down(&mut ui, point);
    move_to(&mut ui, point, [point[0] + 80.0, point[1]]);
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    up(&mut ui, point);
    tick(&mut ui);
    assert!(ui.take_output().actions.is_empty());
    let disabled = ui.store.path("disabled");
    assert!(ui.store.set(disabled, false.into()));
    tick(&mut ui);
    assert!(!AccessFrame::read(&ui).node(divider).is_disabled());
    let before = ui.tree.visual_bounds(first).unwrap().width;
    let point = center(&ui, divider);
    let end = [point[0] + 100.0, point[1]];
    down(&mut ui, point);
    move_to(&mut ui, point, end);
    tick(&mut ui);
    assert_eq!(
        ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
        divider
    );
    assert!(ui.tree.visual_bounds(first).unwrap().width > before + 90.0);
    up(&mut ui, end);
    tick(&mut ui);
    let drag = commit(&mut ui, "ratio");
    let UiAction::SetPath {
        path,
        mode: EditMode::Absolute(value),
        ..
    } = &drag
    else {
        panic!("expected absolute divider ratio")
    };
    let ratio = value.as_f64().unwrap();
    assert!((0.49..0.52).contains(&ratio), "dragged ratio: {ratio}");
    assert!(ui.store.set(*path, 0.6.into()));
    assert!(super::accept(&mut ui, &drag, 0.6.into()));
    ui.pump(Duration::from_millis(600)).unwrap();
    assert_eq!(
        AccessFrame::read(&ui).node(divider).numeric_value(),
        Some(0.6)
    );
    click(&mut ui, divider);
    click(&mut ui, divider);
    let reset = commit(&mut ui, "ratio");
    assert!(matches!(
        reset,
        UiAction::SetPath {
            mode: EditMode::Absolute(UiValue::F64(0.5)),
            ..
        }
    ));
    assert!(ui.store.set(*path, 0.5.into()));
    assert!(super::accept(&mut ui, &reset, 0.5.into()));
    tick(&mut ui);
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(
        AccessFrame::read(&ui).node(divider).numeric_value(),
        Some(0.5)
    );
}

fn painted_text(ui: &FretTester, value: &str) -> Option<fret_core::NodeId> {
    ui.tree.node_ids().find(|&node| {
        ui.tree.is_painted(node)
            && matches!(ui.tree.kind(node), Some(NodeKind::Text(text)) if text == value)
    })
}

#[test]
fn narrow_log_console_reflows_the_same_selectable_message_at_double_text_scale() {
    let mut ui = mount(
        r#"import "@fret-ui/studio/components/log_console.fret""#,
        r#"
LogConsole(label: "Build log", count: "1 entry", view_height: 190, rows: [
    { id: "mesh", time: "12:34:56.789", level: "success", message: "Mesh imported", repeats: 1234,
      detail: "Assets / Environment / Dock" },
]) { root { width: 320px } }
"#,
        &[],
    );
    let message = keyed(&ui, "message");
    let time = keyed(&ui, "time");
    let repeat = keyed(&ui, "repeats");
    let severity = painted_text(&ui, "Success").unwrap();
    let panel = ui
        .tree
        .visual_bounds(ui.tree.parent(keyed(&ui, "header")).unwrap())
        .unwrap();
    assert!((panel.width - 320.0).abs() <= 0.5);

    for scale in [1.0, 2.0] {
        apply_preferences(&mut ui, scale, false);
        let message_bounds = ui.tree.visual_bounds(message).unwrap();
        let time_bounds = ui.tree.visual_bounds(time).unwrap();
        assert!(message_bounds.width >= 64.0, "{message_bounds:?}");
        assert_eq!(message_bounds.y > time_bounds.y + 1.0, scale == 2.0);
        assert_eq!(keyed(&ui, "message"), message);
        paint_probe::assert_full_ink(
            &mut ui,
            &[
                (time, "12:34:56.789"),
                (severity, "Success"),
                (message, "Mesh imported"),
                (repeat, "×1234"),
            ],
            scale,
        );
    }
    #[cfg(feature = "cpu-golden")]
    paint_probe::capture(&mut ui, "log-console-320px-2x.png");
    let bounds = ui.tree.visual_bounds(message).unwrap();
    let start = [bounds.x + 1.0, bounds.y + bounds.height * 0.5];
    let end = [bounds.x + bounds.width - 1.0, start[1]];
    down(&mut ui, start);
    move_to(&mut ui, start, end);
    up(&mut ui, end);
    tick(&mut ui);
    assert_eq!(ui.tree.copy_selection(ui.root()), Some("Mesh imported"));
    assert!(ui.take_output().actions.is_empty());
}

fn apply_preferences(ui: &mut FretTester, scale: f32, high_contrast: bool) {
    let mut environment =
        SurfaceEnvironment::new(ViewportMetrics::new(super::SIZE.into()), 96.0, 1.0)
            .with_font_scale(scale);
    environment.high_contrast = high_contrast;
    ui.store
        .set_surface_environment(&ui.tree, ui.root(), environment);
    ui.set_viewport(environment.viewport);
    tick(ui);
}

fn inspector_row() -> UiValue {
    fn object<const N: usize>(fields: [(&str, UiValue); N]) -> UiValue {
        UiValue::Object(Arc::new(
            fields
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect(),
        ))
    }
    let choices = ["Simple", "Detailed"].map(|key| object([("id", key.into())]));
    object([
        ("id", "quality".into()),
        ("label", "Quality".into()),
        ("channels", UiValue::List([].into())),
        (
            "scalar",
            object([
                ("id", "quality/scalar".into()),
                ("kind", "enum".into()),
                ("number", "SameNull".into()),
                ("boolean", "SameNull".into()),
                ("text", object([("Same", "Simple".into())])),
                ("choices", UiValue::List(choices.into())),
                ("editable", true.into()),
                ("driven", false.into()),
                ("read_only_reason", UiValue::Null),
            ]),
        ),
    ])
}

#[test]
fn workbench_high_contrast_active_marker_does_not_replace_the_committed_selection() {
    let mut ui = mount(
        r#"
import "@fret-ui/studio/components/workbench_inspector.fret"
action edit_property(InspectorEditRequest)
"#,
        r#"
PropertyInspector(model: { document: 1u64, targets: [1u64] }, edit_request: edit_property) {
    root { width: 320px; height: 260px }
}
"#,
        &[],
    );
    apply_preferences(&mut ui, 1.0, true);
    let inspector = keyed(&ui, "property-inspector");
    ui.with_mount(|_, store, _, mounted| {
        assert!(mounted.publish_typed_controller_output(
            store,
            inspector,
            "rows",
            &UiValue::List([inspector_row()].into()),
        ));
    })
    .unwrap();
    tick(&mut ui);
    let trigger = labelled_role(&ui, "Quality", Some(SemanticsRole::ComboBox));
    assert!(ui.tree.set_focus_in(ui.root(), trigger));
    press(&mut ui, KeyCode::Enter);
    ui.pump_until_settled().unwrap();
    let [simple, detailed] =
        ["Simple", "Detailed"].map(|label| labelled_role(&ui, label, Some(SemanticsRole::Option)));
    press(&mut ui, KeyCode::Home);
    let both = ui.tree.style(simple).unwrap();
    let selection = both.decoration.unwrap();
    assert!(
        selection
            .shadows
            .iter()
            .any(|shadow| shadow.inset && shadow.spread > 0.0)
    );
    assert!(both.border_color.a > 0.0);
    press(&mut ui, KeyCode::Arrow(NavDirection::Down));
    let access = AccessFrame::read(&ui);
    let owner = ui.tree.focused().unwrap();
    assert_eq!(
        access.node(owner).active_descendant(),
        Some(access.id(detailed))
    );
    assert_eq!(access.node(simple).is_selected(), Some(true));
    assert_eq!(access.node(detailed).is_selected(), Some(false));
    let selected = ui.tree.style(simple).unwrap();
    let active = ui.tree.style(detailed).unwrap();
    assert_eq!(selected.decoration.unwrap().shadows, selection.shadows);
    assert_eq!(selected.border_color.a, 0.0);
    assert!(
        active
            .decoration
            .is_none_or(|decoration| decoration.shadows.is_empty())
    );
    assert!(
        ui.tree
            .inspect_paint_border_widths(detailed)
            .unwrap()
            .0
            .iter()
            .any(|width| *width >= 4.0)
    );
    let panel = ui
        .tree
        .style(ui.tree.parent(detailed).unwrap())
        .unwrap()
        .background;
    let luminance = |color: Color| color.r * 0.2126 + color.g * 0.7152 + color.b * 0.0722;
    assert_eq!(active.border_color.a, 1.0);
    assert!((luminance(active.border_color) + 0.05) / (luminance(panel) + 0.05) >= 3.0);
    assert!(ui.take_output().actions.is_empty());
    #[cfg(feature = "cpu-golden")]
    paint_probe::capture(&mut ui, "workbench-inspector-hc-active-vs-selected.png");
    press(&mut ui, KeyCode::Escape);
    ui.pump_until_settled().unwrap();
    assert_eq!(ui.tree.focused(), Some(trigger));
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn log_console_query_to_zero_and_back_retires_the_empty_projection() {
    let mut ui = mount(
        r#"import "@fret-ui/studio/components/log_console.fret""#,
        r#"
LogConsole(rows: [
    { id: "mesh", message: "Mesh imported", level: "info" },
    { id: "font", message: "Font fallback", level: "warning" },
], empty_label: "No matching log entries")
"#,
        &[],
    );
    let search = keyed(&ui, "search");
    assert!(painted_text(&ui, "Mesh imported").is_some());
    assert!(painted_text(&ui, "Font fallback").is_some());
    assert!(painted_text(&ui, "No matching log entries").is_none());
    click(&mut ui, search);
    replace_text(&mut ui, search, "shader");
    assert!(painted_text(&ui, "Mesh imported").is_none());
    assert!(painted_text(&ui, "Font fallback").is_none());
    let empty = painted_text(&ui, "No matching log entries").unwrap();
    let native = AccessFrame::read(&ui);
    assert_eq!(native.update.focus, native.id(search));
    assert_eq!(native.node(search).value(), Some("shader"));
    assert_eq!(native.node(empty).value(), Some("No matching log entries"));
    replace_text(&mut ui, search, "  FONT  ");
    assert!(painted_text(&ui, "Font fallback").is_some());
    assert!(painted_text(&ui, "Mesh imported").is_none());
    assert!(painted_text(&ui, "No matching log entries").is_none());
    assert!(AccessFrame::read(&ui).bridge.published_id(empty).is_none());
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn command_palette_keeps_the_current_inset_during_press_and_executes_one_registered_command() {
    let mut ui = mount(
        r#"
import "@fret-ui/studio/components/command_palette.fret"
state opened: Bool = false
state query: String = ""
"#,
        r#"CommandPalette(open <=> opened, query <=> query)"#,
        &[],
    );
    let action = ui
        .store
        .action_interner_mut()
        .intern("studio.align-selection");
    ui.tree
        .commands_mut()
        .register(CommandDescriptor::new(action, "Align selection"));
    let trigger = keyed(&ui, "palette-open");
    click(&mut ui, trigger);
    let search = keyed(&ui, "palette-query");
    assert_eq!(ui.tree.focused(), Some(search));
    let row = labelled_role(&ui, "Align selection", Some(SemanticsRole::Option));
    let native = AccessFrame::read(&ui);
    assert_eq!(
        native.node(search).active_descendant(),
        Some(native.id(row))
    );
    let inset = |ui: &FretTester| {
        ui.tree
            .style(row)
            .unwrap()
            .decoration
            .unwrap()
            .shadows
            .into_iter()
            .find(|shadow| shadow.inset && shadow.spread == 2.0)
    };
    let resting = ui.tree.style(row).unwrap().background;
    let before = inset(&ui).expect("current result has a 2px inset");
    let point = center(&ui, row);
    down(&mut ui, point);
    tick(&mut ui);
    assert!(ui.tree.pseudo_state(row).contains(PseudoState::ACTIVE));
    assert_eq!(inset(&ui), Some(before));
    assert_ne!(ui.tree.style(row).unwrap().background, resting);
    assert!(ui.take_output().actions.is_empty());
    up(&mut ui, point);
    tick(&mut ui);
    let actions = ui.take_output().actions;
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action: executed, seat: SeatId::PRIMARY, .. }] if *executed == action),
        "{actions:?}"
    );
    ui.pump_until_settled().unwrap();
    assert_eq!(ui.tree.focused(), Some(trigger));
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn dock_tabs_keep_dirty_labels_and_selected_panel_during_an_rtl_veto() {
    let mut ui = mount(
        r#"
import "@fret-ui/studio/components/dock_tab_bar.fret"
extern active: RowKey?
"#,
        r#"
DockTabBar(active <=> active, tabs: [
    { id: "mesh", label: "Mesh", dirty: true, closable: true },
    { id: "rig", label: "Rig" },
])
"#,
        &[("active", "mesh".into())],
    );
    let mesh = labelled_role(&ui, "Mesh, unsaved changes", Some(SemanticsRole::Tab));
    let rig = labelled_role(&ui, "Rig", Some(SemanticsRole::Tab));
    let native = AccessFrame::read(&ui);
    assert_eq!(native.node(mesh).is_selected(), Some(true));
    assert_eq!(native.node(rig).role(), Role::Tab);
    let root = ui.root();
    assert!(ui.tree.set_focus_in(root, mesh));
    ui.store.set_system_locale(Some("ar"), Direction::Rtl);
    tick(&mut ui);
    assert!(ui.tree.resolved_layout_direction(rig).is_rtl());
    press(&mut ui, KeyCode::Arrow(NavDirection::Left));
    assert_eq!(ui.tree.focused(), Some(rig));
    let write = commit(&mut ui, "active");
    assert!(
        matches!(&write, UiAction::SetPath { mode: EditMode::Absolute(value), .. } if value.as_str() == Some("rig"))
    );
    assert!(super::reject(&mut ui, &write));
    tick(&mut ui);
    let native = AccessFrame::read(&ui);
    assert_eq!(native.node(mesh).is_selected(), Some(true));
    assert_eq!(native.node(rig).is_selected(), Some(false));
    assert_eq!(native.update.focus, native.id(rig));
}

#[test]
fn tool_strip_toggle_and_radio_requests_follow_host_acceptance() {
    let mut ui = mount(
        r#"
import "@fret-ui/studio/components/tool_strip.fret"
extern enabled: Bool
extern active: RowKey
action selected(RowKey) = "studio.tool"
"#,
        r#"
ToolStrip(active_key: active, tools: [
    { id: "move", label: "Move" },
    { id: "rotate", label: "Rotate" },
    { id: "snap", label: "Snap", checked: enabled },
]) { on activate(id) => emit selected(id) }
"#,
        &[("enabled", false.into()), ("active", "move".into())],
    );
    let [move_tool, rotate, toggle] = ["Move", "Rotate", "Snap"]
        .map(|label| labelled_role(&ui, label, Some(SemanticsRole::Button)));
    let baseline = AccessFrame::read(&ui);
    assert_eq!(baseline.node(toggle).toggled(), Some(Toggled::False));
    ui.pump_until_settled().unwrap();
    let active_color = ui.tree.style(move_tool).unwrap().background;
    let actions = |ui: &mut FretTester, name: &str| {
        let actions = ui.take_output().actions;
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { action, payload: Some(value), seat: SeatId::PRIMARY, .. }]
            if ui.store.action_interner().resolve(*action) == Some("studio.tool") && value.as_str() == Some(name)),
            "{actions:?}"
        );
    };
    baseline.perform(&mut ui, toggle, Action::Click);
    actions(&mut ui, "snap");
    assert_eq!(
        AccessFrame::read(&ui).node(toggle).toggled(),
        Some(Toggled::False)
    );
    click(&mut ui, rotate);
    actions(&mut ui, "rotate");
    ui.pump_until_settled().unwrap();
    assert_eq!(ui.tree.style(move_tool).unwrap().background, active_color);
    assert!(!ui.tree.pseudo_state(rotate).contains(PseudoState::SELECTED));
    let active = ui.store.path("active");
    let enabled = ui.store.path("enabled");
    assert!(ui.store.set(active, "rotate".into()));
    assert!(ui.store.set(enabled, true.into()));
    tick(&mut ui);
    assert_eq!(
        AccessFrame::read(&ui).node(toggle).toggled(),
        Some(Toggled::True)
    );
    assert!(ui.tree.pseudo_state(rotate).contains(PseudoState::SELECTED));
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn narrow_rtl_dock_reveals_the_last_tab_and_preserves_the_insertion_edge_on_close_veto() {
    let mut ui = mount(
        r#"
import "@fret-ui/studio/components/dock_tab_bar.fret"
extern active: RowKey?
action close_tab(TabCloseRequest)
"#,
        r#"
DockTabBar(active <=> active, tabs: [
    { id: "scene", label: "Scene overview" },
    { id: "materials", label: "Material library" },
    { id: "animation", label: "Animation", closable: true, reorder_target: "before" },
]) {
    root { width: 184px }
    on close(request) => emit close_tab(request)
}
"#,
        &[("active", "scene".into())],
    );

    let first = labelled_role(&ui, "Scene overview", Some(SemanticsRole::Tab));
    let last = labelled_role(&ui, "Animation", Some(SemanticsRole::Tab));
    let strip = keyed(&ui, "dock_strip");
    assert!(ui.tree.scroll_limit(strip)[0] > 0.0);
    assert!(ui.tree.set_focus_in(ui.root(), first));
    press(&mut ui, KeyCode::End);
    assert_eq!(ui.tree.focused(), Some(last));
    let tab_bounds = ui.tree.bounds(last).unwrap();
    let visible = ui.tree.visual_bounds(last).unwrap();
    assert!((visible.width - tab_bounds.width).abs() <= 1.0);
    let write = commit(&mut ui, "active");
    assert!(super::reject(&mut ui, &write));
    tick(&mut ui);
    ui.store.set_system_locale(Some("ar"), Direction::Rtl);
    tick(&mut ui);
    assert_eq!(ui.tree.focused(), Some(last));
    let tab_bounds = ui.tree.visual_bounds(last).unwrap();
    let marker = ui
        .tree
        .children(last)
        .iter()
        .copied()
        .find(|&child| {
            ui.tree
                .bounds(child)
                .is_some_and(|bounds| bounds.width == 2.0)
        })
        .expect("2px reorder marker");
    let bounds = ui.tree.visual_bounds(marker).unwrap();
    assert!(
        (bounds.x + bounds.width - tab_bounds.x - tab_bounds.width).abs() <= 1.0,
        "marker {bounds:?}, tab {tab_bounds:?}"
    );
    let hit = ui
        .tree
        .hit_test(ui.root(), [bounds.x + 1.0, bounds.y + 2.0]);
    assert!(hit.is_some());
    assert_ne!(hit, Some(marker));
    let close_button = labelled_role(&ui, "Close Animation", Some(SemanticsRole::Button));
    click(&mut ui, close_button);
    assert!(ui.take_output().actions.iter().any(|action| matches!(action,
        UiAction::Trigger { action, .. } if ui.store.action_interner().resolve(*action) == Some("close_tab"))));
    tick(&mut ui);
    let native = AccessFrame::read(&ui);
    assert_eq!(native.node(first).is_selected(), Some(true));
    assert_eq!(native.node(last).is_selected(), Some(false));
    assert_eq!(
        labelled_role(&ui, "Animation", Some(SemanticsRole::Tab)),
        last
    );
}
