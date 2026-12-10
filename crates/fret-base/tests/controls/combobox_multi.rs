use crate::fixture::find_by_key;

use fret_base::{
    BaseRuntime, ControlId, DismissReason, EditKey, WriteIssue, WriteOutcome, WriteRejection,
};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NodeId, PseudoState, SeatId,
    UiAction, UiTree,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{SemanticsActions, SemanticsFlags, SemanticsRole},
};
use fret_data::{DataStore, PathId, UiValue, patch::MountedBlueprint};

const INLINE: &str = r#"@fret(1)
export component Main() {
    col(gap: 120px) {
        combobox(key: "combo", w: 240px, multiple: true@ARGS@) {
            row {
                col(item_key: "existing") as export part chip {
                    row {
                        row(key: "remove", w: 24px, h: 24px, a11y_label: "Remove Existing") as export part chip_remove
                    }
                }
                text_input(key: "search", w: 160px, h: 24px) as export part input
            }
            col(key: "options") as export part content {
                text("Existing", hit: .opaque, selectable: false, key: "existing", item_key: "existing", w: 160px, h: 24px) as export part option
                text("Birch", hit: .opaque, selectable: false, key: "birch", item_key: 42, w: 160px, h: 24px) as export part option
            }
        }
        button(key: "outside", w: 24px, h: 24px)
    }
}
"#;

const POPUP_EDITOR: &str = r#"@fret(1)
export component Main() {
    row {
        combobox(key: "combo", w: 240px, multiple: true@ARGS@) {
            col {
                row {
                    button(key: "trigger", w: 180px, h: 24px) as export part trigger
                    button(key: "remove", item_key: "existing", w: 24px, h: 24px, a11y_label: "Remove Existing") as export part chip_remove
                }
                col(key: "options") as export part content {
                    row { text_input(key: "search", w: 160px, h: 24px) as export part input }
                    col as export part group {
                        row(key: "existing", item_key: "existing", w: 160px, h: 24px, a11y_label: "Existing") as export part option
                        row(key: "birch", item_key: 42, w: 160px, h: 24px, a11y_label: "Birch") as export part option
                    }
                }
            }
        }
        button(key: "outside", w: 24px, h: 24px)
    }
}
"#;

struct Fixture {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
    control: ControlId,
}

impl Fixture {
    fn new(source: &str) -> Self {
        Self::mount(source, DataStore::new())
    }

    fn mount(source: &str, store: DataStore) -> Self {
        let (runtime, tree, store, mount) = crate::common::mount(source, "Main", store);
        let root = find_by_key(&tree, &store, &mount, mount.root(), "combo").unwrap();
        let control = runtime.control(root).unwrap();
        let mut fixture = Self {
            tree,
            store,
            runtime,
            mount,
            control,
        };
        fixture.layout();
        fixture
    }

    fn local(skin: &str, value: &str, properties: &str) -> Self {
        Self::new(&collection_source(skin, value, properties))
    }

