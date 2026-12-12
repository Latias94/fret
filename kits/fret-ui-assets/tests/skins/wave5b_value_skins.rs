use std::time::Duration;

use fret_core::{
    InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, NodeStyle, PseudoState, SeatId, UiAction,
    input::{PointerButton, PointerId, PointerPhase},
    layout::ViewportMetrics,
    semantics::SemanticsRole,
};
use fret_data::{DataStore, SurfaceEnvironment, patch::MountOptions};
use fret_render::{Color, Corners, Rect};
use fret_test::{Finder, FretTester};

use super::common::{key, unique as find};

const PALETTES: [&str; 3] = ["light", "dark", "high-contrast"];

fn mount(palette: &str, declarations: &str, body: &str, store: DataStore) -> FretTester {
    let palette_module = palette.replace('-', "_");
    let source = format!(
        r#"@fret(1)
import "@fret_ui/app"
import {{ {palette_module} }} from "@fret_ui/app/themes/{palette_module}.fret"
{declarations}
export component Fixture() {{
    col(w: 500px, pad: 8px, gap: 8px, bg: $AppTokens.surface.base)
        @theme(apply: {palette_module}) {{
        {body}
        stack(w: 0px, h: 0px, overflow: .clip, hit: .none, a11y: .decorative) {{
            frame(key: "surface.base", bg: $AppTokens.surface.base)
            frame(key: "surface.raised", bg: $AppTokens.surface.raised)
            frame(key: "surface.elevated", bg: $AppTokens.surface.elevated)
            frame(key: "surface.overlay", bg: $AppTokens.surface.overlay)
            frame(key: "accent.primary", bg: $AppTokens.accent.primary)
            frame(key: "text.primary", bg: $AppTokens.text.primary)
            frame(key: "border.focus", bg: $AppTokens.border.focus)
            frame(key: "status.danger", bg: $AppTokens.status.danger)
        }}
    }}
}}
"#
    );
    let blueprint = crate::package_fixtures::fixture(&source);
    let mut ui = FretTester::mount_with_options(
        blueprint,
        "Fixture",
        (500.0, 630.0),
        fret_base::CONTROL_TAGS,
        store,
        MountOptions::default(),
    )
    .unwrap();
    settle(&mut ui);
    ui
}

fn settle(ui: &mut FretTester) {
    ui.pump(Duration::ZERO).unwrap();
    ui.pump(Duration::from_millis(150)).unwrap();
}

#[track_caller]
fn keyed(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn style(ui: &FretTester, id: NodeId) -> NodeStyle {
    ui.tree.style(id).unwrap()
}

fn token(ui: &FretTester, name: &str) -> Color {
    style(ui, keyed(ui, name)).background
}

fn contrast(a: Color, b: Color) -> f32 {
    let luminance = |color: Color| 0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b;
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn center(rect: Rect) -> [f32; 2] {
    [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
}

fn labelled_part(ui: &FretTester, key: &str, label: &str) -> NodeId {
    let caption = ui
        .tree
        .node_ids()
        .find(|&node| {
            ui.tree.key(node) == Some(key)
                && matches!(ui.tree.text_content(node), Some(fret_core::text::TextContent::Plain(value)) if value == label)
        })
        .unwrap_or_else(|| panic!("missing {key} for {label}"));
    ui.tree.parent(caption).unwrap()
}

fn hover(ui: &mut FretTester, id: NodeId) {
    let point = center(ui.tree.visual_bounds(id).unwrap());
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
    settle(ui);
}

fn press(ui: &mut FretTester, id: NodeId) -> [f32; 2] {
    let point = center(ui.tree.visual_bounds(id).unwrap());
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point));
    ui.pump(Duration::ZERO).unwrap();
    point
}

fn release(ui: &mut FretTester, point: [f32; 2]) {
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point));
    settle(ui);
}

