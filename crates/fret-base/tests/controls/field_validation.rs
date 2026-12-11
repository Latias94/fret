use fret_base::{
    BaseRuntime, ControlEvent, ControlId, ControlInput, UiSurfaceRuntime, WriteOutcome,
    WriteRejection,
};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, InputResponse, KeyCode, KeyStroke, NodeId,
    PointerButton, PointerId, PseudoState, SeatId, TransactionId, UiAction, UiTree, Utf16Range,
    input::ShortcutPlatform,
    layout::{LayoutPass, ViewportMetrics},
    paint::PaintCache,
    semantics::{HasPopup, SemanticsActions, SemanticsFlags, SemanticsRole},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    frame::{PublishedBatch, SettlementOutcome, SurfaceFrame},
    parse_blueprint,
    patch::MountedBlueprint,
};

const FORM: &str = r#"
@fret(1)
action save() = "save"
extern title: String
extern alternate: String
extern amount: Number
extern other_amount: Number
export component Editor() {
    form &form(key: "form", w: 320px) {
        on submit => emit save()
        col(w: 100%) {
            field &title(key: "title", value <=> title using .enter, valid: true) {
                col {
                    text_input &editor(key: "editor", h: 32px) as export part input
                    text &feedback("", key: "feedback", role: .alert, h: 24px) as export part error
                }
            }
            row &save(key: "save", w: 100%, h: 32px, a11y_label: "Save") as export part trigger
        }
    }
}
"#;

const FIELD_VALUE: &str = "value <=> title using .enter, ";
const EDITOR: &str = r#"text_input &editor(key: "editor", h: 32px) as export part input"#;

struct Harness {
    runtime: BaseRuntime,
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
    text: TextLayoutCache,
}

impl Harness {
    fn new() -> Self {
        Self::with_source(FORM)
    }

    fn with_source(source: &str) -> Self {
        let mut runtime = BaseRuntime::default();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for name in ["title", "alternate"] {
            let path = store.path(name);
            assert!(store.set(path, UiValue::from("Draft")));
        }
        for name in ["amount", "other_amount"] {
            let path = store.path(name);
            assert!(store.set(path, UiValue::F64(24.0)));
        }
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Editor",
                Default::default(),
            )
            .unwrap();
        Self {
            runtime,
            tree,
            store,
            mount,
            text: TextLayoutCache::new(),
        }
    }

    fn node(&self, key: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| {
                crate::fixture::matches_key(&self.tree, &self.store, &self.mount, node, key)
            })
            .unwrap()
    }

    fn field(&self) -> ControlId {
        self.runtime.control(self.node("title")).unwrap()
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([320.0, 240.0])).with_text(&mut self.text, 1.0),
        );
    }

    fn dispatch(&mut self, event: InputEvent) -> InputResponse {
        self.runtime.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        )
    }

    fn submit_actions(&mut self) -> usize {
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>()
            .iter()
            .filter(|action| matches!(action, UiAction::Trigger { .. }))
            .count()
    }

    fn publish(&mut self) -> PublishedBatch {
        UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text: &mut self.text,
                paint_cache: &mut PaintCache::default(),
                draw_list: &mut Default::default(),
            },
            &mut self.runtime,
        )
        .publish([&mut self.mount], |_, _, _, _| {})
        .unwrap()
    }
}

fn duplicate() -> WriteRejection {
    WriteRejection {
        code: "duplicate".into(),
        message: "This title is already taken.".into(),
    }
}

#[test]
fn direct_text_edits_update_dirty_validation_and_field_owned_commit() {
    let source = FORM.replace(
        "key: \"editor\",",
        "key: \"editor\", middle_mouse_paste: true,",
    );
    for source_kind in [ChangeSource::Programmatic, ChangeSource::Mouse] {
        let mut ui = Harness::with_source(&source);
        ui.layout();
        let root = ui.mount.root();
        let field_root = ui.node("title");
        let field = ui.field();
        let editor = ui.node("editor");
        assert!(ui.tree.set_focus_in(root, editor));
        let pending = ui
            .runtime
            .begin_field_validation(&mut ui.tree, field)
            .unwrap();
        assert!(match source_kind {
            ChangeSource::Mouse => {
                assert!(ui.tree.set_text_selection_utf16(editor, [0, 5]));
                ui.tree.paste_primary_selection(root, editor, "Updated")
            }
            _ => ui
                .tree
                .edit_semantic_text_utf16(root, editor, Utf16Range::new(0, 5), "Updated"),
        });
        ui.runtime
            .notify_text_edited(&mut ui.tree, &mut ui.store, root, editor, source_kind);
        assert_eq!(ui.tree.state_attr(field_root, "data-dirty"), Some("true"));
        assert_eq!(ui.tree.state_attr(field_root, "data-validating"), None);
        assert!(
            !ui.runtime
                .resolve_field_validation(&mut ui.tree, pending, Err(duplicate()))
        );
        assert!(ui.store.publish_frame(&mut ui.tree, []).unwrap().into_actions().collect::<Vec<_>>().iter().any(|action| matches!(action,
            UiAction::SetPath { source, source_kind: origin, phase: fret_core::EditPhase::Commit,
                mode: fret_core::EditMode::Absolute(value), .. }
                if *source == field_root && *origin == source_kind && value.as_str() == Some("Updated")
        )));
    }
}

