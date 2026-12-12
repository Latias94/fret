use std::{f32::consts::PI, time::Duration};

use fret_base::{PartId, UiSurfaceRuntime, WriteOutcome, WriteRejection};
use fret_core::{
    EditPhase, InputEvent, KeyCode, KeyStroke, NodeId, PointerButton, PointerId, PseudoState,
    UiAction,
    input::{PointerPhase, ShortcutPlatform},
    layout::ViewportMetrics,
    paint::PaintCache,
    semantics::SemanticsRole,
    text::TextLayoutCache,
};
use fret_data::frame::{SettlementOutcome, SurfaceFrame};
use fret_data::{DataStore, SurfaceEnvironment, UiValue};
use fret_render::{Color, Corners};
use fret_test::{Finder, FretTester};

use super::common::unique;

fn mount(palette: &str, declarations: &str, body: &str, width: f32) -> FretTester {
    mount_with_store(palette, declarations, body, width, DataStore::new())
}

fn mount_with_store(
    palette: &str,
    declarations: &str,
    body: &str,
    width: f32,
    store: DataStore,
) -> FretTester {
    let palette_module = palette.replace('-', "_");
    let source = format!(
        r#"@fret(1)
import "@fret_ui/app"
import {{ {palette_module} }} from "@fret_ui/app/themes/{palette_module}.fret"
{declarations}
export component Fixture() {{
    col(w: {width}px, pad: 8px, gap: 8px, bg: $AppTokens.surface.base)
        @theme(apply: {palette_module}) {{
        {body}
    }}
}}
"#
    );
    let blueprint = crate::package_fixtures::fixture(&source);
    let mut ui = FretTester::mount_with_options(
        blueprint,
        "Fixture",
        (width, 720.0),
        fret_base::CONTROL_TAGS,
        store,
        Default::default(),
    )
    .unwrap();
    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new([width, 720.0]), 1.0, 1.0);
    environment.high_contrast = palette == "high-contrast";
    ui.store
        .set_surface_environment(&ui.tree, ui.root(), environment);
    ui.pump(Duration::ZERO).unwrap();
    ui
}

fn keyed(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn descendants(ui: &FretTester, key: &str) -> Vec<NodeId> {
    Finder::Key(key).find(&ui.snapshot())
}

fn luminance(color: Color) -> f32 {
    0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b
}

fn contrast(a: f32, b: f32) -> f32 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[test]
fn text_area_enter_inserts_a_newline_and_primary_enter_commits_and_submits() {
    for platform in [ShortcutPlatform::MacOs, ShortcutPlatform::Control] {
        let mut ui = mount(
            "light",
            r#"
state notes: String = "Draft"
action save(String) = "save"
"#,
            r#"
            Form {
                on submit => emit save(notes)
                TextArea(value <=> notes, commit: "enter")
            }
            "#,
            240.0,
        );
        ui.tree.set_shortcut_platform(platform);
        let editor = keyed(&ui, "text_area");
        assert!(ui.tree.set_focus_in(ui.root(), editor));
        let enter = |modifiers| InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Enter, modifiers),
            repeat: false,
        };
        assert!(ui.dispatch(enter(Default::default())).consumed);
        ui.pump(Duration::ZERO).unwrap();
        let draft = ui.tree.text_edit(editor).unwrap().draft().to_owned();
        assert_eq!(draft.matches('\n').count(), 1, "{platform:?}");
        let notes = ui
            .mounted()
            .unwrap()
            .write_binding(editor, "value")
            .unwrap()
            .path;
        assert_eq!(ui.store.get(notes).unwrap().as_str(), Some("Draft"));
        assert!(ui.take_output().actions.is_empty());

        assert!(
            ui.dispatch_raw(enter(platform.primary_modifiers()))
                .consumed
        );
        let editor = ui.tree.occupant_id(editor).unwrap();
        let batch = ui
            .with_mount(|tree, store, base, mount| {
                UiSurfaceRuntime::new(
                    SurfaceFrame {
                        tree,
                        store,
                        text: &mut TextLayoutCache::new(),
                        paint_cache: &mut PaintCache::default(),
                        draw_list: &mut Default::default(),
                    },
                    base,
                )
                .publish([mount], |_, _, _, _| {})
            })
            .unwrap()
            .unwrap();
        assert_eq!(ui.store.get(notes).unwrap().as_str(), Some(draft.as_str()));
        assert!(batch.settlements.iter().any(|receipt| {
            receipt.occupant == editor
                && matches!(receipt.outcome, SettlementOutcome::Applied { .. })
        }));
        let actions: Vec<_> = batch.actions.iter().map(|action| &action.action).collect();
        assert!(
            matches!(actions.as_slice(), [
            UiAction::Trigger { action, payload: Some(value), .. }
        ] if ui.store.action_interner().resolve(*action) == Some("save")
            && value.as_str() == Some(draft.as_str())),
            "{platform:?}: {actions:?}"
        );
    }
}