    fn host(skin: &str, keys: &[UiValue], properties: &str) -> (Self, PathId) {
        let mut store = DataStore::new();
        let path = store.path("selected");
        assert!(store.set(path, UiValue::List(keys.into())));
        let source = collection_source(skin, "value <=> selected", properties)
            .replace("item_key: 42", "item_key: \"42\"")
            .replacen(
                "@fret(1)",
                "@fret(1)\nextern selected: List<String> = \"selected\"",
                1,
            );
        (Self::mount(&source, store), path)
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([400.0, 300.0])));
    }

    fn flush(&mut self) {
        self.runtime
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
    }

    fn node(&self, key: &str) -> NodeId {
        find_by_key(&self.tree, &self.store, &self.mount, self.mount.root(), key).unwrap()
    }

    fn event(&mut self, event: InputEvent) {
        self.runtime.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        );
    }

    fn key(&mut self, key: KeyCode) {
        self.event(crate::common::key_down(key));
    }

    fn open(&mut self) {
        assert!(self.runtime.open_collection(
            &mut self.tree,
            self.mount.root(),
            self.control,
            SeatId::PRIMARY,
        ));
        self.layout();
    }

    fn center(&self, key: &str) -> [f32; 2] {
        crate::common::center(&self.tree, self.node(key))
    }

    fn click(&mut self, key: &str) {
        self.layout();
        let point = self.center(key);
        for event in crate::common::click_events(point) {
            self.event(event);
        }
    }

    fn selected(&self, keys: &[UiValue]) {
        assert_eq!(
            self.runtime
                .state(self.control)
                .unwrap()
                .accepted_value()
                .as_list(),
            Some(keys),
        );
    }

    fn assert_open_query(&self, query: &str) {
        let collection = self.runtime.collection(self.control).unwrap();
        assert!(collection.open_state(&self.tree).presented);
        assert_eq!(collection.inline_input_value(), query);
        assert_eq!(collection.filter_query(), query);
        let input = self.node("search");
        assert_eq!(self.tree.focused(), Some(input));
        assert!(
            matches!(self.tree.text_content(input), Some(fret_core::text::TextContent::Plain(text)) if text == query)
        );
    }

    fn option_selected(&self, key: &str, selected: bool) {
        let node = self.node(key);
        let semantics = self.tree.semantic_node(node).unwrap();
        assert_eq!(semantics.role, SemanticsRole::Option);
        assert_eq!(semantics.flags.contains(SemanticsFlags::SELECTED), selected);
        assert_eq!(
            self.tree.pseudo_state(node).contains(PseudoState::SELECTED),
            selected
        );
        assert_eq!(
            self.tree.state_attr(node, "data-selected"),
            Some(if selected { "true" } else { "false" })
        );
    }

    fn commit_proposal(
        &mut self,
        path: PathId,
        target: &str,
        source: ChangeSource,
        expected: &[UiValue],
    ) -> EditKey {
        let actions = self
            .store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        let [
            UiAction::SetPath {
                phase: EditPhase::Begin,
                tx,
                ..
            },
            commit @ UiAction::SetPath {
                phase: EditPhase::Commit,
                path: destination,
                source_kind,
                tx: commit_tx,
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected one selection transaction, got {actions:?}");
        };
        assert_eq!(
            (*destination, *source_kind, *commit_tx),
            (path, source, *tx)
        );
        let proposal = self
            .runtime
            .proposal_for_action(&self.tree, commit)
            .unwrap();
        assert_eq!(
            proposal.mode,
            EditMode::Absolute(UiValue::List(expected.into()))
        );
        assert_eq!(proposal.occupant, self.tree.occupant_id(self.node(target)));
        self.runtime.edit_key_for_action(commit).unwrap()
    }

    fn receipt(&mut self, key: EditKey, outcome: WriteOutcome) -> bool {
        self.runtime
            .acknowledge_write(&mut self.tree, &mut self.store, key, outcome)
    }
}

#[test]
fn option_toggle_keeps_the_query_and_previously_selected_keys() {
    for skin in [INLINE, POPUP_EDITOR] {
        let start = ["existing".into(), "host-only".into(), "42".into()];
        let mut fixture = Fixture::local(
            skin,
            r#"default_value: ["existing", "host-only", "42"]"#,
            "",
        );
        fixture.open();
        fixture.assert_open_query("");
        fixture.selected(&start);
        fixture.option_selected("existing", true);
        fixture.option_selected("birch", false);
        let listbox = fixture.node("options");
        let listbox_semantics = fixture.tree.semantic_node(listbox).unwrap();
        assert_eq!(listbox_semantics.role, SemanticsRole::ListBox);
        assert!(listbox_semantics.multiselectable);

        fixture.event(InputEvent::TextCommit("Bir".into()));
        let editor = fixture.tree.semantic_node(fixture.node("search")).unwrap();
        assert_eq!(editor.active_descendant, Some(fixture.node("birch")));
        assert_eq!(editor.controls, [listbox]);
        fixture.key(KeyCode::Enter);
        fixture.flush();
        fixture.selected(&[
            start[0].clone(),
            start[1].clone(),
            start[2].clone(),
            UiValue::I64(42),
        ]);
        fixture.option_selected("existing", true);
        fixture.option_selected("birch", true);
        fixture.assert_open_query("Bir");
        fixture.click("birch");
        fixture.selected(&start);
        fixture.option_selected("birch", false);
        fixture.assert_open_query("Bir");
    }
}