#[test]
fn slider_track_contrasts_on_all_surfaces_and_pressed_hc_thumb_keeps_its_edge() {
    for palette in PALETTES {
        let mut ui = mount(
            palette,
            "state volume: Number = 50",
            r#"
frame &raised(key: "raised", w: 320px, bg: $AppTokens.surface.raised) {
    Slider(value <=> volume)
}
"#,
            DataStore::new(),
        );
        let track = keyed(&ui, "slider_track");
        let thumb = keyed(&ui, "slider_thumb");
        let fill = keyed(&ui, "slider_fill");
        assert_eq!(ui.tree.bounds(track).unwrap().height, 5.0);
        let minimum = if palette == "high-contrast" { 7.0 } else { 3.0 };
        for surface in [
            "surface.base",
            "surface.raised",
            "surface.elevated",
            "surface.overlay",
        ] {
            let ratio = contrast(style(&ui, track).background, token(&ui, surface));
            assert!(ratio >= minimum, "{palette}/{surface}: {ratio:.3}:1");
        }
        ui.hover(&Finder::Key("slider_thumb"), true).unwrap();
        settle(&mut ui);
        let hovered = style(&ui, thumb).background;
        let point = press(&mut ui, thumb);
        assert_ne!(
            style(&ui, thumb).background,
            hovered,
            "{palette}: {point:?}, hit={:?}, state={:?}, capture={:?}",
            ui.tree.hit_test(ui.root(), point),
            ui.tree.pseudo_state(thumb),
            ui.tree.pointer_capture(PointerId::Mouse)
        );
        if palette == "high-contrast" {
            assert!(contrast(style(&ui, thumb).border_color, style(&ui, fill).background) >= 3.0);
        }
        release(&mut ui, point);
    }
}

#[test]
fn range_and_scroll_skins_highlight_the_controller_capture_target() {
    let mut ui = mount(
        "dark",
        "state bounds: List<Number> = [30, 40]",
        r#"
RangeSlider(value <=> bounds, collision: "swap")
ScrollArea(visibility: "always", h: 120px) {
    frame(h: 360px)
}
"#,
        DataStore::new(),
    );
    let lower = keyed(&ui, "slider_thumb");
    let upper = keyed(&ui, "slider_upper_thumb");
    let track = ui.tree.visual_bounds(keyed(&ui, "slider_track")).unwrap();
    let start = [track.x + track.width * 0.15, center(track)[1]];
    let end = [track.x + track.width * 0.75, start[1]];
    let accent = token(&ui, "accent.primary");
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, start));
    settle(&mut ui);
    assert_eq!(ui.tree.state_attr(lower, "data-active"), Some("true"));
    assert_eq!(style(&ui, lower).background, accent);
    ui.dispatch(PointerPhase::Move([end[0] - start[0], 0.0]).at(PointerId::Mouse, end));
    settle(&mut ui);
    assert_ne!(ui.tree.state_attr(lower, "data-active"), Some("true"));
    assert_eq!(ui.tree.state_attr(upper, "data-active"), Some("true"));
    assert_ne!(style(&ui, lower).background, accent);
    assert_eq!(style(&ui, upper).background, accent);
    release(&mut ui, end);

    let scrollbar = keyed(&ui, "scroll_area_track");
    let [thumb] = ui.tree.children(scrollbar).try_into().unwrap();
    let point = press(&mut ui, scrollbar);
    assert_eq!(
        ui.tree.state_attr(thumb, "data-active"),
        Some("true"),
        "track={:?}, thumb={:?}, hit={:?}, offset={:?}, limit={:?}",
        ui.tree.visual_bounds(scrollbar),
        ui.tree.visual_bounds(thumb),
        ui.tree.hit_test(ui.root(), point),
        ui.tree.scroll_offset(keyed(&ui, "scroll_area_viewport")),
        ui.tree.scroll_limit(keyed(&ui, "scroll_area_viewport"))
    );
    assert_eq!(style(&ui, thumb).background, token(&ui, "text.primary"));
    release(&mut ui, point);
    assert_ne!(ui.tree.state_attr(thumb, "data-active"), Some("true"));
}