#[test]
fn dark_read_only_editors_preserve_selection_contrast_and_distinct_fill() {
    let ui = mount(
        "dark",
        "",
        r#"
Input(read_only: true, value: "Read only")
Input(value: "Editable")
TextArea(read_only: true, value: "Read only")
TextArea(value: "Editable")
"#,
        240.0,
    );
    for (editor_key, frame_key) in [("input", "input_frame"), ("text_area", "text_area_frame")] {
        let [editor, editable] = descendants(&ui, editor_key).try_into().unwrap();
        let [frame, editable_frame] = descendants(&ui, frame_key).try_into().unwrap();
        assert!(
            ui.tree
                .pseudo_state(editor)
                .contains(PseudoState::READ_ONLY)
        );
        let background = ui.tree.style(frame).unwrap().background;
        assert_ne!(
            background,
            ui.tree.style(editable_frame).unwrap().background
        );
        let ink = ui.tree.style(editor).unwrap().text_color;
        let selection = ui.tree.text_style(editor).unwrap().selection_color.unwrap();
        let selection_bg =
            luminance(selection) * selection.a + luminance(background) * (1.0 - selection.a);
        let ratio = contrast(luminance(ink), selection_bg);
        assert!(ratio >= 4.5, "{editor_key}: {ratio:.3}:1");
        assert_eq!(ink, ui.tree.style(editable).unwrap().text_color);
    }
}

#[test]
fn field_and_text_area_errors_grow_and_allow_copying() {
    let ui = mount(
        "light",
        r#"state message: String = "This value could not be saved. Review your changes and enter another value before trying again.""#,
        r#"
Input(value: "", error: message, test_id: "name-field")
TextArea(value: "", error: message, height: 64, test_id: "notes-field")
"#,
        210.0,
    );
    for field in ["name-field", "notes-field"] {
        let node = unique(
            &ui,
            Finder::Key("field_hint")
                .within(Finder::Key("field_error").within(Finder::TestId(field))),
        );
        assert!(
            ui.tree.bounds(node).unwrap().height > 36.0,
            "{:?}",
            ui.tree.bounds(node)
        );
        assert!(ui.tree.is_text_selectable(node));
        let label = unique(
            &ui,
            Finder::Key("field_label").within(Finder::TestId(field)),
        );
        assert!(!ui.tree.is_text_selectable(label));
    }
}

#[test]
fn visible_descriptions_are_selectable_and_labels_are_not() {
    let ui = mount(
        "light",
        "",
        r#"
Input(value: "", description: "Instructions for the name", test_id: "name-field")
TextArea(value: "", description: "Instructions for the notes", test_id: "notes-field")
"#,
        240.0,
    );
    for field in ["name-field", "notes-field"] {
        let hint = unique(&ui, Finder::Key("field_hint").within(Finder::TestId(field)));
        let label = unique(
            &ui,
            Finder::Key("field_label").within(Finder::TestId(field)),
        );
        assert!(ui.tree.is_text_selectable(hint));
        assert!(!ui.tree.is_text_selectable(label));
    }
}

