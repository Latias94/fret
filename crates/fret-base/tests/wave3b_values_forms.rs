use fret_base::{
    BaseRuntime, ControlEvent, ControlInput, ControlState, WriteRejection, WriterAuthority,
};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NodeId, PointerButton,
    PointerId, SeatId, UiAction, UiTree, Utf16Range,
    input::{GestureSlop, PointerPhase},
    layout::{LayoutPass, ViewportMetrics},
    text::TextLayoutCache,
};
use fret_data::{DataStore, PathPrivacy, UiValue, parse_blueprint, patch::MountedBlueprint};

struct Harness {
    base: BaseRuntime,
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
    text: TextLayoutCache,
}

impl Harness {
    fn new(source: &str, store: DataStore) -> Self {
        let mut base = BaseRuntime::default();
        let mut tree = UiTree::new();
        let mut store = store;
        let mount = base
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let mut ui = Self {
            base,
            tree,
            store,
            mount,
            text: TextLayoutCache::new(),
        };
        ui.text.register_font_bytes(ttf_noto_sans::REGULAR);
        ui.layout();
        ui
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([320.0, 240.0])).with_text(&mut self.text, 1.0),
        );
        self.base.sync_range_layout(&mut self.tree);
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.mount.root(), key).unwrap()
    }

    fn control(&self, key: &str) -> &ControlState {
        self.base
            .state(self.base.control(self.node(key)).unwrap())
            .unwrap()
    }

    fn center(&self, node: NodeId) -> [f32; 2] {
        let rect = self.tree.visual_bounds(node).unwrap();
        [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
    }

    fn dispatch(&mut self, event: InputEvent) {
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        );
    }

    fn key(&mut self, key: KeyCode) {
        self.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, Default::default()),
            repeat: false,
        });
    }

    fn replace_text(&mut self, editor: NodeId, text: &str) {
        self.select_editor_text(editor);
        if text.is_empty() {
            self.key(KeyCode::Backspace);
        } else {
            self.dispatch(InputEvent::TextCommit(text.into()));
        }
    }

    fn select_editor_text(&mut self, editor: NodeId) {
        self.tree.set_text_editing(editor, true);
        let end = self
            .tree
            .text_edit(editor)
            .unwrap()
            .draft()
            .encode_utf16()
            .count();
        assert!(self.tree.set_text_selection_utf16(editor, [0, end]));
    }
}

const NUMBER: &str = r#"
@fret(1)
template Main {
    drag_number {
        key: "number"
        default-value: 20.0
        precision: 2
        box @part(handle) { key: "handle"; width: 40px; height: 24px; }
        text_input @part(input) { key: "editor"; width: 100px; height: 24px; }
    }
}
"#;

#[test]
fn raw_numeric_drafts_keep_their_spelling_until_commit() {
    let mut ui = Harness::new(NUMBER, DataStore::new());
    let editor = ui.node("editor");
    assert!(ui.tree.set_focus_in(ui.mount.root(), editor));
    for raw in ["-", "0.", "0.0", "-0.", "1e", "1e-"] {
        ui.select_editor_text(editor);
        ui.dispatch(InputEvent::TextCommit(raw.into()));
        assert_eq!(ui.control("number").draft_text(), Some(raw));
        assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), raw);
        assert_eq!(ui.control("number").accepted_value(), &UiValue::F64(20.0));
    }
    ui.key(KeyCode::Enter);
    assert!(ui.control("number").issue().is_some());
    assert_eq!(ui.control("number").draft_text(), Some("1e-"));
    ui.select_editor_text(editor);
    ui.dispatch(InputEvent::TextCommit("1e-1".into()));
    ui.key(KeyCode::Enter);
    assert_eq!(ui.control("number").accepted_value(), &UiValue::F64(0.1));
    assert_eq!(ui.control("number").draft_text(), None);
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "0.10");
}