#[test]
fn selected_segments_and_checked_toggles_stay_distinct_through_pointer_feedback() {
    for palette in PALETTES {
        let mut ui = mount(
            palette,
            r#"
state segment: RowKey? = 1u64
state checked: Bool = true
"#,
            r#"
SegmentedControl(selected <=> segment, items: [
                { id: 1u64, label: "Selected" }, { id: 2u64, label: "Other" },
            ])
SegmentedControl(selected: 3u64, items: [
                { id: 3u64, label: "Disabled selection", disabled: true },
            ])
Toggle(label: "Checked toggle", checked <=> checked)
Toggle(label: "Unchecked toggle", checked: false)
"#,
            DataStore::new(),
        );
        let [selected_id, other, disabled] =
            ["Selected", "Other", "Disabled selection"].map(|label| {
                find(
                    &ui,
                    Finder::Role(SemanticsRole::RadioButton).and(Finder::Label(label)),
                )
            });
        let [checked_id, unchecked_id] = ["Checked toggle", "Unchecked toggle"].map(|label| {
            find(
                &ui,
                Finder::Role(SemanticsRole::Button).and(Finder::Label(label)),
            )
        });
        let track = style(&ui, ui.tree.parent(selected_id).unwrap()).background;
        assert_eq!(style(&ui, selected_id).corners, Corners::all(5.0));
        let &[caption] = ui.tree.children(disabled) else {
            panic!("expected one segment caption")
        };
        assert!(
            contrast(
                style(&ui, caption).text_color,
                style(&ui, disabled).background
            ) >= 4.5,
            "{palette}"
        );
        let unchecked_rest = style(&ui, unchecked_id);
        hover(&mut ui, unchecked_id);
        let unchecked_hover = style(&ui, unchecked_id);
        hover(&mut ui, other);
        assert_ne!(style(&ui, other).background, track, "{palette}");

        for id in [selected_id, checked_id] {
            let resting = style(&ui, id);
            hover(&mut ui, id);
            let hovered = style(&ui, id);
            let point = press(&mut ui, id);
            let pressed = style(&ui, id);
            assert_ne!(resting.background, hovered.background, "{palette}/{id:?}");
            assert_ne!(hovered.background, pressed.background, "{palette}/{id:?}");
            for state in [resting, hovered, pressed] {
                if id == selected_id {
                    assert_ne!(state.background, track, "{palette}");
                    assert!(contrast(state.border_color, track) >= 3.0, "{palette}");
                } else {
                    assert_ne!(state.background, unchecked_rest.background, "{palette}");
                    assert_ne!(state.background, unchecked_hover.background, "{palette}");
                    assert_ne!(
                        state.border_color, unchecked_hover.border_color,
                        "{palette}"
                    );
                }
            }
            release(&mut ui, point);
        }
    }
}

#[test]
fn checked_toggles_and_segments_keep_a_distinct_indicator_with_keyboard_focus() {
    for palette in PALETTES {
        let mut ui = mount(
            palette,
            r#"state segment: RowKey? = 1u64"#,
            r#"
Toggle(label: "Checked toggle", checked: true)
Toggle(label: "Unchecked toggle", checked: false)
SegmentedControl(
    selected <=> segment,
    activation: "manual",
    items: [
                { id: 1u64, label: "Selected segment" },
                { id: 2u64, label: "Unselected segment" },
            ],
)
"#,
            DataStore::new(),
        );
        let [checked_toggle, unchecked_toggle] =
            ["Checked toggle", "Unchecked toggle"].map(|label| {
                find(
                    &ui,
                    Finder::Role(SemanticsRole::Button).and(Finder::Label(label)),
                )
            });
        let [selected, unselected] = ["Selected segment", "Unselected segment"].map(|label| {
            find(
                &ui,
                Finder::Role(SemanticsRole::RadioButton).and(Finder::Label(label)),
            )
        });
        let focus = token(&ui, "border.focus");
        let hc = palette == "high-contrast";
        key(&mut ui, KeyCode::Tab);
        for (checked, unchecked) in [(checked_toggle, unchecked_toggle), (selected, unselected)] {
            for (node, is_checked) in [(checked, true), (unchecked, false)] {
                assert!(
                    ui.tree
                        .navigate_focus_for_seat(ui.root(), SeatId::PRIMARY, node)
                );
                settle(&mut ui);
                let state = ui.tree.pseudo_state(node);
                assert!(state.contains(PseudoState::FOCUS_VISIBLE));
                assert_eq!(state.contains(PseudoState::CHECKED), is_checked);
                let painted = style(&ui, node);
                let decoration = painted.decoration.unwrap();
                assert_eq!(painted.border_color, focus);
                assert_eq!(decoration.ring_width, if hc { 2.0 } else { 3.0 });
                assert_eq!(decoration.ring_offset, 0.0);
                assert_eq!(
                    decoration.ring_color,
                    focus.modulate_alpha(if hc { 1.0 } else { 0.24 })
                );
                assert_eq!(
                    decoration.shadows.iter().any(|mark| {
                        mark.inset
                            && mark.spread >= 2.0
                            && mark.color.a == 1.0
                            && contrast(mark.color, painted.background) >= 3.0
                    }),
                    is_checked,
                    "{palette}/{node:?}"
                );
            }
        }
        key(&mut ui, KeyCode::Arrow(NavDirection::Left));
        assert_eq!(ui.tree.focused(), Some(selected));
        key(&mut ui, KeyCode::Arrow(NavDirection::Right));
        settle(&mut ui);
        assert_eq!(ui.tree.focused(), Some(unselected));
        assert!(
            ui.tree
                .pseudo_state(selected)
                .contains(PseudoState::CHECKED)
        );
        assert!(
            !ui.tree
                .pseudo_state(unselected)
                .contains(PseudoState::CHECKED)
        );
    }
}

