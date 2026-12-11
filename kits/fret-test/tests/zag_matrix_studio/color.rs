use std::sync::Arc;

use fret_a11y::accesskit::{Action, Invalid, Role};
use fret_core::{KeyCode, NodeId, SeatId, UiAction, layout::Length, semantics::SemanticsRole};
use fret_data::UiValue;
use fret_render::Color;
use fret_test::FretTester;

use super::{AccessFrame, click, keyed, labelled_role, mount, press, replace_text, tick};

const WORKBENCH: &str = r#"
import "@fret_ui/studio/components/workbench_color_picker.fret"
import { ColorPickerView } from "@fret_ui/studio/components/color_picker_popover.fret"
extern readonly locked: Bool
extern popup_open: Bool
extern picker_view: ColorPickerView
extern hex_value: String
action color_show(RowKey?) = "color.show"
"#;

fn publish(ui: &mut FretTester, name: &str, value: impl Into<UiValue>) {
    let path = ui.store.find_path(name).unwrap();
    assert!(ui.store.set(path, value.into()), "publish {name}");
}

fn part(ui: &FretTester, parent: NodeId, name: &str) -> NodeId {
    let mount = ui.mounted().unwrap();
    mount
        .live_nodes()
        .find(|&node| {
            mount.part(node) == Some(name)
                && std::iter::successors(Some(node), |&node| ui.tree.parent(node))
                    .any(|node| node == parent)
        })
        .unwrap_or_else(|| panic!("picker part {name}"))
}

fn picker_view(invalid: Option<&str>, preview: bool) -> UiValue {
    UiValue::Object(Arc::new(
        [
            ("open".into(), true.into()),
            (
                "linear".into(),
                Color::from_linear(4.0, 0.5, 0.25, 1.0).into(),
            ),
            (
                "plane_color".into(),
                Color::from_linear(1.0, 0.125, 0.0625, 1.0).into(),
            ),
            ("hue".into(), 4.0.into()),
            ("saturation".into(), 0.9375.into()),
            ("tone".into(), 1.0.into()),
            ("alpha".into(), 1.0.into()),
            ("red".into(), 1.0.into()),
            ("green".into(), 0.125.into()),
            ("blue".into(), 0.0625.into()),
            ("ev".into(), 2.0.into()),
            ("ev_min".into(), (-8.0).into()),
            ("ev_max".into(), 8.0.into()),
            ("ev_step".into(), 0.25.into()),
            ("plane_x".into(), Length::Percent(93.75).into()),
            ("plane_y".into(), Length::Percent(0.0).into()),
            ("hue_x".into(), Length::Percent(1.0).into()),
            ("alpha_x".into(), Length::Percent(100.0).into()),
            ("ev_x".into(), Length::Percent(62.5).into()),
            ("plane_mode".into(), 0.0.into()),
            ("readout".into(), "hex".into()),
            ("invalid_part".into(), invalid.unwrap_or("").into()),
            ("hex".into(), "#FF8844".into()),
            ("hex_sdr_preview".into(), preview.into()),
            ("sampling".into(), false.into()),
        ]
        .into_iter()
        .collect(),
    ))
}

#[test]
fn workbench_color_default_and_custom_triggers_respect_read_only() {
    for body in [
        r##"
WorkbenchColorPicker(color: #26a, label: "Material tint", read_only: locked, row: 1u64,
    open <=> popup_open, hex <=> hex_value) {
    on open(row: key) => emit color_show(key)
}
"##,
        r##"
WorkbenchColorPicker(color: #26a, label: "Material tint", read_only: locked, row: 1u64,
    open <=> popup_open, hex <=> hex_value) {
    on open(row: key) => emit color_show(key)
    fill trigger {
        text("Material tint", w: 150px, h: 32px, selectable: false)
    }
}
"##,
    ] {
        let mut ui = mount(
            WORKBENCH,
            body,
            &[
                ("locked", true.into()),
                ("popup_open", false.into()),
                ("hex_value", "".into()),
            ],
        );
        let trigger = labelled_role(&ui, "Material tint", Some(SemanticsRole::Button));
        assert!(AccessFrame::read(&ui).node(trigger).is_disabled());
        click(&mut ui, trigger);
        assert!(ui.take_output().actions.is_empty());
        let panel = keyed(&ui, "color-picker-panel");
        assert!(!ui.tree.layers().contains(panel));

        let path = ui.store.path("locked");
        assert!(ui.store.set(path, false.into()));
        tick(&mut ui);
        let native = AccessFrame::read(&ui);
        assert!(!native.node(trigger).is_disabled());
        click(&mut ui, trigger);
        let actions = ui.take_output().actions;
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { action, payload, seat: SeatId::PRIMARY, .. }]
            if ui.store.action_interner().resolve(*action) == Some("color.show")
                && payload.as_ref() == Some(&UiValue::U64(1))),
            "{actions:?}"
        );
        publish(&mut ui, "popup_open", true);
        tick(&mut ui);
        let native = AccessFrame::read(&ui);
        assert!(ui.tree.layers().contains(panel));
        assert_eq!(native.node(panel).role(), Role::Dialog);
        assert_eq!(native.node(panel).label(), Some("Material tint"));
    }
}

