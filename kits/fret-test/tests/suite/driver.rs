#![cfg(all(feature = "surface-audit", feature = "cpu-golden"))]

use std::time::Duration;

use fret_core::{DirtyFlags, KeyCode};
use fret_data::{DataStore, MountId, UiValue, parse_blueprint, patch::MountOptions};
use fret_test::{Dt, FretTester, Role, Selector, SemanticAction, TestError};

const SOURCE: &str = r#"@fret(1)
state count: Int = 0
state roughness: Number = 0.25
export template Test {
    col {
        key: "panel"
        width: 100px
        height: 80px
        bg: #14181c
        button { key: "save"; label: "Save"; width: 80px; height: 20px; bg: #ff0000; on click => set count = count + 1 }
        button { label: "Save"; width: 80px; height: 20px; on click => set count = count + 2 }
        drag_number &rough {
            key: "rough"
            value <=> roughness
            min: 0.0
            max: 1.0
            box @part(handle) { width: 20px; height: 20px }
            text_input @part(input) { aria-label: "Roughness"; width: 60px; height: 20px }
        }
    }
}
"#;

fn tester() -> FretTester {
    FretTester::mount_with_options(
        parse_blueprint(SOURCE).unwrap(),
        "Test",
        (100.0, 80.0),
        fret_base::CONTROL_TAGS,
        DataStore::new(),
        MountOptions {
            namespace: Some(MountId("driver-fixture".into())),
            ..MountOptions::default()
        },
    )
    .unwrap()
}

#[test]
fn snapshot_joins_painted_geometry_and_semantic_tokens() {
    let mut ui = tester();
    let state = ui.get_surface_state().unwrap();
    let saves: Selector = "key:panel >> role:button[Save] >> nth=0".parse().unwrap();
    let save = state.tree.query(&saves).unwrap();
    assert_eq!(
        save.element_token,
        state.tree.query(&saves).unwrap().element_token
    );
    assert_eq!(save.label.as_deref(), Some("Save"));
    assert_eq!(state.capture_id.epoch(), state.epoch);
    let [x, y] = save.center();
    assert_eq!(
        state.frame.image.pixel(x as u32, y as u32),
        Some([255, 0, 0, 255])
    );
    assert!(
        state
            .tree
            .query(&"part:rough::handle".parse().unwrap())
            .is_ok()
    );
    assert!(matches!(
        state.tree.query(&"role:button[Save]".parse().unwrap()),
        Err(TestError::SelectorMatch { matches: 2, .. })
    ));
    for invalid in [
        "",
        "role:missing",
        "role:button[Save",
        "nth=0",
        "key:a >>",
        "part:owner",
    ] {
        assert!(invalid.parse::<Selector>().is_err(), "{invalid}");
    }
    ui.perform(save.element_token, SemanticAction::Invoke)
        .unwrap();
    let save_node = ui.tree.find_by_key(ui.root(), "save").unwrap();
    let count = ui
        .mounted()
        .unwrap()
        .module_local_path(&ui.store, save_node, "count")
        .unwrap();
    assert_eq!(ui.store.get(count), Some(&UiValue::I64(1)));
    assert!(matches!(
        ui.input(state.capture_id).click([x, y]),
        Err(TestError::StaleCapture)
    ));
    assert_eq!(ui.store.get(count), Some(&UiValue::I64(1)));
}

#[test]
fn mutations_new_observations_and_foreign_surfaces_revoke_captures() {
    let mut ui = tester();
    let mut foreign = tester();
    let first = ui.get_surface_state().unwrap();
    let second = ui.get_surface_state().unwrap();
    assert_ne!(first.capture_id, second.capture_id);
    assert!(matches!(
        ui.input(first.capture_id).press_key(KeyCode::Tab),
        Err(TestError::StaleCapture)
    ));
    assert!(matches!(
        foreign.input(second.capture_id).click([4.0, 4.0]),
        Err(TestError::StaleCapture)
    ));
    ui.tree.mark_dirty(ui.root(), DirtyFlags::LAYOUT);
    assert!(matches!(
        ui.input(second.capture_id).click([4.0, 4.0]),
        Err(TestError::StaleCapture)
    ));
    let third = ui.get_surface_state().unwrap();
    ui.input(third.capture_id).click([4.0, 4.0]).unwrap();
    assert!(matches!(
        ui.input(third.capture_id).click([4.0, 4.0]),
        Err(TestError::StaleCapture)
    ));
}

#[test]
fn role_locator_edits_the_control_and_virtual_frames_have_exact_time() {
    let mut ui = tester();
    ui.by_role(Role::SpinButton, "Roughness")
        .set_value(0.75)
        .unwrap();
    let state = ui.get_surface_state().unwrap();
    let spin = state
        .tree
        .query(&Selector::by_role(Role::SpinButton, "Roughness"))
        .unwrap();
    assert_eq!(spin.numeric_value, Some(0.75));
    let before = ui.elapsed();
    let monotonic_before = ui.tree.frame_monotonic_ns();
    ui.step_frames(137, Dt::hz_240()).unwrap();
    let steps = ui.step_frames(463, Dt::hz_240()).unwrap();
    assert_eq!(ui.elapsed() - before, Duration::from_millis(2500));
    assert_eq!(
        ui.tree.frame_monotonic_ns() - monotonic_before,
        2_500_000_000
    );
    assert_eq!(steps.work.layout_passes, 0);
    assert_eq!(steps.work.paint_extractions, 0);
    assert_eq!(steps.work.text_shapes, Some(0));
    fret_test::assert_relayout_count!(steps.work, 0);
    assert!(ui.dump_layout_boxes().contains("[0.0, 0.0, 80.0, 20.0]"));
}

#[test]
fn semantic_and_captured_actions_share_the_committed_surface() {
    use fret_core::semantics::SemanticsFlags;

    let source = r#"@fret(1)
state draft: String = ""
template Main {
    col { width: 240px; height: 220px
        text_input { key: "editor"; value <=> draft; width: 180px; height: 24px }
        collapsible { key: "detail"; default-open: false
            button @part(trigger) { key: "expand"; label: "Details"; width: 90px; height: 24px }
            box @part(content) { height: 24px }
        }
        tabs { default-value: "first"
            row @part(strip) { width: 240px; height: 24px
                box @part(tab) { item-key: "first"; aria-label: "First"; flex-grow: 1 }
                box @part(tab) { item-key: "second"; aria-label: "Second"; flex-grow: 1 }
            }
        }
        scroll_view { key: "scroll"; scroll-axis: "vertical"; width: 180px; height: 64px
            col { height: 200px; flex-shrink: 0
                box { height: 176px; flex-shrink: 0 }
                button { key: "end"; label: "End"; width: 140px; height: 24px }
            }
        }
    }
}
"#;
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Main",
        (240.0, 220.0),
        fret_base::CONTROL_TAGS,
    )
    .unwrap();

    ui.locate("part:detail::trigger").unwrap().expand().unwrap();
    assert!(
        ui.locate("key:expand")
            .unwrap()
            .resolve()
            .unwrap()
            .flags
            .contains(SemanticsFlags::EXPANDED)
    );
    ui.by_role(Role::Tab, "Second").select().unwrap();
    assert!(
        ui.by_role(Role::Tab, "Second")
            .resolve()
            .unwrap()
            .flags
            .contains(SemanticsFlags::SELECTED)
    );
    ui.locate("key:end").unwrap().scroll_into_view().unwrap();
    assert!(
        ui.locate("key:scroll")
            .unwrap()
            .resolve()
            .unwrap()
            .scroll_offset[1]
            > 0.0
    );

    ui.locate("key:editor").unwrap().focus().unwrap();
    let editor: Selector = "key:editor".parse().unwrap();
    let state = ui.get_semantic_state().unwrap();
    assert_eq!(
        state.focused,
        Some(state.query(&editor).unwrap().element_token)
    );
    ui.input(state.capture_id).type_text("draft").unwrap();
    let modifiers = ui.tree.shortcut_platform().primary_modifiers();
    let capture = ui.get_semantic_state().unwrap().capture_id;
    ui.input(capture)
        .hotkey(KeyCode::Character("a".into()), modifiers)
        .unwrap();
    let capture = ui.get_semantic_state().unwrap().capture_id;
    ui.input(capture)
        .ime_compose("とう", None, Some("東"))
        .unwrap();
    let current = ui.get_semantic_state().unwrap();
    assert_eq!(current.query(&editor).unwrap().value.as_deref(), Some("東"));
}

