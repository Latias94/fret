use fret_core::{
    ActiveInputDevice, ContextLookup, FocusMode, InputEvent, KeyCode, KeyStroke, SeatId, UiAction,
    input::{ContextSlotValue, ContextTag, CueId, CueSpec, CueTrigger, HapticKind},
    layout::DisplayMode,
    semantics::{SemanticsActions, SemanticsFlags, SemanticsNode, SemanticsRole, SortDirection},
    text::TextEditConfig,
};
use fret_data::{
    DataStore, PathPrivacy, UiValue,
    runtime::{BundleMountOptions, FretBundle},
};
use fret_render::Color;

use super::super::Fixture;

#[test]
fn skin_theme_and_conditions_refresh_existing_parts() {
    let bundle = FretBundle::compile_single_module(
        r##"@fret(1)
extern readonly active: Bool = "active"
tokens Palette { surface: Color = #000000 }
theme accent for Palette { surface = #ff0000 }
skin Surface {
    opacity: 0.5
    w: 19px
}
export component Main() {
    col @theme(apply: active ? accent : Palette) {
        frame &face(h: 20px, bg: $Palette.surface, skin: Surface) as part surface {
            when (active) { w: 31px }
        }
        if active { text &caption("Active") }
    }
}
"##,
    )
    .unwrap();
    let mut store = DataStore::new();
    let active = store.path("active");
    assert!(store.set(active, false.into()));
    let mut scene = Fixture::mount(
        &bundle,
        store,
        BundleMountOptions {
            extern_paths: &[active],
            ..Default::default()
        },
    );
    let face = scene.node("face");
    let caption = scene.node("caption");
    assert_eq!(scene.mount.part(face), Some("surface"));
    assert_eq!(scene.tree.style(face).unwrap().background, Color::BLACK);
    assert_eq!(scene.tree.style(face).unwrap().opacity, 0.5);
    assert_eq!(
        scene.tree.style(caption).unwrap().display_mode,
        DisplayMode::None
    );
    scene.layout();
    assert_eq!(scene.tree.bounds(face).unwrap().width, 19.0);

    scene.set("active", true);
    scene.layout();
    assert_eq!(scene.node("face"), face);
    assert_eq!(scene.node("caption"), caption);
    assert_eq!(scene.tree.bounds(face).unwrap().width, 31.0);
    assert_eq!(
        scene.tree.style(face).unwrap().background,
        Color::from_srgb8(255, 0, 0, 255)
    );
    assert_eq!(
        scene.tree.style(caption).unwrap().display_mode,
        DisplayMode::Auto
    );
    assert_eq!(scene.tree.text_content(caption).unwrap().as_str(), "Active");
}

#[test]
fn secret_text_redacts_semantics_but_keeps_public_relations() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly pin: Secret<String> = "pin"
export component Main() {
    col {
        text &caption("PIN")
        text &hint("Enter the assigned PIN")
        text &private(pin, w: 96px, h: 22px)
    }
}
"#,
    )
    .unwrap();
    let mut store = DataStore::new();
    let pin = store.path("pin");
    assert!(store.set(pin, UiValue::from("1234")));
    assert!(store.set_privacy(pin, PathPrivacy::Secret));
    let mut scene = Fixture::mount(
        &bundle,
        store,
        BundleMountOptions {
            extern_paths: &[pin],
            ..Default::default()
        },
    );
    let private = scene.node("private");
    let caption = scene.node("caption");
    let hint = scene.node("hint");
    let mut semantics = scene.tree.semantic_node(private).unwrap();
    assert!(semantics.flags.contains(SemanticsFlags::SECRET));
    semantics.label = Some("Private identifier".into());
    semantics.value = Some("1234".into());
    semantics.labelled_by = Some(caption);
    semantics.described_by = Some(hint);
    semantics
        .actions
        .insert(SemanticsActions::EDIT_TEXT | SemanticsActions::SET_VALUE);
    let properties = semantics.properties_mut();
    properties.required = Some(true);
    properties.error_message = Some(hint);
    properties.valuetext = Some("1234".into());
    properties.busy = Some(true);
    properties.sort_direction = Some(SortDirection::Descending);
    scene
        .tree
        .node_mut(private)
        .unwrap()
        .set_semantics(Some(semantics))
        .unwrap();
    let projected = scene.tree.semantic_node(private).unwrap();
    assert!(projected.flags.contains(SemanticsFlags::SECRET));
    assert!(projected.label.is_none());
    assert!(projected.value.is_none());
    assert!(
        !projected
            .actions
            .intersects(SemanticsActions::EDIT_TEXT | SemanticsActions::SET_VALUE)
    );
    assert_eq!(
        (projected.labelled_by, projected.described_by),
        (Some(caption), Some(hint))
    );
    let properties = projected.properties.unwrap();
    assert_eq!(
        (properties.required, properties.error_message),
        (Some(true), Some(hint))
    );
    assert_eq!(
        (
            properties.valuetext.as_deref(),
            properties.busy,
            properties.sort_direction
        ),
        (None, None, None)
    );
    scene.layout();
    let bounds = scene.tree.bounds(private).unwrap();
    assert_eq!(scene.tree.text_content(private).unwrap().as_str(), "••••");

    scene.set("pin", "Longer secret with different glyphs");
    scene.layout();
    assert_eq!(scene.tree.bounds(private), Some(bounds));
    assert_eq!(scene.tree.text_content(private).unwrap().as_str(), "••••");
    assert!(scene.store.public_value(pin).is_none());
    assert!(scene.mount.node_write_binding(private, "value").is_none());
}