#[test]
fn text_area_editor_colors_and_stationary_danger_ring_cover_all_palettes() {
    for palette in ["light", "dark", "high-contrast"] {
        let mut ui = mount(
            palette,
            r#"state notes: String = """#,
            r#"TextArea(value <=> notes, placeholder: "Write notes", error: "Review notes", height: 60)"#,
            240.0,
        );
        let editor = keyed(&ui, "text_area");
        let frame = keyed(&ui, "text_area_frame");
        let bounds = ui.tree.bounds(frame).unwrap();
        let before = ui.tree.style(frame).unwrap();
        let text = ui.tree.text_style(editor).unwrap();
        let bg = luminance(before.background);
        let placeholder = luminance(text.placeholder_color.unwrap());
        let selection = text.selection_color.unwrap();
        let selection_bg = luminance(selection) * selection.a + bg * (1.0 - selection.a);
        let ink = ui.tree.style(editor).unwrap().text_color;
        assert_eq!(text.caret_color, Some(ink));
        assert!(contrast(placeholder, bg) >= 4.5, "{palette}");
        assert!(contrast(luminance(ink), selection_bg) >= 4.5, "{palette}");

        ui.click(&Finder::Key("text_area"), true).unwrap();
        ui.dispatch(InputEvent::TextCommit("Line of notes\n".repeat(32).into()));
        ui.pump(Duration::ZERO).unwrap();
        let focused = ui.tree.style(frame).unwrap();
        let halo = focused.decoration.unwrap();
        assert_eq!(ui.tree.bounds(frame).unwrap(), bounds);
        assert_eq!(focused.border_color, before.border_color);
        assert_eq!(
            halo.ring_width,
            if palette == "high-contrast" { 2.0 } else { 3.0 }
        );
        assert_eq!(halo.ring_offset, 0.0);
        assert_eq!(
            halo.ring_color.a,
            if palette == "high-contrast" {
                1.0
            } else {
                0.24
            }
        );
        assert!(halo.shadows.is_empty());
        assert_eq!(halo.ring_color.r, focused.border_color.r);
        assert_eq!(halo.ring_color.g, focused.border_color.g);
        assert_eq!(halo.ring_color.b, focused.border_color.b);
        assert!(ui.tree.style(editor).unwrap().decoration.is_none());
    }
}