#[test]
fn only_canonical_field_value_replacement_retires_preedit() {
    let mut ui = Harness::new();
    ui.layout();
    let editor = ui.node("editor");
    let field = ui.field();
    let root = ui.node("title");
    assert!(ui.tree.set_focus_in(ui.mount.root(), editor));
    let path = ui.store.path("title");
    for canonical in ["🦀", "界"] {
        assert!(
            ui.tree.set_text_selection_utf16(
                editor,
                [
                    0,
                    ui.tree
                        .text_edit(editor)
                        .unwrap()
                        .draft()
                        .encode_utf16()
                        .count()
                ]
            )
        );
        assert!(
            ui.dispatch(InputEvent::ImePreedit {
                text: "界".into(),
                selection_utf16: None
            })
            .consumed
        );
        let mark = ui.tree.marked_range_utf16(editor);
        assert!(mark.is_some());
        let validation = ui.runtime.begin_field_validation(&mut ui.tree, field);
        assert!(validation.is_some());
        assert_eq!(ui.tree.marked_range_utf16(editor), mark);
        assert!(ui.store.set(path, UiValue::from(canonical)));
        ui.runtime
            .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
            .unwrap();
        assert_eq!(ui.tree.marked_range_utf16(editor), None);
        assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), canonical);
        assert_eq!(ui.tree.state_attr(root, "data-validating"), None);
        assert!(
            !ui.runtime
                .resolve_field_validation(&mut ui.tree, validation.unwrap(), Ok(()))
        );
        assert!(!ui.dispatch(InputEvent::TextCommit("stale".into())).consumed);
        assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), canonical);
    }
}

#[test]
fn primary_enter_submits_multiline_field_after_its_controlled_receipt() {
    let source = FORM
        .replace("text_input &editor", "text_area &editor")
        .replace(
            "key: \"editor\",",
            "key: \"editor\", primary_enter_submit: true,",
        );
    for platform in [ShortcutPlatform::MacOs, ShortcutPlatform::Control] {
        let mut ui = Harness::with_source(&source);
        ui.layout();
        ui.tree.set_shortcut_platform(platform);
        let field = ui.field();
        let editor = ui.node("editor");
        assert!(ui.tree.set_focus_in(ui.mount.root(), editor));
        let enter = |modifiers| InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Enter, modifiers),
            repeat: false,
        };
        assert!(ui.dispatch(enter(Default::default())).consumed);
        assert!(ui.tree.text_edit(editor).unwrap().draft().contains('\n'));
        assert_eq!(ui.submit_actions(), 0);
        assert!(ui.dispatch(enter(platform.primary_modifiers())).consumed);
        let state = ui.runtime.state(field).unwrap();
        let edit = state.edit_key().unwrap();
        let draft = state.draft_value().unwrap().clone();
        assert_eq!(ui.submit_actions(), 0);
        let path = ui.store.path("title");
        assert!(ui.store.set(path, draft.clone()));
        let revision = ui.store.revision(path).unwrap();
        assert!(ui.runtime.acknowledge_write(
            &mut ui.tree,
            &mut ui.store,
            edit,
            WriteOutcome::Accepted {
                canonical: draft,
                revision
            }
        ));
        assert_eq!(ui.submit_actions(), 1);
    }
}

#[test]
fn pasted_field_text_survives_entering_read_only_while_its_commit_is_pending() {
    let source = FORM.replace(
        "key: \"editor\",",
        "key: \"editor\", middle_mouse_paste: true,",
    );
    let mut ui = Harness::with_source(&source);
    ui.layout();
    let surface = ui.mount.root();
    let field = ui.field();
    let editor = ui.node("editor");
    assert!(ui.tree.set_focus_in(surface, editor));
    let validation = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    assert!(ui.tree.set_text_selection_utf16(editor, [5, 5]));
    assert!(ui.tree.paste_primary_selection(surface, editor, " title"));
    ui.runtime.notify_text_edited(
        &mut ui.tree,
        &mut ui.store,
        surface,
        editor,
        ChangeSource::Mouse,
    );
    let control = ui.runtime.state(field).unwrap();
    assert_eq!(control.accepted_value().as_str(), Some("Draft"));
    assert_eq!(
        control.draft_value().and_then(UiValue::as_str),
        Some("Draft title")
    );
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "Draft title");
    assert!(
        ui.tree
            .pseudo_state(editor)
            .contains(PseudoState::READ_ONLY)
    );
    assert!(
        !ui.runtime
            .resolve_field_validation(&mut ui.tree, validation, Ok(()))
    );
}

fn native_text_area_form() -> String {
    FORM.replace(FIELD_VALUE, "").replace(
        EDITOR,
        r#"text_area &editor(key: "editor", primary_enter_submit: true, value <=> title using .blur, h: 32px) as export part input"#,
    )
}

fn local_text_area_form() -> String {
    native_text_area_form()
        .replace("action save()", "action save(String)")
        .replace(
            "export component Editor() {",
            "export component Editor() {\n    state notes: String = \"Draft\"",
        )
        .replace("emit save()", "emit save(notes)")
        .replace("title using .blur", "notes using .blur")
}