#[test]
fn semantic_eligibility_changes_on_the_same_retained_node() {
    let mut scene = Fixture::new(
        r#"@fret(1)
export component Main() { frame &entry(w: 40px, h: 20px) }
"#,
    );
    let entry = scene.node("entry");
    let root = scene.root();
    scene
        .tree
        .node_mut(entry)
        .unwrap()
        .edit_style(|style| style.focus_mode = FocusMode::All)
        .unwrap();
    scene
        .tree
        .node_mut(entry)
        .unwrap()
        .set_semantics(Some(SemanticsNode::new(SemanticsRole::Status).with(
            |semantics| {
                semantics.label = Some("Name".into());
                semantics.test_id = Some("entry".into());
            },
        )))
        .unwrap();
    assert!(scene.tree.set_aria_hidden(entry, true));
    assert!(
        scene
            .tree
            .semantic_flags(entry)
            .contains(SemanticsFlags::HIDDEN)
    );
    assert!(!scene.tree.eligibility(entry).is_a11y_projected());
    assert!(!scene.tree.set_focus_in(root, entry));

    assert!(scene.tree.set_aria_hidden(entry, false));
    assert!(scene.tree.eligibility(entry).is_a11y_projected());
    assert!(scene.tree.set_focus_in(root, entry));
    let semantics = scene.tree.semantic_node(entry).unwrap();
    assert_eq!(
        (
            semantics.role,
            semantics.label.as_deref(),
            semantics.test_id.as_deref()
        ),
        (SemanticsRole::Status, Some("Name"), Some("entry"))
    );
}

#[test]
fn authored_enter_policy_commits_a_real_text_draft_to_the_host() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern draft: String = "editor.draft"
export component Main() { text &editor(value <=> draft using .enter, w: 100px, h: 22px) }
"#,
    )
    .unwrap();
    let mut store = DataStore::new();
    let path = store.path("editor.draft");
    assert!(store.set(path, UiValue::from("First")));
    let mut scene = Fixture::mount(
        &bundle,
        store,
        BundleMountOptions {
            extern_paths: &[path],
            ..Default::default()
        },
    );
    let editor = scene.node("editor");
    let root = scene.root();
    assert_eq!(
        scene
            .mount
            .node_write_binding(editor, "value")
            .unwrap()
            .path,
        path
    );
    scene
        .tree
        .set_text_input(editor, Some(TextEditConfig::default()));
    scene
        .tree
        .node_mut(editor)
        .unwrap()
        .edit_style(|style| style.focus_mode = FocusMode::All)
        .unwrap();
    assert!(scene.tree.set_focus_in(root, editor));
    assert!(scene.dispatch(InputEvent::TextCommit("!".into())).consumed);
    let draft = scene.tree.text_edit(editor).unwrap().draft().to_owned();
    assert_ne!(draft, "First");
    assert!(draft.contains('!'));
    assert!(scene.tree.pending_actions().is_empty());
    assert!(
        scene
            .dispatch(InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
                repeat: false,
            })
            .consumed
    );
    assert!(scene.tree.pending_actions().iter().any(|action| matches!(action,
        UiAction::SetPath { source, path: target, mode: fret_core::EditMode::Absolute(value), phase: fret_core::EditPhase::Commit, .. }
        if *source == editor && *target == path && value.as_str() == Some(&draft))));
    scene.set("editor.draft", draft.as_str());
    assert_eq!(scene.tree.text_content(editor).unwrap().as_str(), draft);
}