#[test]
fn hdr_hex_error_is_related_to_the_focused_editor_and_escape_rolls_back_the_draft() {
    let mut ui = mount(
        WORKBENCH,
        r##"WorkbenchColorPicker(color: #f84, label: "Emission", read_only: locked,
            open <=> popup_open, picker_view <=> picker_view, hex <=> hex_value)"##,
        &[
            ("locked", false.into()),
            ("popup_open", true.into()),
            ("picker_view", picker_view(None, true)),
            ("hex_value", "#FF8844".into()),
        ],
    );
    let panel = keyed(&ui, "color-picker-panel");
    let hex = part(&ui, panel, "hex");
    assert_eq!(AccessFrame::read(&ui).node(hex).value(), Some("#FF8844"));
    assert!(ui.tree.is_painted(part(&ui, panel, "exposure_track")));
    let root = ui.root();
    assert!(ui.tree.set_focus_in(root, hex));
    replace_text(&mut ui, hex, "#MISMATCH");
    // The mounted color skin consumes the host's validation projection.
    publish(&mut ui, "picker_view", picker_view(Some("hex"), true));
    tick(&mut ui);
    let error = ui
        .tree
        .node_ids()
        .find(|&node| {
            ui.tree
                .text_content(node)
                .is_some_and(|text| text.as_str() == "Enter #RRGGBB or #RRGGBBAA.")
        })
        .unwrap();
    let native = AccessFrame::read(&ui);
    assert_eq!(native.update.focus, native.id(hex));
    assert_eq!(native.node(hex).invalid(), Some(Invalid::True));
    assert_eq!(native.node(hex).error_message(), Some(native.id(error)));
    assert_eq!(
        native.node(error).value(),
        Some("Enter #RRGGBB or #RRGGBBAA.")
    );
    assert_eq!(ui.tree.text_edit(hex).unwrap().draft(), "#MISMATCH");

    press(&mut ui, KeyCode::Escape);
    publish(&mut ui, "picker_view", picker_view(None, true));
    tick(&mut ui);
    let native = AccessFrame::read(&ui);
    assert_eq!(native.node(hex).value(), Some("#FF8844"));
    assert!(native.node(hex).error_message().is_none());
    assert!(native.bridge.published_id(error).is_none());
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn sdr_picker_exposes_hex_only_after_the_host_unlocks_its_color_session() {
    let mut ui = mount(
        r#"
import "@fret_ui/studio/components/color_picker_popover.fret"
state opened: Bool = false
state picker_view: ColorPickerView = { readout: "hex" }
extern readonly locked: Bool
extern hex_value: String
"#,
        r#"
ColorPickerPopover(
    open <=> opened,
    hex <=> hex_value,
    picker_view <=> picker_view,
    read_only: locked,
    label: "Diffuse",
) {
    on open => set opened = true
    on dismiss => set opened = false
}
"#,
        &[("locked", false.into()), ("hex_value", "".into())],
    );
    let panel = keyed(&ui, "color-picker-panel");
    let trigger = labelled_role(&ui, "Diffuse", Some(SemanticsRole::Button));
    AccessFrame::read(&ui).perform(&mut ui, trigger, Action::Click);
    ui.pump_until_settled().unwrap();
    assert!(ui.tree.layers().contains(panel));
    let hex = part(&ui, panel, "hex");
    publish(&mut ui, "locked", true);
    tick(&mut ui);
    eprintln!(
        "diagnostic sdr after lock: generation={:?}, hex={:?}, native={:?}",
        ui.tree.layer_open_generation(panel),
        ui.tree.visual_bounds(hex),
        AccessFrame::read(&ui).bridge.published_id(hex)
    );
    assert!(AccessFrame::read(&ui).node(hex).is_read_only());
    publish(&mut ui, "locked", false);
    publish(&mut ui, "hex_value", "#336699");
    tick(&mut ui);
    let native = AccessFrame::read(&ui);
    eprintln!(
        "diagnostic sdr after unlock: generation={:?}, hex={:?}, native={:?}",
        ui.tree.layer_open_generation(panel),
        ui.tree.visual_bounds(hex),
        native.bridge.published_id(hex)
    );
    assert!(!native.node(hex).is_disabled());
    assert_eq!(native.node(hex).value(), Some("#336699"));
    assert!(
        crate::package_fixtures::parts(&ui, "exposure_track")
            .next()
            .is_none()
    );
    let root = ui.root();
    assert!(ui.tree.set_focus_in(root, hex));
    replace_text(&mut ui, hex, "#12345Z");
    press(&mut ui, KeyCode::Escape);
    assert_eq!(AccessFrame::read(&ui).node(hex).value(), Some("#336699"));
    press(&mut ui, KeyCode::Escape);
    ui.pump_until_settled().unwrap();
    assert!(!ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.focused(), Some(trigger));
}