#[test]
fn invalid_destructive_button_adds_a_contrasting_focus_border_inside_the_danger_halo() {
    for palette in PALETTES {
        let mut ui = mount(
            palette,
            "",
            r#"Button(label: "Delete", variant: .DestructiveSolid, aria_invalid: true)"#,
            DataStore::new(),
        );
        let button = find(
            &ui,
            Finder::Role(SemanticsRole::Button).and(Finder::Label("Delete")),
        );
        let resting = style(&ui, button);
        let danger = token(&ui, "status.danger");
        assert_eq!(resting.border_color, danger);
        key(&mut ui, KeyCode::Tab);
        settle(&mut ui);
        assert!(
            ui.tree
                .pseudo_state(button)
                .contains(PseudoState::FOCUS_VISIBLE)
        );
        let focused = style(&ui, button);
        let halo = focused.decoration.unwrap();
        let hc = palette == "high-contrast";
        assert_eq!(focused.background, resting.background);
        assert_eq!(focused.border_color.a, 1.0);
        for adjacent in [resting.border_color, focused.background] {
            let ratio = contrast(focused.border_color, adjacent);
            assert!(ratio >= 3.0, "{palette}: {ratio:.3}:1");
        }
        assert_eq!(halo.ring_width, if hc { 2.0 } else { 3.0 });
        assert_eq!(
            halo.ring_color,
            danger.modulate_alpha(if hc { 1.0 } else { 0.24 })
        );
    }
}

#[test]
fn app_switch_thumb_tracks_its_effective_direction() {
    let mut store = DataStore::new();
    let direction = store.path("reading_direction");
    assert!(store.set(direction, true.into()));
    let mut ui = mount(
        "light",
        r#"
extern rtl: Bool = "reading_direction"
state checked: Bool = true
"#,
        r#"
col(key: "mirrored", direction: rtl ? .rtl : .ltr) {
    Switch(label: "Mirrored", checked <=> checked)
    col(key: "explicit-ltr", direction: .ltr) {
        Switch(label: "Explicit LTR", checked <=> checked)
    }
}
"#,
        store,
    );
    settle(&mut ui);
    let thumb = |parent| {
        ui.tree
            .find_by_key(keyed(&ui, parent), "switch_thumb")
            .unwrap()
    };
    let [inherited, overridden] = [thumb("mirrored"), thumb("explicit-ltr")];
    let travel = |ui: &FretTester, thumb| ui.tree.transform(thumb).unwrap().translate[0];
    let forward = travel(&ui, overridden);
    assert!(forward > 0.0);
    assert_eq!(travel(&ui, inherited), -forward);
    assert!(ui.store.set(direction, false.into()));
    settle(&mut ui);
    assert_eq!(travel(&ui, inherited), forward);
    assert_eq!(travel(&ui, overridden), forward);
}