#[test]
fn log_number_text_replacement_and_typed_commit_validate_the_domain() {
    let source = NUMBER.replace("precision: 2", "log-scale: true; min: 1; max: 100;");
    let mut ui = Harness::new(&source, DataStore::new());
    let editor = ui.node("editor");
    let root = ui.mount.root();
    // This is the text replacement and notification path used by the native bridge.
    for (text, value) in [
        ("-1", -1.0),
        ("0", 0.0),
        ("0.5", 0.5),
        ("101", 101.0),
        ("1e999", f64::INFINITY),
    ] {
        assert!(
            ui.base
                .handle(
                    &mut ui.tree,
                    &mut ui.store,
                    root,
                    ControlInput {
                        target: editor,
                        seat: SeatId::PRIMARY,
                        source: ChangeSource::Programmatic,
                        event: ControlEvent::Commit(UiValue::F64(value)),
                    },
                )
                .is_none()
        );
        let end = ui
            .tree
            .text_edit(editor)
            .unwrap()
            .draft()
            .encode_utf16()
            .count();
        assert!(
            ui.tree
                .edit_semantic_text_utf16(root, editor, Utf16Range::new(0, end), text)
        );
        ui.base.notify_text_edited(
            &mut ui.tree,
            &mut ui.store,
            root,
            editor,
            ChangeSource::Programmatic,
        );
        assert_eq!(
            ui.control("number").accepted_value(),
            &UiValue::F64(20.0),
            "{text}"
        );
    }
    for (text, value) in [("1", 1.0), ("2.5e1", 25.0), ("100", 100.0)] {
        let end = ui
            .tree
            .text_edit(editor)
            .unwrap()
            .draft()
            .encode_utf16()
            .count();
        assert!(
            ui.tree
                .edit_semantic_text_utf16(root, editor, Utf16Range::new(0, end), text)
        );
        ui.base.notify_text_edited(
            &mut ui.tree,
            &mut ui.store,
            root,
            editor,
            ChangeSource::Programmatic,
        );
        assert_eq!(
            ui.control("number").accepted_value(),
            &UiValue::F64(value),
            "{text}"
        );
    }
}

#[test]
fn scrub_uses_the_configured_pointer_slop() {
    let mut ui = Harness::new(NUMBER, DataStore::new());
    ui.tree.set_gesture_slop(GestureSlop {
        mouse: 12.0,
        touch: 18.0,
    });
    for pointer in [PointerId::Mouse, PointerId::Touch(1)] {
        let start = ui.center(ui.node("handle"));
        let slop = ui.tree.gesture_slop(pointer);
        ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(pointer, start));
        ui.dispatch(PointerPhase::Move([slop, 0.0]).at(pointer, [start[0] + slop, start[1]]));
        assert!(ui.control("number").edit_key().is_none());
        ui.dispatch(PointerPhase::Move([1.0, 0.0]).at(pointer, [start[0] + slop + 1.0, start[1]]));
        assert_eq!(
            ui.control("number").displayed_value().as_f64(),
            Some(21.0 + f64::from(slop))
        );
        ui.dispatch(InputEvent::PointerCancel { id: pointer });
        assert_eq!(ui.control("number").displayed_value().as_f64(), Some(20.0));
        assert!(ui.tree.pointer_capture(pointer).is_none());
    }
}