#[test]
fn chip_click_and_empty_backspace_keep_editor_focus() {
    for skin in [INLINE, POPUP_EDITOR] {
        let mut fixture = Fixture::local(skin, r#"default_value: ["existing", "host-only"]"#, "");
        fixture.open();
        fixture.event(InputEvent::TextCommit("q".into()));
        fixture.key(KeyCode::Enter);
        fixture.selected(&["existing".into(), "host-only".into()]);
        let remove = fixture.tree.semantic_node(fixture.node("remove")).unwrap();
        assert_eq!(remove.role, SemanticsRole::Button);
        assert!(remove.actions.contains(SemanticsActions::ACTIVATE));
        fixture.layout();
        assert_eq!(
            fixture
                .tree
                .hit_test(fixture.mount.root(), fixture.center("remove")),
            Some(fixture.node("remove")),
        );
        fixture.click("remove");
        assert!(fixture.tree.drain_dismiss_attempts().next().is_none());
        fixture.selected(&["host-only".into()]);
        fixture.assert_open_query("q");
        assert!(
            !fixture
                .tree
                .semantic_node(fixture.node("remove"))
                .unwrap()
                .actions
                .contains(SemanticsActions::ACTIVATE)
        );

        fixture.key(KeyCode::Backspace);
        fixture.assert_open_query("");
        fixture.selected(&["host-only".into()]);
        fixture.event(InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Backspace, Default::default()),
            repeat: true,
        });
        fixture.selected(&["host-only".into()]);
        fixture.key(KeyCode::Backspace);
        fixture.selected(&[]);
        fixture.assert_open_query("");
        fixture.option_selected("existing", false);
        fixture.click("outside");
        let content = fixture.node("options");
        let attempt = fixture.tree.drain_dismiss_attempts().next().unwrap();
        assert_eq!(
            (attempt.root, attempt.reason),
            (content, DismissReason::PointerDownOutside)
        );
        assert!(
            fixture
                .runtime
                .dismiss_attempt(&mut fixture.tree, &mut fixture.store, attempt,)
        );
        assert!(
            !fixture
                .runtime
                .collection(fixture.control)
                .unwrap()
                .open_state(&fixture.tree)
                .presented
        );
    }
}

#[test]
fn closed_inline_combobox_backspaces_the_last_typed_key_without_opening() {
    let source = collection_source(INLINE, "value <=> selected", "")
        .replacen("@fret(1)", "@fret(1)\nextern selected: List<u64>", 1)
        .replace("item_key: \"existing\"", "item_key: 1u64")
        .replace("item_key: 42", "item_key: 42u64");
    let mut store = DataStore::new();
    let path = store.path("selected");
    assert!(store.set(
        path,
        UiValue::List([UiValue::U64(1), UiValue::U64(u64::MAX)].into())
    ));
    let mut fixture = Fixture::mount(&source, store);
    assert!(
        fixture
            .tree
            .set_focus_in(fixture.mount.root(), fixture.node("search"))
    );
    fixture.key(KeyCode::Backspace);
    fixture.commit_proposal(path, "search", ChangeSource::Keyboard, &[UiValue::U64(1)]);
    assert!(
        !fixture
            .runtime
            .collection(fixture.control)
            .unwrap()
            .open_state(&fixture.tree)
            .presented
    );
}