fn commit_native_text_area(ui: &mut Harness) {
    ui.layout();
    let editor = ui.node("editor");
    assert!(ui.tree.set_focus_in(ui.mount.root(), editor));
    assert!(
        ui.dispatch(InputEvent::TextCommit(" changed".into()))
            .consumed
    );
    assert!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                KeyCode::Enter,
                ui.tree.shortcut_platform().primary_modifiers()
            ),
            repeat: false,
        })
        .consumed
    );
}

#[test]
fn primary_enter_commits_a_blur_bound_editor_before_form_submit() {
    for rejection in [
        None,
        Some(SettlementOutcome::Rejected),
        Some(SettlementOutcome::Superseded),
        Some(SettlementOutcome::Retired),
    ] {
        let mut ui = Harness::with_source(&native_text_area_form());
        commit_native_text_area(&mut ui);
        let editor = ui.tree.occupant_id(ui.node("editor")).unwrap();
        let actions = ui
            .store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        let [
            UiAction::SetPath {
                source,
                path,
                mode: EditMode::Absolute(value),
                phase: EditPhase::Commit,
                tx,
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected the editor commit to precede Form submit, got {actions:?}");
        };
        assert_eq!(*source, editor.node);
        assert!(!ui.runtime.settle_native_text_commit(
            &mut ui.tree,
            editor,
            TransactionId::allocate(),
            SettlementOutcome::Rejected,
        ));
        assert_eq!(ui.submit_actions(), 0);

        let outcome = rejection.unwrap_or_else(|| {
            assert!(ui.store.set(*path, value.clone()));
            ui.runtime
                .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
                .unwrap();
            SettlementOutcome::Applied {
                revision: ui.store.revision(*path).unwrap(),
            }
        });
        assert!(
            ui.runtime
                .settle_native_text_commit(&mut ui.tree, editor, *tx, outcome)
        );
        assert_eq!(ui.submit_actions(), usize::from(rejection.is_none()));
        assert!(
            !ui.runtime
                .settle_native_text_commit(&mut ui.tree, editor, *tx, outcome)
        );
        assert_eq!(ui.submit_actions(), 0);
    }
}

#[test]
fn native_text_area_local_commit_and_submit_publish_in_the_same_batch() {
    let mut ui = Harness::with_source(&local_text_area_form());
    commit_native_text_area(&mut ui);
    let editor = ui.tree.occupant_id(ui.node("editor")).unwrap();
    let batch = ui.publish();
    assert!(batch.settlements.iter().any(|receipt| {
        receipt.occupant == editor && matches!(receipt.outcome, SettlementOutcome::Applied { .. })
    }));
    let [submit] = batch.actions.as_slice() else {
        panic!(
            "expected the Form submit in the publication, got {:?}",
            batch.actions
        );
    };
    assert!(
        matches!(&submit.action, UiAction::Trigger { payload: Some(value), .. }
        if value.as_str() == Some("Draft changed")),
        "{:?}",
        submit.action
    );
    assert!(ui.publish().actions.is_empty());
}

#[test]
fn retiring_the_local_editor_with_its_commit_cancels_the_dependent_submit() {
    let source = local_text_area_form()
        .replace(
            "text_area &editor(",
            "row as export part input { if notes == \"Draft\" { text_area &editor(",
        )
        .replace("h: 32px) as export part input", "h: 32px) } }");
    let mut ui = Harness::with_source(&source);
    commit_native_text_area(&mut ui);
    let editor = ui.tree.occupant_id(ui.node("editor")).unwrap();
    let batch = ui.publish();
    assert!(!editor.is_live_in(&ui.tree));
    assert!(batch.settlements.iter().any(|receipt| {
        receipt.occupant == editor && receipt.outcome == SettlementOutcome::Retired
    }));
    assert!(batch.actions.is_empty());
    assert!(ui.publish().actions.is_empty());
}

#[test]
fn a_split_flush_keeps_the_local_editor_receipt_for_the_subsequent_submit() {
    let mut ui = Harness::with_source(&local_text_area_form());
    commit_native_text_area(&mut ui);
    ui.runtime
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    let batch = ui.publish();
    let [submit] = batch.actions.as_slice() else {
        panic!("expected the deferred submit, got {:?}", batch.actions);
    };
    assert!(
        matches!(&submit.action, UiAction::Trigger { payload: Some(value), .. }
        if value.as_str() == Some("Draft changed"))
    );
    assert!(ui.publish().actions.is_empty());
}

#[test]
fn native_receipt_for_a_rebound_editor_cannot_submit_the_form() {
    let source = native_text_area_form();
    let mut ui = Harness::with_source(&source);
    commit_native_text_area(&mut ui);
    let editor = ui.tree.occupant_id(ui.node("editor")).unwrap();
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let [UiAction::SetPath { tx, .. }] = actions.as_slice() else {
        panic!("expected one editor commit, got {actions:?}");
    };
    ui.runtime
        .reload(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.mount,
            parse_blueprint(&source.replace("title using .blur", "alternate using .blur")).unwrap(),
        )
        .unwrap();
    assert!(!ui.runtime.settle_native_text_commit(
        &mut ui.tree,
        editor,
        *tx,
        SettlementOutcome::Applied { revision: 1 },
    ));
    assert_eq!(ui.submit_actions(), 0);
}

#[test]
fn generic_feedback_projects_to_native_editors_and_control_focus_parts() {
    let source = FORM
        .replace(FIELD_VALUE, "required: true, described_by: &outer_hint, ")
        .replace(
            EDITOR,
            r#"
text &outer_hint("Outer hint", key: "outer_hint")
text &inner_hint("Inner hint", key: "inner_hint")
row as export part input { @EDITOR@ }
"#,
        );
    let editor = r#"key: "editor", described_by: &inner_hint, w: 100px, h: 32px"#;
    for (content, role) in [
        (format!("text_input({editor})"), SemanticsRole::TextInput),
        (
            format!("text_area({editor})"),
            SemanticsRole::MultilineTextInput,
        ),
        (
            format!(
                "scroll_area {{ scroll_view(focusable: true) as export part viewport {{ text_area({editor}) }} }}"
            ),
            SemanticsRole::MultilineTextInput,
        ),
        (
            format!("switch {{ row({editor}) as export part trigger }}"),
            SemanticsRole::Switch,
        ),
        (
            format!("checkbox {{ row({editor}) as export part trigger }}"),
            SemanticsRole::CheckBox,
        ),
        (
            format!("toggle {{ row({editor}) as export part trigger }}"),
            SemanticsRole::Button,
        ),
        (
            format!(
                "drag_number(default_value: 24) {{ text(\"\", {editor}) as export part input }}"
            ),
            SemanticsRole::SpinButton,
        ),
        (
            format!(
                "slider(default_value: 24) {{ row as export part track {{ row({editor}) as export part thumb }} }}"
            ),
            SemanticsRole::Slider,
        ),
    ] {
        let mut ui = Harness::with_source(&source.replace("@EDITOR@", &content));
        let editor = ui.node("editor");
        let field = ui.field();
        let validation = ui
            .runtime
            .begin_field_validation(&mut ui.tree, field)
            .unwrap();
        assert!(
            ui.runtime
                .resolve_field_validation(&mut ui.tree, validation, Err(duplicate()))
        );
        let semantics = ui.tree.semantic_node(editor).unwrap();
        assert_eq!(semantics.role, role, "{content}");
        assert!(
            semantics.flags.contains(SemanticsFlags::INVALID),
            "{content}"
        );
        assert_eq!(semantics.properties.as_ref().unwrap().required, Some(true));
        assert_eq!(
            semantics.properties.as_ref().unwrap().error_message,
            Some(ui.node("feedback"))
        );
        assert!(
            semantics.described_by_targets().eq([
                ui.node("inner_hint"),
                ui.node("outer_hint"),
                ui.node("feedback")
            ]),
            "{content}"
        );
    }
}

#[test]
fn invalid_roving_field_focuses_checked_or_first_enabled_item() {
    let source = FORM.replace(FIELD_VALUE, "required: true, ").replace(
        EDITOR,
        r#"row as export part input { @GROUP@(default_value: @VALUE@) {
            row(key: "disabled", item_key: "disabled", disabled: true, h: 32px) as export part item
            row(key: "first", item_key: "first", h: 32px) as export part item
            row(key: "checked", item_key: "checked", h: 32px) as export part item
        } }"#,
    );
    for (group, value, owner) in [
        ("radio_group", "null", "first"),
        ("radio_group", "\"checked\"", "checked"),
        ("toggle_group", "[\"checked\"]", "checked"),
    ] {
        let mut ui =
            Harness::with_source(&source.replace("@GROUP@", group).replace("@VALUE@", value));
        ui.layout();
        let field = ui.field();
        let validation = ui
            .runtime
            .begin_field_validation(&mut ui.tree, field)
            .unwrap();
        assert!(
            ui.runtime
                .resolve_field_validation(&mut ui.tree, validation, Err(duplicate()))
        );
        let owner = ui.node(owner);
        assert!(
            ui.tree
                .semantic_flags(owner)
                .contains(SemanticsFlags::INVALID)
        );
        let target = ui.node("save");
        ui.runtime.handle(
            &mut ui.tree,
            &mut ui.store,
            ui.mount.root(),
            ControlInput {
                target,
                seat: SeatId::PRIMARY,
                source: ChangeSource::Programmatic,
                event: ControlEvent::Activate,
            },
        );
        assert_eq!(ui.tree.focused(), Some(owner), "{group} {value}");
        assert_eq!(ui.submit_actions(), 0);
    }
}