#[test]
fn touch_slider_delivers_live_then_restores_baseline_on_cancel() {
    let source = r#"
        @fret(1)
        extern position: Number
        template Main {
            slider {
                key: "slider"
                value <=> position
                width: 160px
                height: 32px
                box @part(track) { width: 160px; height: 32px;
                    box @part(thumb) { key: "thumb"; width: 20px; height: 20px; }
                }
            }
        }
    "#;
    let mut store = DataStore::new();
    let path = store.path("position");
    assert!(store.set(path, UiValue::F64(40.0)));
    let mut ui = Harness::new(source, store);
    let pointer = PointerId::Touch(1);
    ui.tree.set_gesture_slop(GestureSlop {
        mouse: 12.0,
        touch: 18.0,
    });
    let thumb = ui.node("thumb");
    let start = ui.center(thumb);
    let off_axis = [start[0], start[1] + 25.0];
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(pointer, start));
    ui.dispatch(PointerPhase::Move([0.0, 25.0]).at(pointer, off_axis));
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(pointer, off_axis));
    assert!(ui.control("slider").edit_key().is_none());
    assert!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(pointer, start));
    ui.dispatch(PointerPhase::Move([12.0, 0.0]).at(pointer, [start[0] + 12.0, start[1]]));
    assert!(ui.control("slider").edit_key().is_none());
    let end = [start[0] + 28.0, start[1]];
    ui.dispatch(PointerPhase::Move([16.0, 0.0]).at(pointer, end));
    let tx = ui.control("slider").edit_key().unwrap().tx;
    assert_eq!(ui.tree.pointer_capture(pointer).unwrap().target, thumb);
    assert_eq!(ui.control("slider").displayed_value().as_f64(), Some(60.0));
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.as_slice(), [
        UiAction::SetPath { phase: EditPhase::Begin, tx: begin, mode: EditMode::Absolute(UiValue::F64(40.0)), .. },
        UiAction::SetPath { phase: EditPhase::Live, tx: live, mode: EditMode::Absolute(UiValue::F64(60.0)), .. },
    ] if begin.0 == tx && live == begin),
        "{actions:?}"
    );
    ui.dispatch(InputEvent::PointerCancel { id: pointer });
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(pointer, end));
    assert_eq!(ui.control("slider").displayed_value().as_f64(), Some(40.0));
    assert!(ui.control("slider").edit_key().is_none());
    assert!(ui.tree.pointer_capture(pointer).is_none());
    assert_eq!(ui.store.get(path), Some(&UiValue::F64(40.0)));
    assert!(
        matches!(ui.store.publish_frame(&mut ui.tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(), [
        UiAction::SetPath { phase: EditPhase::Cancel, tx: cancel, .. }
    ] if cancel.0 == tx)
    );
}

const FORM: &str = r#"
@fret(1)
style (.observed-field[data-filled="true"]) { padding-bottom: 24px; }
style (.observed-field[data-dirty="true"]) { padding-top: 24px; }
template Main {
    form {
        key: "form"
        flex-direction: "column"
        fieldset {
            key: "group"
            field {
                key: "field"
                class: "observed-field"
                required: true
                text_input @part(input) { key: "editor"; secret: true; width: 120px; height: 30px; }
                text @part(error) { key: "error"; value: ""; }
            }
        }
        button { key: "sibling"; width: 80px; height: 20px; }
    }
}
"#;

#[test]
fn secret_field_projections_do_not_depend_on_draft_length() {
    let mut ui = Harness::new(FORM, DataStore::new());
    let [field, group, form, editor, error, sibling] =
        ["field", "group", "form", "editor", "error", "sibling"].map(|key| ui.node(key));
    assert!(ui.tree.set_focus_in(ui.mount.root(), editor));
    ui.key(KeyCode::Modifier);
    ui.layout();
    let bounds = ui.tree.visual_bounds(sibling);
    let hit = ui.center(sibling);
    assert_eq!(ui.tree.hit_test(ui.mount.root(), hit), Some(sibling));
    let semantics = [field, editor].map(|node| ui.tree.semantic_node(node));
    for text in [
        "",
        "x",
        "a long password that fills the editor",
        "a\u{301}\u{327}",
        "",
    ] {
        ui.replace_text(editor, text);
        ui.base
            .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
            .unwrap();
        ui.layout();
        assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), text);
        for node in [field, group, form, editor, error] {
            for attr in [
                "data-filled",
                "data-dirty",
                "data-valid",
                "data-invalid",
                "data-validating",
                "data-error",
                "data-error-code",
            ] {
                assert_eq!(ui.tree.state_attr(node, attr), None, "{attr} on {node:?}");
            }
        }
        assert_eq!(ui.tree.visual_bounds(sibling), bounds);
        assert_eq!(ui.tree.hit_test(ui.mount.root(), hit), Some(sibling));
        assert_eq!(
            [field, editor].map(|node| ui.tree.semantic_node(node)),
            semantics
        );
    }
}