#[test]
fn opening_search_preserves_a_pending_chip_removal() {
    let (mut fixture, path) = Fixture::host(INLINE, &["existing".into()], "");
    fixture.click("remove");
    let key = fixture.commit_proposal(path, "remove", ChangeSource::Mouse, &[]);
    fixture.click("search");
    fixture.event(InputEvent::TextCommit("Bir".into()));
    fixture.assert_open_query("Bir");

    let canonical = UiValue::List([].into());
    assert!(fixture.store.set(path, canonical.clone()));
    assert!(fixture.receipt(
        key,
        WriteOutcome::Accepted {
            canonical,
            revision: fixture.store.revision(path).unwrap(),
        }
    ));
    fixture.flush();
    fixture.selected(&[]);
    fixture.assert_open_query("Bir");
}

#[test]
fn chip_and_backspace_honor_write_authority_and_availability() {
    for (value, properties) in [
        (r#"value: ["existing"]"#, ""),
        (r#"default_value: ["existing"]"#, "read_only: true"),
        (r#"default_value: ["existing"]"#, "disabled: true"),
    ] {
        let mut fixture = Fixture::local(INLINE, value, properties);
        if properties != "disabled: true" {
            fixture.open();
            fixture.click("birch");
        }
        fixture.click("remove");
        fixture.key(KeyCode::Backspace);
        fixture.selected(&["existing".into()]);
        assert!(
            fixture
                .store
                .publish_frame(&mut fixture.tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        assert!(
            fixture
                .runtime
                .state(fixture.control)
                .unwrap()
                .edit_key()
                .is_none()
        );
    }
}

#[test]
fn removal_uses_accepted_keys_and_can_retry_after_host_rejection() {
    for (skin, target, source) in [
        (INLINE, "remove", ChangeSource::Mouse),
        (POPUP_EDITOR, "search", ChangeSource::Keyboard),
    ] {
        let (mut fixture, path) = Fixture::host(
            skin,
            &["42".into(), "existing".into()],
            "close_on_select: true",
        );
        fixture.open();
        let remove = |fixture: &mut Fixture| {
            if target == "remove" {
                fixture.click("remove");
            } else {
                fixture.key(KeyCode::Backspace);
            }
        };
        remove(&mut fixture);
        let first = fixture.commit_proposal(path, target, source, &["42".into()]);
        fixture.selected(&["42".into(), "existing".into()]);
        assert!(fixture.receipt(
            first,
            WriteOutcome::Rejected(WriteRejection {
                code: "locked".into(),
                message: "Selection is locked".into(),
            })
        ));
        assert!(matches!(
            fixture.runtime.state(fixture.control).unwrap().issue(),
            Some(WriteIssue::Rejected(_))
        ));
        fixture.selected(&["42".into(), "existing".into()]);
        fixture.option_selected("existing", true);
        fixture.assert_open_query("");

        remove(&mut fixture);
        let second = fixture.commit_proposal(path, target, source, &["42".into()]);
        assert_ne!(first, second);
        let canonical = UiValue::List([UiValue::from("42")].into());
        assert!(fixture.store.set(path, canonical.clone()));
        let accept = WriteOutcome::Accepted {
            canonical,
            revision: fixture.store.revision(path).unwrap(),
        };
        assert!(!fixture.receipt(first, accept.clone()));
        assert!(fixture.receipt(second, accept));
        fixture.flush();
        fixture.selected(&["42".into()]);
        fixture.option_selected("existing", false);
        fixture.assert_open_query("");
    }
}

#[test]
fn close_on_select_waits_for_an_accepted_option_edit() {
    let (mut fixture, path) = Fixture::host(INLINE, &["existing".into()], "close_on_select: true");
    fixture.open();
    fixture.event(InputEvent::TextCommit("Bir".into()));
    fixture.key(KeyCode::Enter);
    let rejected = fixture.commit_proposal(
        path,
        "search",
        ChangeSource::Keyboard,
        &["existing".into(), "42".into()],
    );
    fixture.assert_open_query("Bir");
    fixture.option_selected("birch", false);
    assert!(fixture.receipt(
        rejected,
        WriteOutcome::Rejected(WriteRejection {
            code: "locked".into(),
            message: "Selection is locked".into(),
        })
    ));
    fixture.assert_open_query("Bir");
    fixture.selected(&["existing".into()]);

    fixture.key(KeyCode::Enter);
    let accepted = fixture.commit_proposal(
        path,
        "search",
        ChangeSource::Keyboard,
        &["existing".into(), "42".into()],
    );
    let canonical = UiValue::List(["42".into(), "existing".into()].into());
    assert!(fixture.store.set(path, canonical.clone()));
    assert!(fixture.receipt(
        accepted,
        WriteOutcome::Accepted {
            canonical,
            revision: fixture.store.revision(path).unwrap(),
        }
    ));
    fixture.flush();
    fixture.selected(&["42".into(), "existing".into()]);
    assert!(
        !fixture
            .runtime
            .collection(fixture.control)
            .unwrap()
            .open_state(&fixture.tree)
            .presented
    );
}

#[test]
fn a_pending_selection_receipt_preserves_the_independent_search_composition() {
    for (skin, properties, query, preedit) in [
        (INLINE, "", "Bir", "ch"),
        (INLINE, "close_on_select: true", "Bir", "ch"),
        (POPUP_EDITOR, "close_on_select: true", "", "Birch"),
    ] {
        let (mut fixture, path) = Fixture::host(skin, &[], properties);
        fixture.open();
        let proposed = if query.is_empty() {
            UiValue::from("existing")
        } else {
            fixture.event(InputEvent::TextCommit(query.into()));
            UiValue::from("42")
        };
        let proposed = [proposed];
        fixture.key(KeyCode::Enter);
        let key = fixture.commit_proposal(path, "search", ChangeSource::Keyboard, &proposed);
        fixture.event(InputEvent::ImePreedit {
            text: preedit.into(),
            selection_utf16: None,
        });
        let input = fixture.node("search");
        let marked = fixture.tree.marked_range_utf16(input).unwrap();
        let selection = fixture.tree.selected_range_utf16(input);
        let canonical = UiValue::List(proposed.clone().into());
        assert!(fixture.store.set(path, canonical.clone()));
        assert!(fixture.receipt(
            key,
            WriteOutcome::Accepted {
                canonical,
                revision: fixture.store.revision(path).unwrap()
            }
        ));
        fixture.flush();

        assert_eq!(fixture.tree.marked_range_utf16(input), Some(marked));
        assert_eq!(fixture.tree.selected_range_utf16(input), selection);
        assert_eq!(fixture.tree.focused(), Some(input));
        let collection = fixture.runtime.collection(fixture.control).unwrap();
        assert_eq!(collection.filter_query(), query);
        assert_eq!(collection.inline_input_value(), "Birch");
        fixture.event(InputEvent::TextCommit(preedit.into()));
        fixture.flush();
        fixture.selected(&proposed);
        fixture.assert_open_query("Birch");
    }
}

const CREATE_HANDLER: &str = "on create(query) => emit create_tag(query)";

fn collection_source(skin: &str, value: &str, properties: &str) -> String {
    let handler = properties == CREATE_HANDLER;
    let args: String = [value, if handler { "" } else { properties }]
        .into_iter()
        .filter(|arg| !arg.is_empty())
        .map(|arg| format!(", {arg}"))
        .collect();
    const COMBO: &str = r#"combobox(key: "combo", w: 240px, multiple: true@ARGS@)"#;
    let source = if handler {
        skin.replace(COMBO, "TagPicker")
            .replace(
                "TagPicker {",
                &format!("TagPicker {{\n            {CREATE_HANDLER}"),
            )
            .replace(
                "@fret(1)",
                &format!(
                    r#"@fret(1)
action create_tag(String) = "tags.create"
component TagPicker() wraps headless::Combobox {{
    event create(String)
    {COMBO} {{ slot }}
}}"#
                ),
            )
    } else {
        skin.to_owned()
    };
    source.replace("@ARGS@", &args)
}

#[test]
fn enter_emits_the_verbatim_create_query_and_prefers_an_eligible_option() {
    let query = "  nEw Café  ";
    for skin in [INLINE, POPUP_EDITOR] {
        let mut fixture = Fixture::local(skin, r#"default_value: ["existing"]"#, CREATE_HANDLER);
        fixture.open();
        fixture.event(InputEvent::TextCommit(query.into()));
        fixture.event(InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
            repeat: true,
        });
        assert!(
            fixture
                .store
                .publish_frame(&mut fixture.tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        fixture.key(KeyCode::NumpadEnter);
        let create = fixture.store.action_interner_mut().intern("tags.create");
        assert!(matches!(
            fixture.store.publish_frame(&mut fixture.tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
            [UiAction::Trigger { action, source_kind: ChangeSource::Keyboard, payload: Some(payload), .. }]
                if *action == create && payload.as_str() == Some(query)
        ));
        fixture.assert_open_query(query);
        fixture.selected(&["existing".into()]);

        assert!(
            fixture.tree.set_text_selection_utf16(
                fixture.node("search"),
                [0, query.encode_utf16().count()]
            )
        );
        fixture.event(InputEvent::TextCommit("Bir".into()));
        fixture.key(KeyCode::Enter);
        assert!(
            fixture
                .store
                .publish_frame(&mut fixture.tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        fixture.selected(&["existing".into(), UiValue::I64(42)]);
        fixture.assert_open_query("Bir");
    }
}

#[test]
fn create_requires_committed_nonempty_text_and_uses_the_authored_intent() {
    let skin = INLINE
        .replace(
            "item_key: \"existing\", h:",
            "item_key: \"existing\", disabled: true, h:",
        )
        .replace("item_key: 42,", "item_key: 42, disabled: true,");
    let mut fixture = Fixture::local(&skin, r#"value: ["existing"]"#, CREATE_HANDLER);
    fixture.open();
    fixture.event(InputEvent::ImePreedit {
        text: "Birch".into(),
        selection_utf16: None,
    });
    fixture.key(KeyCode::Enter);
    assert!(
        fixture
            .store
            .publish_frame(&mut fixture.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    fixture.event(InputEvent::TextCommit("Birch".into()));
    fixture.key(KeyCode::Enter);
    assert!(matches!(
        fixture.store.publish_frame(&mut fixture.tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger { payload: Some(payload), .. }] if payload.as_str() == Some("Birch")
    ));
    fixture.selected(&["existing".into()]);
    let search = fixture.node("search");
    assert!(fixture.tree.set_text_selection_utf16(search, [0, 5]));
    fixture.key(KeyCode::Backspace);
    fixture.assert_open_query("");
    fixture.key(KeyCode::Enter);
    assert!(
        fixture
            .store
            .publish_frame(&mut fixture.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
}

#[test]
fn handled_create_takes_precedence_over_form_submit() {
    let source = r#"@fret(1)
action create_tag(String) = "tags.create"
action submit_form() = "tags.submit"
component TagPicker() wraps headless::Combobox {
    event create(String)
    combobox(key: "combo", multiple: true) {
        text_input(key: "search", w: 160px, h: 24px) as export part input
        col(key: "options", w: 160px, h: 24px) as export part content
    }
}
export component Main() {
    form {
        on submit => emit submit_form()
        field {
            row as export part input {
                TagPicker {
                    @HANDLER@
                }
            }
        }
        button(w: 24px, h: 24px) as export part trigger
    }
}
"#;
    for (handler, expected) in [(CREATE_HANDLER, "tags.create"), ("", "tags.submit")] {
        let mut fixture = Fixture::new(&source.replace("@HANDLER@", handler));
        fixture.open();
        fixture.event(InputEvent::TextCommit("Café".into()));
        fixture.key(KeyCode::Enter);
        let actions = fixture
            .store
            .publish_frame(&mut fixture.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        assert!(
            matches!(
                actions.as_slice(),
                [UiAction::Trigger { action, .. }]
                    if fixture.store.action_interner().resolve(*action) == Some(expected)
            ),
            "expected {expected}, got {actions:?}"
        );
    }
}