#[test]
fn observations_redact_private_labels_and_reject_changed_store_revisions() {
    use fret_core::semantics::SemanticsFlags;

    let source = r##"@fret(1)
extern name: String
template Main {
    col {
        box { key: "public"; role: "button"; width: 80px; height: 20px; labelled-by: &caption }
        text &caption { key: "hidden"; value: "private-caption" }
        text_input { key: "private-field"; test-id: "private-id"; aria-label: "private-label"; secret: true; value: "private-value" }
        text { value: name }
    }
}
"##;
    let mut store = DataStore::new();
    let path = store.path("name");
    assert!(store.set(path, "Before".into()));
    let mut ui = FretTester::mount_with_store(
        parse_blueprint(source).unwrap(),
        "Main",
        (100.0, 80.0),
        fret_base::CONTROL_TAGS,
        store,
    )
    .unwrap();
    let public = "key:public".parse().unwrap();
    assert_eq!(
        ui.get_semantic_state()
            .unwrap()
            .query(&public)
            .unwrap()
            .label
            .as_deref(),
        Some("private-caption")
    );
    let hidden = ui.tree.find_by_key(ui.root(), "hidden").unwrap();
    let mut semantics = ui
        .tree
        .authored_semantics(hidden)
        .cloned()
        .unwrap_or_default();
    semantics.flags.insert(SemanticsFlags::AGENT_HIDDEN);
    ui.tree
        .node_mut(hidden)
        .unwrap()
        .set_semantics(Some(semantics))
        .unwrap();

    let tree = ui.get_surface_state().unwrap().tree;
    assert_eq!(tree.query(&public).unwrap().label, None);
    let diagnostic = format!("{tree:?}\n{}", ui.dump_layout_boxes());
    for value in [
        "private-caption",
        "private-field",
        "private-id",
        "private-label",
        "private-value",
    ] {
        assert!(!diagnostic.contains(value), "exposed {value}");
    }
    assert!(ui.store.set(path, "After".into()));
    assert!(matches!(
        ui.input(tree.capture_id).click([4.0, 4.0]),
        Err(TestError::StaleCapture)
    ));
}

#[test]
fn junit_formatter_escapes_attribute_values_and_is_opt_in() {
    use fret_test::{JUnitCase, write_junit_if_requested};

    let cases = [JUnitCase {
        name: "hover <menu>",
        duration: Duration::from_millis(8),
        failure: Some("expected \"open\" & focused\nnext line"),
    }];
    let mut output = Vec::new();
    assert!(!write_junit_if_requested(["other"], &mut output, "surface", &cases).unwrap());
    assert!(output.is_empty());
    assert!(write_junit_if_requested(["--junit"], &mut output, "surface", &cases).unwrap());
    let xml = String::from_utf8(output).unwrap();
    assert!(xml.contains("tests=\"1\" failures=\"1\" time=\"0.008000000\""));
    assert!(xml.contains("hover &lt;menu&gt;"));
    assert!(xml.contains("expected &quot;open&quot; &amp; focused&#xA;next line"));
}