#[test]
fn value_controls_draw_the_same_focus_edge_and_halo() {
    for palette in PALETTES {
        let mut ui = mount(
            palette,
            r#"
state value: Number = 50
state checked: Bool = false
state selected: RowKey? = 1u64
state choices: List<RowKey> = [1u64]
"#,
            r#"
            ButtonGroup {
                Button(label: "Action", variant: .Outline)
                Button(label: "Neighbor", variant: .Outline)
            }
            Toggle(checked <=> checked)
            Switch(checked <=> checked)
            Checkbox(checked: false, aria_invalid: true)
            CheckboxGroup(items: [{ id: 1u64, label: "Group choice" }], selected <=> choices, aria_invalid: true)
            RadioGroup(items: [{ id: 1u64, label: "Radio choice" }], selected <=> selected, aria_invalid: true)
            SegmentedControl(items: [{ id: 2u64, label: "Segment choice" }])
            Slider(value <=> value)
            "#,
            DataStore::new(),
        );
        let hc = palette == "high-contrast";
        let focus = token(&ui, "border.focus");
        let danger = token(&ui, "status.danger");
        let action = find(
            &ui,
            Finder::Role(SemanticsRole::Button).and(Finder::Label("Action")),
        );
        let neighbor = find(
            &ui,
            Finder::Role(SemanticsRole::Button).and(Finder::Label("Neighbor")),
        );
        let group_choice = find(
            &ui,
            Finder::Role(SemanticsRole::CheckBox).and(Finder::Label("Group choice")),
        );
        key(&mut ui, KeyCode::Tab);
        for (node, edge) in [
            (action, focus),
            (
                find(
                    &ui,
                    Finder::Role(SemanticsRole::Button).and(Finder::Label("Toggle")),
                ),
                focus,
            ),
            (keyed(&ui, "switch"), focus),
            (keyed(&ui, "checkbox"), danger),
            (group_choice, danger),
            (keyed(&ui, "radio_option"), danger),
            (
                find(
                    &ui,
                    Finder::Role(SemanticsRole::RadioButton).and(Finder::Label("Segment choice")),
                ),
                focus,
            ),
            (keyed(&ui, "slider_thumb"), focus),
        ] {
            assert!(
                ui.tree
                    .navigate_focus_for_seat(ui.root(), SeatId::PRIMARY, node)
            );
            settle(&mut ui);
            assert!(
                ui.tree
                    .pseudo_state(node)
                    .contains(PseudoState::FOCUS_VISIBLE)
            );
            let painted = style(&ui, node);
            let decoration = painted.decoration.unwrap();
            assert_eq!(
                painted.border_color,
                edge,
                "{palette}/{:?}: {:?}",
                ui.tree.semantic_node(node).unwrap().label,
                ui.tree.pseudo_state(node)
            );
            assert_eq!(decoration.ring_width, if hc { 2.0 } else { 3.0 });
            assert_eq!(
                decoration.ring_offset,
                if hc && node == action { 1.0 } else { 0.0 }
            );
            assert_eq!(
                decoration.ring_color,
                edge.modulate_alpha(if hc { 1.0 } else { 0.24 })
            );
            assert!(decoration.shadows.is_empty());
            if node == group_choice {
                assert!(
                    contrast(painted.border_color, painted.background) >= 3.0,
                    "{palette}"
                );
                assert!(
                    contrast(painted.text_color, painted.background) >= 4.5,
                    "{palette}"
                );
            }
            if node == action {
                assert!(painted.z_index > style(&ui, neighbor).z_index);
            }
        }
    }
}