#[test]
fn nested_select_fields_combine_feedback_without_losing_the_inner_field() {
    let mut ui = Harness::with_source(
        r##"
@fret(1)
export component Editor() {
    field &outer(key: "title", required: true, described_by: &outer_hint) {
        row as export part input {
            field &inner(key: "inner", described_by: &inner_hint) {
                row as export part input {
                    select(default_value: "selected") {
                        row(key: "editor", described_by: &local_hint) as export part trigger
                        row as export part content {
                            text("Selected", item_key: "selected") as export part option
                        }
                    }
                }
                text &local_hint("Local hint", key: "local_hint")
                text &inner_hint("Inner hint", key: "inner_hint")
            }
        }
        text &outer_hint("Outer hint", key: "outer_hint")
        text("", key: "feedback") as export part error
    }
}
"##,
    );
    let field = ui.field();
    let editor = ui.node("editor");
    let pending = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    assert!(
        ui.runtime
            .resolve_field_validation(&mut ui.tree, pending, Err(duplicate()))
    );
    let semantics = ui.tree.semantic_node(editor).unwrap();
    assert_eq!(semantics.role, SemanticsRole::ComboBox);
    assert_eq!(
        semantics.properties.as_ref().unwrap().valuetext.as_deref(),
        Some("Selected")
    );
    assert_eq!(semantics.properties.as_ref().unwrap().required, Some(true));
    assert_eq!(
        semantics.properties.as_ref().unwrap().error_message,
        Some(ui.node("feedback"))
    );
    assert!(semantics.described_by_targets().eq([
        ui.node("local_hint"),
        ui.node("inner_hint"),
        ui.node("outer_hint"),
        ui.node("feedback")
    ]));
}