#[test]
fn secret_validation_pending_stays_private_and_explicit_results_still_publish() {
    let source = FORM
        .replace("template Main", "action save() = \"save\"\ntemplate Main")
        .replace(
            "key: \"form\"",
            "key: \"form\"\n        on submit => emit save()",
        );
    let mut ui = Harness::new(&source, DataStore::new());
    let [field, group, form, editor, error] =
        ["field", "group", "form", "editor", "error"].map(|key| ui.node(key));
    assert!(ui.tree.set_focus_in(ui.mount.root(), editor));
    ui.replace_text(editor, "private draft");
    let id = ui.base.control(field).unwrap();
    let receipt = ui.base.begin_field_validation(&mut ui.tree, id).unwrap();
    for node in [field, group, form, editor, error] {
        assert_eq!(ui.tree.state_attr(node, "data-validating"), None);
    }
    assert!(
        ui.base
            .handle(
                &mut ui.tree,
                &mut ui.store,
                ui.mount.root(),
                ControlInput {
                    target: form,
                    source: ChangeSource::Programmatic,
                    seat: SeatId::PRIMARY,
                    event: ControlEvent::Activate,
                },
            )
            .is_some()
    );
    assert!(matches!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>()
            .as_slice(),
        [UiAction::Trigger { .. }]
    ));
    assert!(ui.base.resolve_field_validation(
        &mut ui.tree,
        receipt,
        Err(WriteRejection {
            code: "policy".into(),
            message: "Host feedback".into()
        }),
    ));
    assert_eq!(
        ui.tree.state_attr(field, "data-error"),
        Some("Host feedback")
    );
    assert_eq!(ui.tree.state_attr(form, "data-invalid"), Some("true"));
}

#[test]
fn secret_field_grants_are_scoped_to_one_attribute_and_current_occupants() {
    let mut store = DataStore::new();
    let path = store.path("host.password");
    assert!(store.set(path, "abc".into()));
    assert!(store.set_privacy(path, PathPrivacy::Secret));
    let source = FORM.replace("secret: true;", "secret: true; value: \"abc\";");
    let mut ui = Harness::new(&source, store);
    let [field, editor, form] = ["field", "editor", "form"].map(|key| ui.node(key));
    let id = ui.base.control(field).unwrap();
    let grant = |ui: &Harness, name| {
        ui.mount
            .authorize_secret_field_attr(&ui.tree, &ui.store, (editor, path), field, name)
            .unwrap()
    };
    let filled = grant(&ui, "data-filled");
    let dirty = grant(&ui, "data-dirty");
    let publish = |ui: &mut Harness, name, grant| {
        ui.base.publish_secret_field_attr(
            &mut ui.tree,
            &ui.store,
            id,
            (editor, path),
            name,
            Some(grant),
        )
    };
    assert!(ui.tree.set_focus_in(ui.mount.root(), editor));
    let pending = ui.base.begin_field_validation(&mut ui.tree, id).unwrap();
    assert_eq!(
        ui.base.field_validation_state(id),
        Some(&fret_base::FieldValidationState::Pending(pending))
    );
    for node in [field, editor, ui.node("group"), form] {
        assert_eq!(ui.tree.state_attr(node, "data-validating"), None);
    }
    ui.replace_text(editor, "xyz");
    assert_eq!(ui.tree.state_attr(field, "data-validating"), None);
    assert!(
        !ui.base
            .resolve_field_validation(&mut ui.tree, pending, Ok(()))
    );
    assert!(publish(&mut ui, "data-filled", &filled));
    assert!(!publish(&mut ui, "data-dirty", &filled));
    assert_eq!(ui.tree.state_attr(field, "data-filled"), Some("true"));
    assert_eq!(ui.tree.state_attr(field, "data-dirty"), None);
    assert_eq!(ui.tree.state_attr(editor, "data-filled"), None);
    assert_eq!(ui.tree.state_attr(form, "data-filled"), None);
    assert!(publish(&mut ui, "data-dirty", &dirty));
    assert_eq!(ui.tree.state_attr(field, "data-dirty"), Some("true"));

    ui.replace_text(editor, "abc");
    assert!(publish(&mut ui, "data-dirty", &dirty));
    assert_eq!(ui.tree.state_attr(field, "data-dirty"), None);
    let pending = ui.base.begin_field_validation(&mut ui.tree, id).unwrap();
    assert!(ui.base.resolve_field_validation(
        &mut ui.tree,
        pending,
        Err(WriteRejection {
            code: "host-validation".into(),
            message: "Private validation feedback".into(),
        })
    ));
    assert_eq!(
        ui.tree.state_attr(field, "data-error"),
        Some("Private validation feedback")
    );
    assert_eq!(ui.tree.state_attr(form, "data-invalid"), Some("true"));
    assert_eq!(ui.tree.state_attr(field, "data-filled"), None);
    assert_eq!(ui.tree.state_attr(field, "data-dirty"), None);
    assert!(publish(&mut ui, "data-filled", &filled));
    ui.tree.retire_occupant(editor).unwrap();
    assert!(!publish(&mut ui, "data-filled", &filled));
    assert_eq!(ui.tree.state_attr(field, "data-filled"), None);
    let filled = grant(&ui, "data-filled");
    assert!(publish(&mut ui, "data-filled", &filled));
    assert!(ui.store.set_privacy(path, PathPrivacy::Public));
    assert!(!publish(&mut ui, "data-filled", &filled));
    assert_eq!(ui.tree.state_attr(field, "data-filled"), None);
}