#[test]
fn action_payload_and_cue_reach_separate_runtime_queues() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
action save(value: String) = "editor.save"
export component Main() {
    frame &save(w: 40px, h: 20px, hit: .opaque)
}
"#,
    )
    .unwrap();
    let mut scene = Fixture::mount(
        &bundle,
        DataStore::new(),
        BundleMountOptions {
            actions: &["editor.save"],
            ..Default::default()
        },
    );
    let save = scene.node("save");
    let root = scene.root();
    let action = scene.mount.action(0).unwrap();
    scene.tree.set_click_action(save, Some(action));
    scene
        .tree
        .set_event_argument(save, Some(UiValue::from("ready")));
    scene
        .tree
        .node_mut(save)
        .unwrap()
        .edit_style(|style| style.focus_mode = FocusMode::All)
        .unwrap();
    scene
        .tree
        .set_key_context(save, Some(ContextTag("Editor".into())));
    scene.tree.set_command_context_slot(
        save,
        "document",
        Some(ContextSlotValue::Value(UiValue::I64(42))),
    );
    scene.tree.set_cue_capacity(8);
    scene.tree.set_cue(
        save,
        CueTrigger::Click,
        Some(CueSpec {
            cue: CueId("confirm".into()),
            haptic: HapticKind::Light,
            param: Some(0.5),
        }),
    );
    assert!(scene.tree.set_focus_in(root, save));
    let context = scene
        .tree
        .capture_command_context(root, SeatId::PRIMARY, None)
        .unwrap();
    assert_eq!(context.tags(), [ContextTag("Editor".into())]);
    assert_eq!(
        context.slot("document"),
        ContextLookup::Found(&UiValue::I64(42))
    );
    assert!(
        scene
            .dispatch(InputEvent::Confirm {
                seat: SeatId::PRIMARY,
                device: ActiveInputDevice::Gamepad
            })
            .consumed
    );
    let frame = scene.store.publish_frame(&mut scene.tree, []).unwrap();
    let [published] = frame.actions.as_slice() else {
        panic!("expected one published action, got {:?}", frame.actions)
    };
    assert!(
        matches!(&published.action, UiAction::Trigger { source, action, payload: Some(payload), .. }
        if *source == save && scene.store.action_interner().resolve(*action) == Some("editor.save") && payload.as_str() == Some("ready"))
    );
    let cues: Vec<_> = scene.tree.drain_cues().collect();
    let [cue] = cues.as_slice() else {
        panic!("expected one click cue, got {cues:?}")
    };
    assert_eq!(
        (
            cue.source,
            cue.trigger,
            cue.cue.0.as_str(),
            cue.haptic,
            cue.param
        ),
        (
            save,
            CueTrigger::Click,
            "confirm",
            HapticKind::Light,
            Some(0.5)
        )
    );
}

#[test]
fn animation_delay_uses_host_ticks_and_survives_flush() {
    let mut scene = Fixture::new(
        r#"@fret(1)
keyframes fade {
    from { opacity: 0.0 }
    to { opacity: 1.0 }
}
export component Main() {
    row {
        frame &immediate(size: 18px) @animation(frames: fade, track: "fade", duration: 1000ms, curve: .linear, phase: .enter)
        frame &delayed(size: 18px) @animation(frames: fade, track: "fade", duration: 1000ms, delay: 500ms, curve: .linear, phase: .enter)
    }
}
"#,
    );
    let opacity = |scene: &Fixture, name| scene.tree.style(scene.node(name)).unwrap().opacity;
    assert_eq!(opacity(&scene, "delayed"), 0.0);
    assert!(scene.tree.tick_animations(0.5));
    assert_eq!(
        (opacity(&scene, "immediate"), opacity(&scene, "delayed")),
        (0.5, 0.0)
    );
    scene
        .mount
        .flush(&mut scene.tree, &mut scene.store)
        .unwrap();
    assert!(scene.tree.tick_animations(0.25));
    assert_eq!(
        (opacity(&scene, "immediate"), opacity(&scene, "delayed")),
        (0.75, 0.25)
    );
}