#[test]
fn collection_validation_and_form_focus_follow_the_accessible_owner() {
    const SOURCE: &str = r##"
@fret(1)
action save() = "save"
extern title: String
extern alternate: String
extern amount: Number
extern other_amount: Number
export component Editor() {
    form &form(key: "form") {
        on submit => emit save()
        field &title(key: "title", required: true, described_by: &field_hint) {
            text &field_hint("Choose a destination", key: "field_hint")
            row as export part input {
                @COLLECTION@ &collection(key: "collection", default_value: "home") {
                    @OWNER@
                    row &popup(key: "popup") as export part content {
                        @SEARCH@
                        text("Home", item_key: "home", h: 24px) as export part option
                    }
                }
            }
            text &local_hint("Use your main address", key: "local_hint")
            text &feedback("", key: "feedback", h: 24px) as export part error
        }
        row &save(key: "save", a11y_label: "Save", w: 100px, h: 32px) as export part trigger
    }
}
"##;
    let selector = r##"row &owner(key: "owner", a11y_label: "Destination", described_by: &local_hint, w: 160px, h: 32px) as export part trigger"##;
    let inline_editor = r##"text_input &owner(key: "owner", a11y_label: "Destination", described_by: &local_hint, w: 160px, h: 32px) as export part input"##;
    let search = r#"text_input &search(key: "search", w: 160px, h: 32px) as export part input"#;
    for (tag, owner, search) in [
        ("select", selector, ""),
        ("combobox", selector, search),
        ("combobox", inline_editor, ""),
        ("autocomplete", inline_editor, ""),
    ] {
        let mut ui = Harness::with_source(
            &SOURCE
                .replace("@COLLECTION@", tag)
                .replace("@OWNER@", owner)
                .replace("@SEARCH@", search),
        );
        ui.layout();
        let field = ui.field();
        let owner = ui.node("owner");
        let save = ui.node("save");
        let feedback = ui.node("feedback");
        let field_hint = ui.node("field_hint");
        let local_hint = ui.node("local_hint");
        let previous = ui.tree.semantic_node(owner).unwrap();
        assert_eq!(previous.role, SemanticsRole::ComboBox);
        assert_eq!(previous.has_popup, Some(HasPopup::ListBox));
        assert_eq!(previous.properties.as_ref().unwrap().required, Some(true));
        assert!(previous.described_by_targets().eq([local_hint, field_hint]));

        let request = ui
            .runtime
            .begin_field_validation(&mut ui.tree, field)
            .unwrap();
        assert!(
            ui.runtime
                .resolve_field_validation(&mut ui.tree, request, Err(duplicate()))
        );
        let semantics = ui.tree.semantic_node(owner).unwrap();
        assert!(semantics.flags.contains(SemanticsFlags::INVALID));
        assert_eq!(
            semantics.properties.as_ref().unwrap().error_message,
            Some(feedback)
        );
        assert!(
            semantics
                .described_by_targets()
                .eq([local_hint, field_hint, feedback])
        );
        assert_eq!(semantics.role, previous.role);
        assert_eq!(semantics.controls, vec![ui.node("popup")]);
        assert_eq!(semantics.actions, previous.actions);
        assert!(semantics.actions.contains(SemanticsActions::EXPAND));
        if !search.is_empty() {
            let search = ui.tree.semantic_node(ui.node("search")).unwrap();
            assert!(!search.flags.contains(SemanticsFlags::INVALID));
            assert!(search.properties.is_none());
        }

        assert!(
            ui.runtime
                .handle(
                    &mut ui.tree,
                    &mut ui.store,
                    ui.mount.root(),
                    ControlInput {
                        target: save,
                        seat: SeatId::PRIMARY,
                        source: ChangeSource::Programmatic,
                        event: ControlEvent::Activate,
                    },
                )
                .is_none()
        );
        assert_eq!(ui.tree.focused(), Some(owner), "{tag}");
        assert_eq!(ui.submit_actions(), 0);

        let request = ui
            .runtime
            .begin_field_validation(&mut ui.tree, field)
            .unwrap();
        assert!(
            ui.runtime
                .resolve_field_validation(&mut ui.tree, request, Ok(()))
        );
        let semantics = ui.tree.semantic_node(owner).unwrap();
        assert!(!semantics.flags.contains(SemanticsFlags::INVALID));
        assert_eq!(semantics.properties.as_ref().unwrap().error_message, None);
        assert!(
            semantics
                .described_by_targets()
                .eq([local_hint, field_hint])
        );
    }
}