#[test]
fn public_field_still_projects_filled_dirty_and_required_feedback() {
    let mut ui = Harness::new(&FORM.replace("secret: true;", ""), DataStore::new());
    let field = ui.node("field");
    let editor = ui.node("editor");
    assert_eq!(ui.tree.state_attr(field, "data-invalid"), None);
    assert!(ui.tree.set_focus_in(ui.mount.root(), editor));
    ui.dispatch(InputEvent::TextCommit("text".into()));
    for node in [field, ui.node("group"), ui.node("form")] {
        assert_eq!(ui.tree.state_attr(node, "data-filled"), Some("true"));
        assert_eq!(ui.tree.state_attr(node, "data-dirty"), Some("true"));
    }
    ui.select_editor_text(editor);
    ui.key(KeyCode::Backspace);
    assert_eq!(
        ui.tree.state_attr(field, "data-error-code"),
        Some("valueMissing")
    );
    ui.dispatch(InputEvent::TextCommit("repaired".into()));
    assert_eq!(ui.tree.state_attr(field, "data-error-code"), None);
}

#[test]
fn field_validation_tracks_the_logical_draft_while_waiting_for_a_receipt() {
    let source = FORM
        .replace(
            "required: true",
            "required: true\n                value <=> title using enter",
        )
        .replace("secret: true;", "");
    let mut store = DataStore::new();
    let title = store.path("title");
    assert!(store.set(title, "Previous".into()));
    let mut ui = Harness::new(&source, store);
    let [field, editor, form] = ["field", "editor", "form"].map(|key| ui.node(key));
    let id = ui.base.control(field).unwrap();
    assert!(ui.tree.set_focus_in(ui.mount.root(), editor));
    ui.replace_text(editor, "Draft");
    let key = ui.base.begin_field_validation(&mut ui.tree, id).unwrap();
    ui.key(KeyCode::Enter);
    assert_eq!(
        ui.control("field").draft_value().unwrap().as_str(),
        Some("Draft")
    );
    ui.base.tick(&mut ui.tree, 1);
    assert_eq!(
        ui.control("field").displayed_value().as_str(),
        Some("Previous")
    );
    assert_eq!(ui.tree.state_attr(editor, "data-validating"), Some("true"));
    assert_eq!(ui.tree.state_attr(form, "data-validating"), Some("true"));
    assert!(ui.base.resolve_field_validation(&mut ui.tree, key, Ok(())));
}