#[test]
fn checkbox_and_radio_markers_center_on_the_first_line_and_groups_wrap() {
    for direction in ["ltr", "rtl"] {
        let ui = mount(
            "light",
            "",
            &format!(
                r#"
col(w: 164px, gap: 8px, direction: .{direction}) {{
    Checkbox(checked: true, label: "One line")
    Checkbox(checked: false, label: "A longer option that wraps naturally across lines")
    RadioGroup(items: [
                    {{ id: 1u64, label: "One short radio" }},
                    {{ id: 2u64, label: "Another longer option that wraps across lines" }},
                ], selected: 1u64)
    CheckboxGroup(
        items: [
                    {{ id: 2u64, label: "A grouped checkbox option that wraps across lines" }},
                ],
        selected: [],
        select_all_label: "All grouped choices including the long option",
    )
}}
"#
            ),
            DataStore::new(),
        );
        for (role, labels, marker_key, caption_key) in [
            (
                SemanticsRole::CheckBox,
                [
                    "One line",
                    "A longer option that wraps naturally across lines",
                ],
                "checkbox_mark",
                "checkbox_label",
            ),
            (
                SemanticsRole::RadioButton,
                [
                    "One short radio",
                    "Another longer option that wraps across lines",
                ],
                "radio_dot",
                "radio_caption",
            ),
        ] {
            let [short, long] = labels.map(|label| labelled_part(&ui, caption_key, label));
            let marker = |row| {
                let part = ui.tree.find_by_key(row, marker_key).unwrap();
                let id = if role == SemanticsRole::RadioButton {
                    ui.tree.parent(part).unwrap()
                } else {
                    part
                };
                center(ui.tree.bounds(id).unwrap())[1] - ui.tree.bounds(row).unwrap().y
            };
            let row_center = ui.tree.bounds(short).unwrap().height / 2.0;
            assert!(
                (marker(short) - row_center).abs() <= 1.0,
                "{direction}/{role:?}, marker={}, row={row_center}",
                marker(short)
            );
            assert!(
                (marker(short) - marker(long)).abs() <= 1.0,
                "{direction}/{role:?}"
            );
            assert!(
                ui.tree.bounds(long).unwrap().height > ui.tree.bounds(short).unwrap().height + 12.0
            );
        }
        for label in [
            "A grouped checkbox option that wraps across lines",
            "All grouped choices including the long option",
        ] {
            let row = find(
                &ui,
                Finder::Role(SemanticsRole::CheckBox).and(Finder::Label(label)),
            );
            assert!(
                ui.tree.bounds(row).unwrap().height >= 40.0,
                "{direction}/{label}"
            );
        }
    }
}

#[test]
fn disabled_checkbox_group_items_keep_a_visible_checked_indicator() {
    for palette in PALETTES {
        let ui = mount(
            palette,
            "",
            r#"
CheckboxGroup(selected: [1u64], items: [
                { id: 1u64, label: "Checked", disabled: true },
                { id: 2u64, label: "Unchecked", disabled: true },
            ])
"#,
            DataStore::new(),
        );
        for (label, checked) in [("Checked", true), ("Unchecked", false)] {
            let item = find(
                &ui,
                Finder::Role(SemanticsRole::CheckBox).and(Finder::Label(label)),
            );
            let state = ui.tree.pseudo_state(item);
            assert!(state.contains(PseudoState::DISABLED));
            assert_eq!(state.contains(PseudoState::CHECKED), checked);
            let style = style(&ui, item);
            assert_eq!(
                style.decoration.is_some_and(|decoration| {
                    decoration.shadows.iter().any(|mark| {
                        mark.inset
                            && mark.spread >= 2.0
                            && contrast(mark.color, style.background) >= 3.0
                    })
                }),
                checked,
                "{palette}/{label}"
            );
        }
    }
}

#[test]
fn disabled_toggles_keep_a_contrasting_checked_inset_and_the_same_caption_ink() {
    for palette in PALETTES {
        let ui = mount(
            palette,
            "state selected: RowKey = 1u64",
            r#"
Toggle(label: "Pinned", checked: true, disabled: true)
Toggle(label: "Unpinned", checked: false, disabled: true)
ToggleGroup(selected <=> selected, items: [
                { id: 1u64, label: "Checked item", disabled: true },
                { id: 2u64, label: "Unchecked item", disabled: true },
            ])
"#,
            DataStore::new(),
        );
        for labels in [["Pinned", "Unpinned"], ["Checked item", "Unchecked item"]] {
            let [checked, unchecked] = labels.map(|label| {
                let caption = ui.tree.node_ids().find(|&node| {
                    matches!(ui.tree.text_content(node), Some(fret_core::text::TextContent::Plain(text)) if text == label)
                }).expect("toggle caption");
                let button = ui.tree.parent(caption).unwrap();
                assert_eq!(
                    ui.tree.semantic_node(button).unwrap().role,
                    SemanticsRole::Button
                );
                button
            });
            let captions = [checked, unchecked]
                .map(|node| ui.tree.style(ui.tree.children(node)[0]).unwrap().text_color);
            assert_eq!(captions[0], captions[1], "{palette}: disabled ink");
            assert_ne!(captions[0], token(&ui, "text.primary"));
            for (node, checked) in [(checked, true), (unchecked, false)] {
                let state = ui.tree.pseudo_state(node);
                assert!(state.contains(PseudoState::DISABLED));
                assert_eq!(state.contains(PseudoState::CHECKED), checked);
                let style = style(&ui, node);
                assert_eq!(
                    style.decoration.is_some_and(|decoration| {
                        decoration.shadows.iter().any(|mark| {
                            mark.inset
                                && mark.spread >= 2.0
                                && contrast(mark.color, style.background) >= 3.0
                        })
                    }),
                    checked,
                    "{palette}/{labels:?}"
                );
            }
        }
    }
}