#[test]
fn same_length_secret_edits_invalidate_validation_and_can_restore_the_baseline() {
    let mut ui = Harness::with_source(&FORM.replace(FIELD_VALUE, "").replace(
        "key: \"editor\",",
        "key: \"editor\", value: secret(\"\"), w: 200px,",
    ));
    let editor = ui.mount.named_node("editor").unwrap();
    let secret_path = ui.store.path("secret.title");
    assert!(ui.store.set(secret_path, "abc".into()));
    assert!(
        ui.store
            .set_privacy(secret_path, fret_data::PathPrivacy::Secret)
    );
    assert!(
        ui.tree
            .semantic_flags(editor)
            .contains(SemanticsFlags::SECRET)
    );
    ui.tree
        .set_text_authoritative(editor, ui.store.get(secret_path).unwrap().as_str().unwrap())
        .unwrap();
    ui.layout();
    let root = ui.node("title");
    let field = ui.field();
    assert!(ui.tree.set_focus_in(ui.mount.root(), editor));
    let receipt = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    let dirty_grant = ui
        .mount
        .authorize_secret_field_attr(
            &ui.tree,
            &ui.store,
            (editor, secret_path),
            root,
            "data-dirty",
        )
        .unwrap();
    for (text, dirty) in [("xyz", Some("true")), ("abc", None)] {
        assert!(ui.tree.set_text_selection_utf16(editor, [0, 3]));
        assert!(ui.dispatch(InputEvent::TextCommit(text.into())).consumed);
        assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), text);
        assert_eq!(ui.tree.state_attr(root, "data-dirty"), None);
        assert!(ui.runtime.publish_secret_field_attr(
            &mut ui.tree,
            &ui.store,
            field,
            (editor, secret_path),
            "data-dirty",
            Some(&dirty_grant),
        ));
        assert_eq!(ui.tree.state_attr(root, "data-dirty"), dirty);
        assert_eq!(ui.tree.state_attr(root, "data-validating"), None);
        assert!(
            !ui.runtime
                .resolve_field_validation(&mut ui.tree, receipt, Ok(()))
        );
        let public = format!(
            "{:?}",
            ui.tree.snapshot(fret_core::observe::SnapshotMode::Public)
        );
        assert!(!public.contains("abc") && !public.contains("xyz"));
        assert!(
            ui.store
                .publish_frame(&mut ui.tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
    }
}

#[test]
fn secret_edits_revoke_prior_disclosures_even_when_status_is_unchanged() {
    let mut ui = Harness::with_source(&FORM.replace(FIELD_VALUE, "").replace(
        "key: \"editor\",",
        "key: \"editor\", value: secret(\"\"), w: 200px,",
    ));
    ui.layout();
    let editor = ui.node("editor");
    let root = ui.node("title");
    let field = ui.field();
    assert!(ui.tree.set_focus_in(ui.mount.root(), editor));
    let secret_path = ui.store.path("secret.title");
    assert!(ui.store.set(secret_path, "".into()));
    assert!(
        ui.store
            .set_privacy(secret_path, fret_data::PathPrivacy::Secret)
    );
    let grants = ["data-filled", "data-dirty"].map(|attribute| {
        let grant = ui
            .mount
            .authorize_secret_field_attr(
                &ui.tree,
                &ui.store,
                (editor, secret_path),
                root,
                attribute,
            )
            .unwrap();
        (attribute, grant)
    });

    for text in ["xyz", "def"] {
        let end = ui
            .tree
            .text_edit(editor)
            .unwrap()
            .draft()
            .encode_utf16()
            .count();
        assert!(ui.tree.set_text_selection_utf16(editor, [0, end]));
        assert!(ui.dispatch(InputEvent::TextCommit(text.into())).consumed);
        assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), text);
        for (attribute, grant) in &grants {
            assert_eq!(ui.tree.state_attr(root, attribute), None);
            assert!(ui.runtime.publish_secret_field_attr(
                &mut ui.tree,
                &ui.store,
                field,
                (editor, secret_path),
                attribute,
                Some(grant),
            ));
            assert_eq!(ui.tree.state_attr(root, attribute), Some("true"));
        }
    }
}