#[test]
fn a_new_wrapped_editor_displaces_old_field_projections() {
    let source = r#"
@fret(1)
state show: Bool = false
template Main {
    field {
        key: "field"
        required: true
        error: "Host feedback"
        error-code: "host"
        box @part(input) {
            if (show) { text_input { key: "first" } }
        }
        box @part(input) {
            text_input { key: "second"; aria-label: "Secondary editor" }
        }
    }
}
"#;
    let mut ui = Harness::new(source, DataStore::new());
    let field = ui.node("field");
    let second = ui.node("second");
    let channel = ui.tree.intern_state_attr_channel("external");
    ui.tree
        .set_state_attr(second, channel, "data-error-code", Some("external"));
    assert_eq!(ui.tree.state_attr(second, "data-invalid"), Some("true"));
    assert_eq!(ui.tree.semantic_node(field).unwrap().controls, [second]);
    let show = ui
        .store
        .find_path(&ui.mount.namespace().qualify("show"))
        .unwrap();
    assert!(ui.store.set(show, true.into()));
    ui.base
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    let first = ui.node("first");
    assert_eq!(ui.tree.semantic_node(field).unwrap().controls, [first]);
    assert_eq!(ui.tree.state_attr(first, "data-error-code"), Some("host"));
    assert_eq!(
        ui.tree.state_attr(second, "data-error-code"),
        Some("external")
    );
    assert_eq!(ui.tree.state_attr(second, "data-invalid"), None);
    let semantics = ui.tree.semantic_node(second).unwrap();
    assert_eq!(semantics.label.as_deref(), Some("Secondary editor"));
    assert!(
        !semantics
            .flags
            .contains(fret_core::semantics::SemanticsFlags::INVALID)
    );
    assert!(
        semantics
            .properties
            .as_ref()
            .and_then(|properties| properties.required)
            .is_none()
    );

    assert!(ui.store.set(show, false.into()));
    ui.base
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert!(ui.tree.kind(first).is_none());
    assert_eq!(ui.tree.semantic_node(field).unwrap().controls, [second]);
    assert_eq!(ui.tree.state_attr(second, "data-invalid"), Some("true"));
}

#[test]
fn host_owned_segmented_value_waits_for_a_receipt() {
    let source = r#"
        @fret(1)
        extern selected: String?
        template Main {
            toggle_group {
                key: "group"
                value <=> selected
                allow-empty: false
                box @part(item) { key: "first"; item-key: "first"; width: 120px; height: 28px; }
                box @part(item) { key: "second"; item-key: "second"; width: 120px; height: 28px; }
            }
        }
    "#;
    let mut store = DataStore::new();
    let path = store.path("selected");
    let _ = store.set(path, UiValue::Null);
    let mut ui = Harness::new(source, store);
    let group = ui.node("group");
    let first = ui.node("first");
    let second = ui.node("second");
    let pointer = PointerId::Mouse;
    let start = ui.center(second);
    let end = [start[0] + 20.0, start[1]];
    assert_eq!(ui.control("group").accepted_value(), &UiValue::Null);
    assert_eq!(ui.tree.state_attr(first, "data-pressed"), Some("false"));
    assert_eq!(
        ui.base
            .resolve_writer_authority(&ui.tree, &ui.store, ui.tree.occupant_id(group).unwrap()),
        WriterAuthority::HostPath(path)
    );

    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(pointer, start));
    ui.dispatch(PointerPhase::Move([20.0, 0.0]).at(pointer, end));
    ui.dispatch(PointerPhase::Move([-20.0, 0.0]).at(pointer, start));
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(pointer, start));
    assert!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );

    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(pointer, start));
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(pointer, start));
    let key = ui.control("group").edit_key().unwrap();
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.as_slice(), [
        UiAction::SetPath { path: begin_path, tx: begin, phase: EditPhase::Begin, mode: EditMode::Absolute(UiValue::Null), .. },
        UiAction::SetPath { path: commit_path, tx: commit, phase: EditPhase::Commit, mode: EditMode::Absolute(UiValue::Str(selection)), .. },
    ] if *begin_path == path && *commit_path == path && begin.0 == key.tx && begin == commit && selection.as_ref() == "second"),
        "{actions:?}"
    );
    assert_eq!(ui.control("group").accepted_value(), &UiValue::Null);
    assert_eq!(ui.store.get(path), Some(&UiValue::Null));
    assert_eq!(ui.tree.state_attr(second, "data-pressed"), Some("false"));

    let canonical = UiValue::from("second");
    assert!(ui.store.set(path, canonical.clone()));
    let revision = ui.store.revision(path).unwrap();
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        key,
        fret_base::WriteOutcome::Accepted {
            canonical,
            revision
        }
    ));
    assert_eq!(ui.tree.state_attr(second, "data-pressed"), Some("true"));
}