#[test]
fn runtime_field_validation_moves_the_danger_style_to_the_frame() {
    for (skin, editor_key, frame_key) in [
        (r#"Input(value: "draft")"#, "input", "input_frame"),
        (
            "PasswordInput(value <=> password)",
            "password_input",
            "password_frame",
        ),
    ] {
        let mut ui = mount(
            "dark",
            r#"state password: Secret<String> = """#,
            skin,
            240.0,
        );
        let editor = keyed(&ui, editor_key);
        let frame = keyed(&ui, frame_key);
        assert!(ui.tree.set_focus_in(ui.root(), editor));
        ui.pump(Duration::ZERO).unwrap();
        let normal = ui.tree.style(frame).unwrap().decoration.unwrap();
        assert_eq!(normal.ring_width, 3.0);
        let field = ui.tree.parent(keyed(&ui, "field_label")).unwrap();
        let id = ui.base.control(field).unwrap();
        let pending = ui.base.begin_field_validation(&mut ui.tree, id).unwrap();
        assert!(ui.base.resolve_field_validation(
            &mut ui.tree,
            pending,
            Err(WriteRejection {
                code: "invalid".into(),
                message: "Review value".into()
            }),
        ));
        ui.pump(Duration::ZERO).unwrap();
        assert!(ui.tree.pseudo_state(editor).contains(PseudoState::INVALID));
        let style = ui.tree.style(frame).unwrap();
        let halo = style.decoration.unwrap();
        assert_ne!(halo.ring_color, normal.ring_color, "{skin}");
        assert_eq!(
            halo.ring_color,
            style.border_color.modulate_alpha(0.24),
            "{skin}"
        );
        assert!(halo.shadows.is_empty());
    }
}

#[test]
fn number_frame_uses_danger_halo_and_disabled_steps_are_muted() {
    let mut ui = mount(
        "dark",
        r#"
state mid: Number? = 5.0
state low: Number? = 0.0
state high: Number? = 100.0
"#,
        r#"
NumberField(value <=> mid)
NumberField(value <=> low)
NumberField(value <=> high)
"#,
        240.0,
    );
    let frame = keyed(&ui, "number_frame");
    let editor = keyed(&ui, "number_input");
    assert!(ui.tree.set_focus_in(ui.root(), editor));
    ui.pump(Duration::ZERO).unwrap();
    let normal = ui.tree.style(frame).unwrap().decoration.unwrap();
    assert_eq!(normal.ring_width, 3.0);
    assert!(normal.shadows.is_empty());

    let field = ui.tree.parent(keyed(&ui, "field_label")).unwrap();
    let id = ui.base.control(field).unwrap();
    let pending = ui.base.begin_field_validation(&mut ui.tree, id).unwrap();
    assert!(ui.base.resolve_field_validation(
        &mut ui.tree,
        pending,
        Err(WriteRejection {
            code: "invalid".into(),
            message: "Review quantity".into()
        }),
    ));
    ui.pump(Duration::ZERO).unwrap();
    let frame_style = ui.tree.style(frame).unwrap();
    let halo = frame_style.decoration.unwrap();
    assert!(halo.shadows.is_empty());
    assert_ne!(halo.ring_color, normal.ring_color);
    assert_eq!(
        halo.ring_color,
        frame_style.border_color.modulate_alpha(0.24)
    );
    assert_eq!(halo.ring_offset, 0.0);

    for (key, boundary_index) in [("number_decrease", 1), ("number_increase", 2)] {
        let steps = descendants(&ui, key);
        let enabled = steps[0];
        let disabled = steps[boundary_index];
        let other_boundary = steps[3 - boundary_index];
        assert!(
            ui.tree
                .pseudo_state(disabled)
                .contains(PseudoState::DISABLED)
        );
        assert!(
            !ui.tree
                .pseudo_state(other_boundary)
                .contains(PseudoState::DISABLED)
        );
        let icon_color = |button| {
            ui.tree
                .style(ui.tree.children(button)[0])
                .unwrap()
                .text_color
        };
        assert_ne!(icon_color(enabled), icon_color(disabled));
        assert_eq!(
            icon_color(disabled),
            ui.tree.style(disabled).unwrap().text_color
        );
    }
}

#[test]
fn number_field_renders_one_selectable_rejection_message() {
    let mut store = DataStore::new();
    let amount = store.path("amount");
    assert!(store.set(amount, 5.0.into()));
    let mut ui = mount_with_store(
        "dark",
        "extern amount: Number?",
        "NumberField(value <=> amount)",
        240.0,
        store,
    );
    ui.click(&Finder::Key("number_increase"), true).unwrap();
    let output = ui.take_output();
    let write = output.actions.iter().find(|action| {
        matches!(action, UiAction::SetPath { path, phase: EditPhase::Commit, .. } if *path == amount)
    }).expect("a numeric step should commit a host write");
    let message = "The quantity is unavailable";
    assert!(ui.acknowledge_base_write(
        write,
        WriteOutcome::Rejected(WriteRejection {
            code: "invalid".into(),
            message: message.into(),
        })
    ));
    ui.pump(Duration::ZERO).unwrap();

    let [error] = ui.tree.children(keyed(&ui, "field_error")) else {
        panic!("expected a single Field error node");
    };
    let messages: Vec<_> = ui
        .tree
        .node_ids()
        .filter(|&node| matches!(ui.tree.text_content(node), Some(fret_core::text::TextContent::Plain(text)) if text == message))
        .collect();
    assert_eq!(messages, [*error]);
    assert!(ui.tree.bounds(*error).unwrap().height > 0.0);
    assert!(ui.tree.is_text_selectable(*error));
}

#[test]
fn search_hover_keeps_the_focus_border_with_a_direct_high_contrast_import() {
    let mut ui = mount("high-contrast", "", r#"SearchInput(query: "")"#, 240.0);
    let environment = SurfaceEnvironment::new(ViewportMetrics::new([240.0, 720.0]), 1.0, 1.0);
    ui.store
        .set_surface_environment(&ui.tree, ui.root(), environment);
    ui.pump(Duration::ZERO).unwrap();
    let editor = keyed(&ui, "search_input");
    let frame = ui.tree.parent(editor).unwrap();
    assert!(ui.tree.set_focus_in(ui.root(), editor));
    ui.pump(Duration::ZERO).unwrap();
    let focused = ui.tree.style(frame).unwrap();
    let ring = focused.decoration.unwrap();
    assert_eq!(ring.ring_width, 2.0);
    assert_eq!(ring.ring_color, focused.border_color);
    assert_eq!(ring.ring_color.a, 1.0);

    ui.hover(&Finder::Key("search_input"), true).unwrap();
    ui.pump(Duration::from_millis(100)).unwrap();
    assert!(
        ui.tree
            .pseudo_state(frame)
            .contains(PseudoState::HOVERED | PseudoState::FOCUS_WITHIN)
    );
    assert_eq!(
        ui.tree.style(frame).unwrap().border_color,
        focused.border_color
    );
}

#[test]
fn input_affixes_and_stepper_labels_are_readable_in_dark_and_embedded_buttons_are_concentric() {
    let ui = mount(
        "dark",
        r#"state password: Secret<String> = """#,
        r#"
InputGroup(prefix_text: "Workspace", suffix_text: "Projects")
Stepper(steps: [{ id: 1u64, label: "Setup" }], current: 1u64, key: "stepper")
SearchInput(query: "Workspace")
PasswordInput(value <=> password, show_submit: true)
Input(read_only: true, value: "Read only")
"#,
        300.0,
    );
    for (label, outer) in [
        (
            "Clear search",
            ui.tree.parent(keyed(&ui, "search_input")).unwrap(),
        ),
        ("Submit", keyed(&ui, "password_frame")),
    ] {
        let button = unique(
            &ui,
            Finder::Label(label).and(Finder::Role(SemanticsRole::Button)),
        );
        assert_eq!(ui.tree.style(button).unwrap().corners, Corners::all(4.0));
        assert_eq!(ui.tree.style(outer).unwrap().corners, Corners::all(8.0));
    }
    for (label, frame) in [
        ("Workspace", "input_group"),
        ("Projects", "input_group"),
        ("Setup", "stepper"),
    ] {
        let frame = keyed(&ui, frame);
        let text = ui.tree.node_ids().find(|&node| {
            matches!(ui.tree.text_content(node), Some(fret_core::text::TextContent::Plain(value)) if value == label)
                && std::iter::successors(ui.tree.parent(node), |&parent| ui.tree.parent(parent))
                    .any(|parent| parent == frame)
        }).unwrap();
        assert!(
            luminance(ui.tree.style(text).unwrap().text_color) > 0.5,
            "{label}"
        );
    }
    let read_only = keyed(&ui, "input");
    assert!(
        ui.tree
            .pseudo_state(read_only)
            .contains(PseudoState::READ_ONLY)
    );
    assert_ne!(
        ui.tree.style(keyed(&ui, "input_frame")).unwrap().background,
        ui.tree
            .style(keyed(&ui, "password_frame"))
            .unwrap()
            .background,
    );
}

#[test]
fn tabs_keep_labels_and_close_geometry_when_the_strip_scrolls() {
    let mut ui = mount(
        "high-contrast",
        r#"action close(RowKey) = "close-tab""#,
        r#"
Tabs(selected: 1u64, items: [{ id: 1u64, label: "First section", closable: true }, { id: 2u64, label: "Second section" }]) {
    on close(key) => emit close(key)
}
"#,
        150.0,
    );
    let strip = keyed(&ui, "tabs_list");
    let [first, second] = descendants(&ui, "tab").try_into().unwrap();
    let [label, _] = descendants(&ui, "tab_label").try_into().unwrap();
    let close = keyed(&ui, "tab_close");
    let first_bounds = ui.tree.bounds(first).unwrap();
    let close_bounds = ui.tree.bounds(close).unwrap();
    assert!(ui.tree.bounds(label).unwrap().width >= 60.0);
    assert!(ui.tree.bounds(second).unwrap().x >= first_bounds.x + first_bounds.width);
    assert_eq!(ui.tree.style(first).unwrap().corners, Corners::all(4.0));
    ui.hover(&Finder::Key("tab_close"), true).unwrap();
    ui.pump(Duration::from_millis(100)).unwrap();
    assert_eq!(ui.tree.bounds(first).unwrap(), first_bounds);
    assert_eq!(ui.tree.bounds(close).unwrap(), close_bounds);
    ui.click(&Finder::Key("tab_close"), true).unwrap();
    assert!(ui.take_output().actions.iter().any(|action| matches!(
        action,
        UiAction::Trigger {
            payload: Some(fret_core::UiValue::U64(1)),
            ..
        }
    )));
    assert!(
        ui.tree.set_scroll_offset(strip, [400.0, 0.0]),
        "strip {:?}, second {:?}",
        ui.tree.bounds(strip),
        ui.tree.bounds(second)
    );
    ui.pump(Duration::ZERO).unwrap();
    let strip_bounds = ui.tree.bounds(strip).unwrap();
    assert!(ui.tree.visual_bounds(second).unwrap().x < strip_bounds.x + strip_bounds.width);
    let indicator = ui
        .base
        .state(ui.base.control(keyed(&ui, "tabs")).unwrap())
        .unwrap()
        .part(PartId("indicator"))
        .unwrap();
    assert!(
        (ui.tree.visual_bounds(indicator).unwrap().x - ui.tree.visual_bounds(first).unwrap().x)
            .abs()
            < 1.0
    );
}

#[test]
fn vertical_tabs_place_the_panel_beside_the_strip() {
    let ui = mount(
        "light",
        "",
        r#"Tabs(
    selected: 1u64,
    orientation: "vertical",
    items: [{ id: 1u64, label: "First", content: "Panel content" }],
)"#,
        320.0,
    );
    let strip = ui.tree.bounds(keyed(&ui, "tabs_list")).unwrap();
    let tabs = ui
        .base
        .state(ui.base.control(keyed(&ui, "tabs")).unwrap())
        .unwrap();
    let panel = ui.tree.bounds(tabs.part(PartId("panel")).unwrap()).unwrap();
    assert!(panel.x >= strip.x + strip.width);
    assert!((panel.y - strip.y).abs() < 1.0);
}

#[test]
fn disclosure_chevrons_rotate_with_the_accepted_open_state() {
    for (body, declaration, path, value, glyph_key) in [
        (
            r#"Accordion::<RowKey>(expanded: opened, items: [{ id: 1u64, label: "Details", content: "Body" }])"#,
            r#"extern opened: RowKey?"#,
            "opened",
            fret_data::UiValue::from(1_u64),
            "accordion_glyph",
        ),
        (
            r#"Collapsible(open: opened) {
    text("Body")
}"#,
            r#"extern opened: Bool"#,
            "opened",
            fret_data::UiValue::from(true),
            "collapsible_mark",
        ),
    ] {
        for reduced_motion in [false, true] {
            let mut store = DataStore::new();
            let opened = store.path(path);
            let closed = if matches!(value, UiValue::Bool(_)) {
                false.into()
            } else {
                UiValue::Null
            };
            let _ = store.set(opened, closed);
            let mut ui = mount_with_store("light", declaration, body, 300.0, store);
            let glyph = keyed(&ui, glyph_key);
            let angle =
                |ui: &FretTester| ui.tree.transform(glyph).map_or(0.0, |value| value.rotation);
            assert_eq!(angle(&ui), 0.0);
            ui.tree.set_reduced_motion(reduced_motion);
            assert!(ui.store.set(opened, value.clone()));
            ui.pump(Duration::ZERO).unwrap();
            ui.pump(Duration::from_millis(80)).unwrap();
            let intermediate = angle(&ui);
            if reduced_motion {
                assert!((intermediate - PI).abs() < 0.01, "{body}: {intermediate}");
            } else {
                assert!(
                    intermediate > 0.0 && intermediate < PI,
                    "{body}: {intermediate}"
                );
            }
            ui.pump(Duration::from_millis(200)).unwrap();
            assert!((angle(&ui) - PI).abs() < 0.01, "{body}");
        }
    }
}