#[test]
fn same_value_commit_preserves_pending_validation_and_blocks_form_submit() {
    let mut ui = Harness::new();
    let field = ui.field();
    ui.layout();
    assert!(ui.tree.set_focus_in(ui.mount.root(), ui.node("editor")));
    assert!(
        ui.dispatch(InputEvent::TextCommit(" edited".into()))
            .consumed
    );
    let key = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    let draft = ui
        .runtime
        .state(field)
        .unwrap()
        .draft_value()
        .unwrap()
        .clone();
    ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
        repeat: false,
    });
    let edit = ui.runtime.state(field).unwrap().edit_key().unwrap();
    let path = ui.store.path("title");
    assert!(ui.store.set(path, draft.clone()));
    let revision = ui.store.revision(path).unwrap();
    assert!(ui.runtime.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        edit,
        WriteOutcome::Accepted {
            canonical: draft,
            revision
        }
    ));
    assert_eq!(
        ui.runtime.field_validation_state(field),
        Some(&fret_base::FieldValidationState::Pending(key))
    );
    assert_eq!(
        ui.tree.state_attr(ui.node("form"), "data-validating"),
        Some("true")
    );
    let bounds = ui.tree.visual_bounds(ui.node("save")).unwrap();
    let point = [bounds.x + 1.0, bounds.y + 1.0];
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    ui.dispatch(InputEvent::PointerDown { id, button, point });
    ui.dispatch(InputEvent::PointerUp { id, button, point });
    assert_eq!(ui.submit_actions(), 0);
    assert!(
        ui.runtime
            .resolve_field_validation(&mut ui.tree, key, Err(duplicate()))
    );
    assert_eq!(
        ui.tree.state_attr(ui.node("title"), "data-error-code"),
        Some("duplicate")
    );
}

#[test]
fn nested_editor_rebind_rejects_pending_validation_for_identical_values() {
    let source = FORM.replace(FIELD_VALUE, "").replace(
        EDITOR,
        &format!(r#"row as export part input {{ drag_number &amount(key: "amount", value <=> amount) {{ {EDITOR} }} }}"#),
    );
    let mut ui = Harness::with_source(&source);
    let field = ui.field();
    let editor = ui.node("editor");
    let key = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    ui.runtime
        .reload(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.mount,
            parse_blueprint(&source.replace("<=> amount", "<=> other_amount")).unwrap(),
        )
        .unwrap();
    assert_eq!(ui.node("editor"), editor);
    let nested = ui.runtime.control(ui.node("amount")).unwrap();
    assert_eq!(
        ui.runtime.state(nested).unwrap().accepted_value(),
        &UiValue::F64(24.0)
    );
    assert!(
        !ui.runtime
            .resolve_field_validation(&mut ui.tree, key, Err(duplicate()))
    );
    assert_eq!(
        ui.tree.state_attr(ui.node("title"), "data-validating"),
        None
    );
}

#[test]
fn empty_preedit_preserves_ime_reason_for_field_commit() {
    let mut ui = Harness::new();
    ui.layout();
    assert!(ui.tree.set_focus_in(ui.mount.root(), ui.node("editor")));
    for text in ["ni", ""] {
        assert!(
            ui.dispatch(InputEvent::ImePreedit {
                text: text.into(),
                selection_utf16: None
            })
            .consumed
        );
    }
    assert!(ui.dispatch(InputEvent::TextCommit("你".into())).consumed);
    ui.tree.finish_ime_key_sequence(ui.mount.root());
    ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
        repeat: false,
    });
    assert!(ui.tree.pending_actions().iter().any(|action| matches!(
        action,
        UiAction::SetPath {
            phase: fret_core::EditPhase::Commit,
            reason: fret_core::ChangeReason::ImeCommit,
            ..
        }
    )));
}

#[test]
fn validation_drops_out_of_order_results_after_value_change_rebind_and_unmount() {
    let mut ui = Harness::new();
    let field = ui.field();
    let root = ui.node("title");
    let older = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    let newer = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    assert!(newer.validation_generation > older.validation_generation);
    assert!(
        !ui.runtime
            .resolve_field_validation(&mut ui.tree, older, Err(duplicate()))
    );
    assert_eq!(ui.tree.state_attr(root, "data-validating"), Some("true"));
    assert!(
        ui.runtime
            .resolve_field_validation(&mut ui.tree, newer, Ok(()))
    );
    assert!(
        !ui.runtime
            .resolve_field_validation(&mut ui.tree, newer, Err(duplicate()))
    );
    assert_eq!(ui.tree.state_attr(root, "data-valid"), Some("true"));

    let before_change = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    let path = ui.store.path("title");
    assert!(ui.store.set(path, UiValue::from("Another title")));
    ui.runtime
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert_eq!(ui.tree.state_attr(root, "data-validating"), None);
    assert!(
        !ui.runtime
            .resolve_field_validation(&mut ui.tree, before_change, Err(duplicate()))
    );

    let before_rebind = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    let path = ui.store.path("alternate");
    assert!(ui.store.set(path, UiValue::from("Another title")));
    let rebound = FORM.replace("<=> title", "<=> alternate");
    ui.runtime
        .reload(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.mount,
            parse_blueprint(&rebound).unwrap(),
        )
        .unwrap();
    assert_eq!(ui.field(), field);
    assert_eq!(ui.tree.state_attr(root, "data-validating"), None);
    assert!(
        !ui.runtime
            .resolve_field_validation(&mut ui.tree, before_rebind, Err(duplicate()))
    );

    let before_unmount = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    assert_ne!(
        before_unmount.binding_generation,
        before_rebind.binding_generation
    );
    ui.runtime
        .unmount(&mut ui.tree, &mut ui.store, &mut ui.mount);
    assert!(
        ui.runtime
            .begin_field_validation(&mut ui.tree, field)
            .is_none()
    );
    assert!(
        !ui.runtime
            .resolve_field_validation(&mut ui.tree, before_unmount, Err(duplicate()))
    );
}

