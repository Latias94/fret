use fret_base::{BaseRuntime, ControlEvent, ControlId, ControlInput, WriteOutcome, WriteRejection};
use fret_core::{
    ChangeSource, InputEvent, InputResponse, KeyCode, KeyStroke, NodeId, NodeKind, PointerButton,
    PointerId, PseudoState, SeatId, UiAction, UiTree,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{HasPopup, SemanticsActions, SemanticsFlags, SemanticsRole},
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

const FORM: &str = r#"
@fret(1)

action save() = "save"
template Editor {
    form &form { key: "form";
        on submit => emit save()
        width: 320px
        flex-direction: "column"
        field &title { key: "title";
            value <=> title using enter
            valid: true
            flex-direction: "column"
            text_input &editor @part(input) { key: "editor";
                height: 32px
            }
            text &feedback @part(error) { key: "feedback";
                value: ""
                role: "alert"
                height: 24px
            }
        }
        box &save @part(trigger) { key: "save";
            height: 32px
            aria-label: "Save"
        }
    }
}
"#;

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
            .find(|&node| self.tree.key(node) == Some(key))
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
            .drain_actions(&mut self.tree)
            .iter()
            .filter(|action| matches!(action, UiAction::Trigger { .. }))
            .count()
    }
}

fn duplicate() -> WriteRejection {
    WriteRejection {
        code: "duplicate".into(),
        message: "This title is already taken.".into(),
    }
}

#[test]
fn collection_validation_and_form_focus_follow_the_accessible_owner() {
    const SOURCE: &str = r##"
    @fret(1)
    action save() = "save"
    template Editor {
        form &form { key: "form";
            on submit => emit save()
            flex-direction: "column"
            field &title { key: "title";
                required: true
                described-by: "#field_hint"
                flex-direction: "column"
                text &field_hint { key: "field_hint"; value: "Choose a destination" }
                box @part(input) {
                    @COLLECTION@ &collection { key: "collection";
                        default-value: "home"
                        @OWNER@
                        box &popup @part(content) { key: "popup";
                            @SEARCH@
                            text @part(option) { item-key: "home"; value: "Home"; height: 24px }
                        }
                    }
                }
                text &local_hint { key: "local_hint"; value: "Use your main address" }
                text &feedback @part(error) { key: "feedback"; value: ""; height: 24px }
            }
            box &save @part(trigger) { key: "save"; aria-label: "Save"; width: 100px; height: 32px }
        }
    }
    "##;
    let selector = r##"box &owner @part(trigger) { key: "owner"; aria-label: "Destination"; described-by: "#local_hint"; width: 160px; height: 32px }"##;
    let inline_editor = r##"text_input &owner @part(input) { key: "owner"; aria-label: "Destination"; described-by: "#local_hint"; width: 160px; height: 32px }"##;
    let search = r#"text_input &search @part(input) { key: "search"; width: 160px; height: 32px }"#;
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
    let mut ui = Harness::with_source(&FORM.replace("value <=> title using enter", "").replace(
        "key: \"editor\";",
        "key: \"editor\"; secret: true; value: \"abc\";",
    ));
    ui.layout();
    let editor = ui.node("editor");
    let root = ui.node("title");
    let field = ui.field();
    assert!(ui.tree.set_focus_in(ui.mount.root(), editor));
    let receipt = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    for (text, dirty) in [("xyz", Some("true")), ("abc", None)] {
        assert!(ui.tree.set_text_selection_utf16(editor, [0, 3]));
        assert!(ui.dispatch(InputEvent::TextCommit(text.into())).consumed);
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
        assert!(ui.store.drain_actions(&mut ui.tree).is_empty());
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
    let source = FORM.replace("value <=> title using enter", "").replace(
        "text_input &editor @part(input) { key: \"editor\";\n                height: 32px\n            }",
        "box @part(input) { drag_number &amount { key: \"amount\"; value <=> amount; text_input &editor @part(input) { key: \"editor\"; height: 32px } } }",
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
        template Editor {
            field &title { key: "title";
                value <=> title
                valid: true
                text &hint { key: "hint"; value: "Use an existing name" }
                text_input &editor @part(input) { key: "editor"; described-by: "#hint" }
                text &feedback @part(error) { key: "feedback"; value: "" }
                text &tooltip { key: "tooltip"; value: "Extra context" }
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
    assert!(matches!(ui.tree.kind(feedback), Some(NodeKind::Text(text)) if text.is_empty()));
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