#[test]
fn high_contrast_press_and_hover_differ_from_the_strip_and_card() {
    let mut ui = mount(
        "high-contrast",
        "state details_open: Bool = false",
        r#"
Tabs(selected: 1u64, items: [{ id: 1u64, label: "One" }, { id: 2u64, label: "Two" }])
Card() {
    Accordion::<RowKey>(items: [{ id: 1u64, label: "Details" }])
    Collapsible(open <=> details_open) {
        text("Details")
    }
}
"#,
        350.0,
    );
    let strip = ui.tree.style(keyed(&ui, "tabs_list")).unwrap().background;
    let [selected, unselected] = descendants(&ui, "tab").try_into().unwrap();
    let pointer = |ui: &FretTester, node| {
        let bounds = ui.tree.visual_bounds(node).unwrap();
        [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ]
    };
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, pointer(&ui, unselected)));
    ui.pump(Duration::from_millis(100)).unwrap();
    let hover = ui.tree.style(unselected).unwrap().background;
    assert_ne!(hover, strip);
    assert!(contrast(luminance(Color::WHITE), luminance(hover)) >= 7.0);

    let collapsible = keyed(&ui, "collapsible_toggle");
    let card = keyed(&ui, "card");
    let card_fill = ui.tree.style(card).unwrap().background;
    for (target, container) in [
        (selected, strip),
        (keyed(&ui, "accordion_toggle"), card_fill),
        (collapsible, card_fill),
    ] {
        let point = pointer(&ui, target);
        let button = PointerButton::Primary;
        ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
        ui.pump(Duration::from_millis(100)).unwrap();
        let resting = ui.tree.style(target).unwrap().background;
        ui.dispatch(PointerPhase::Down(button).at(PointerId::Mouse, point));
        ui.pump(Duration::ZERO).unwrap();
        let pressed = ui.tree.style(target).unwrap().background;
        assert_ne!(
            pressed,
            container,
            "{}: {:?}, bounds={:?}, hit={:?}",
            ui.tree.key(target).unwrap(),
            ui.tree.pseudo_state(target),
            ui.tree.visual_bounds(target),
            ui.tree.hit_test(ui.root(), point)
        );
        assert_ne!(
            pressed,
            resting,
            "{}: {:?}",
            ui.tree.key(target).unwrap(),
            ui.tree.pseudo_state(target)
        );
        assert!(contrast(luminance(Color::WHITE), luminance(pressed)) >= 7.0);
        ui.dispatch(PointerPhase::Up(button).at(PointerId::Mouse, point));
        ui.pump(Duration::from_millis(200)).unwrap();
    }
}