#[test]
fn cancelling_a_text_draft_invalidates_its_pending_validation() {
    let mut ui = Harness::new();
    let field = ui.field();
    let root = ui.node("title");
    let input = ui.node("editor");
    ui.layout();
    assert!(ui.tree.set_focus_in(ui.mount.root(), input));
    assert!(
        ui.dispatch(InputEvent::TextCommit(" edited".into()))
            .consumed
    );
    assert!(ui.runtime.state(field).unwrap().draft_value().is_some());
    let pending = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();

    ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
        repeat: false,
    });

    assert!(ui.runtime.state(field).unwrap().draft_value().is_none());
    assert_eq!(ui.tree.state_attr(root, "data-validating"), None);
    assert!(
        !ui.runtime
            .resolve_field_validation(&mut ui.tree, pending, Err(duplicate()))
    );
}

#[test]
fn field_error_appends_to_authored_description_and_preserves_tooltip_edge() {
    let mut ui = Harness::with_source(
        r##"
@fret(1)
extern title: String
export component Editor() {
    field &title(key: "title", value <=> title, valid: true) {
        text &hint("Use an existing name", key: "hint")
        text_input &editor(key: "editor", described_by: &hint) as export part input
        text &feedback("", key: "feedback") as export part error
        text &tooltip("Extra context", key: "tooltip")
    }
}
"##,
    );
    let field = ui.field();
    let editor = ui.node("editor");
    let hint = ui.node("hint");
    let error = ui.node("feedback");
    let tooltip = ui.node("tooltip");
    ui.tree
        .set_control_description_anchor(tooltip, Some(editor));
    let pending = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    assert!(
        ui.runtime
            .resolve_field_validation(&mut ui.tree, pending, Err(duplicate()))
    );
    assert!(
        ui.tree
            .semantic_node(editor)
            .unwrap()
            .described_by_targets()
            .eq([hint, error, tooltip])
    );

    let pending = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    assert!(
        ui.runtime
            .resolve_field_validation(&mut ui.tree, pending, Ok(()))
    );
    assert!(
        ui.tree
            .semantic_node(editor)
            .unwrap()
            .described_by_targets()
            .eq([hint, tooltip])
    );
    ui.tree.set_control_description_anchor(tooltip, None);
    assert!(
        ui.tree
            .semantic_node(editor)
            .unwrap()
            .described_by_targets()
            .eq([hint])
    );
}

#[test]
fn feedback_keeps_submit_in_place_while_pressed() {
    let mut ui = Harness::new();
    let field = ui.field();
    let root = ui.node("title");
    let input = ui.node("editor");
    let feedback = ui.node("feedback");
    let submit = ui.node("save");
    let first = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    assert!(
        ui.runtime
            .resolve_field_validation(&mut ui.tree, first, Ok(()))
    );
    ui.layout();
    let bounds = ui.tree.visual_bounds(submit).unwrap();
    assert!(
        ui.tree
            .semantic_flags(feedback)
            .contains(SemanticsFlags::HIDDEN)
    );

    let point = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    let pending = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    assert_eq!(
        ui.dispatch(InputEvent::PointerDown { id, button, point })
            .target,
        Some(submit)
    );
    ui.dispatch(InputEvent::PointerUp { id, button, point });
    assert_eq!(ui.submit_actions(), 0);

    ui.dispatch(InputEvent::PointerDown { id, button, point });
    assert!(ui.tree.pseudo_state(submit).contains(PseudoState::ACTIVE));
    assert_eq!(ui.tree.state_attr(root, "data-valid"), Some("true"));
    assert!(
        ui.runtime
            .resolve_field_validation(&mut ui.tree, pending, Err(duplicate()))
    );
    ui.layout();
    assert_eq!(ui.tree.visual_bounds(submit).unwrap().y, bounds.y);
    assert!(ui.tree.pseudo_state(submit).contains(PseudoState::ACTIVE));
    assert_eq!(ui.tree.state_attr(root, "data-valid"), Some("false"));
    assert_eq!(
        ui.tree.state_attr(root, "data-error-code"),
        Some("duplicate")
    );
    assert_eq!(
        ui.tree.semantic_node(input).unwrap().described_by,
        Some(feedback)
    );
    assert!(
        !ui.tree
            .semantic_flags(feedback)
            .contains(SemanticsFlags::HIDDEN)
    );
    ui.dispatch(InputEvent::PointerUp { id, button, point });
    assert_eq!(ui.submit_actions(), 0);

    let retry = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    assert!(
        ui.runtime
            .resolve_field_validation(&mut ui.tree, retry, Ok(()))
    );
    ui.layout();
    assert_eq!(ui.tree.visual_bounds(submit).unwrap().y, bounds.y);
    assert!(
        matches!(ui.tree.text_content(feedback), Some(fret_core::text::TextContent::Plain(text)) if text.is_empty())
    );
    assert!(
        ui.tree
            .semantic_flags(feedback)
            .contains(SemanticsFlags::HIDDEN)
    );
    assert_eq!(ui.tree.semantic_node(input).unwrap().described_by, None);
    ui.dispatch(InputEvent::PointerDown { id, button, point });
    ui.dispatch(InputEvent::PointerUp { id, button, point });
    assert_eq!(ui.submit_actions(), 1);
}