#[test]
fn loading_keeps_button_and_caption_geometry_and_suppresses_activation() {
    let mut store = DataStore::new();
    let pending = store.path("pending");
    assert!(store.set(pending, false.into()));
    let mut ui = mount(
        "light",
        r#"
extern pending: Bool
action save() = "save"
"#,
        r#"
Button(label: "Save these changes", loading: pending, variant: .Outline) {
    on activate => emit save()
    fill prefix {
        frame(w: 12px, h: 12px, bg: #333)
    }
}
"#,
        store,
    );
    let button = find(
        &ui,
        Finder::Role(SemanticsRole::Button).and(Finder::Label("Save these changes")),
    );
    let caption = keyed(&ui, "caption");
    let content = keyed(&ui, "button_content");
    let content_children = ui.tree.children(content).to_vec();
    assert_eq!(content_children.len(), 2);
    assert!(content_children.contains(&caption));
    let initial = (ui.tree.bounds(button), ui.tree.bounds(caption));
    assert!(
        ui.tree
            .navigate_focus_for_seat(ui.root(), SeatId::PRIMARY, button)
    );
    assert!(ui.store.set(pending, true.into()));
    assert!(ui.pump(Duration::from_millis(150)).unwrap().motion_busy);
    assert_eq!((ui.tree.bounds(button), ui.tree.bounds(caption)), initial);
    assert_eq!(ui.tree.focused(), Some(button));
    assert_eq!(ui.tree.state_attr(button, "data-loading"), Some("true"));
    assert_eq!(
        ui.tree
            .semantic_node(button)
            .unwrap()
            .properties
            .unwrap()
            .busy,
        Some(true)
    );
    let spinner = keyed(&ui, "button_spinner");
    assert_eq!(ui.tree.children(button), [content, spinner]);
    assert_eq!(ui.tree.children(content), content_children);
    assert_eq!(style(&ui, content).opacity, 0.0);
    let [rotation] = ui.tree.children(spinner) else {
        panic!("expected one spinner glyph")
    };
    assert_eq!(
        center(ui.tree.bounds(*rotation).unwrap()),
        center(initial.0.unwrap())
    );

    ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
        repeat: false,
    });
    let point = press(&mut ui, button);
    release(&mut ui, point);
    assert!(ui.take_output().actions.is_empty());

    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new([500.0, 630.0]), 1.0, 1.0);
    environment.reduced_motion = Some(true);
    ui.store
        .set_surface_environment(&ui.tree, ui.root(), environment);
    assert!(!ui.pump(Duration::from_millis(150)).unwrap().motion_busy);
    assert!(ui.store.set(pending, false.into()));
    assert!(!ui.pump(Duration::from_millis(150)).unwrap().motion_busy);
    assert_eq!(ui.tree.children(button), [content]);
    assert_eq!(ui.tree.children(content), content_children);
    assert_eq!(style(&ui, content).opacity, 1.0);
    assert_eq!((ui.tree.bounds(button), ui.tree.bounds(caption)), initial);
    ui.click(&Finder::Id(button), true).unwrap();
    assert!(matches!(
        ui.take_output().actions.as_slice(),
        [UiAction::Trigger { .. }]
    ));
}

#[test]
fn keyed_choices_accept_numeric_selection_bindings_and_row_key_events() {
    let ui = mount(
        "light",
        r#"
state radio: RowKey? = 42u64
state segment: RowKey? = 9223372036854775808u64
action choose(RowKey) = "choose"
"#,
        r#"
RadioGroup(items: [{ id: 42u64, label: "Low key" }], selected <=> radio) {
    on change(key) => emit choose(key)
}
SegmentedControl(items: [{ id: 9223372036854775808u64, label: "High key" }], selected <=> segment) {
    on change(key) => emit choose(key)
}
"#,
        DataStore::new(),
    );
    assert_ne!(
        keyed(&ui, "radio_option"),
        find(
            &ui,
            Finder::Role(SemanticsRole::RadioButton).and(Finder::Label("High key"))
        )
    );
}
