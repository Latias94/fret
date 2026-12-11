use fret_base::{BaseRuntime, ControlEvent, ControlInput, RowKey, WriteOutcome, WriteRejection};
use fret_core::{
    ActiveInputDevice, ChangeSource, EditMode, EditPhase, FocusMode, InputEvent, KeyCode,
    KeyStroke, Modifiers, NavDirection, NodeId, NodeKind, NodeStyle, PseudoState, SeatId,
    ShortcutPlatform, UiAction, UiTree,
    behaviors::{Layer, LayerKind},
};
use fret_data::{
    DataStore, UiValue, frame::SurfaceFrame, parse_blueprint, patch::MountedBlueprint,
};

struct TestUi {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
}

impl TestUi {
    fn new(source: &str) -> Self {
        let (base, tree, store, mount) = crate::common::mount(source, "Main", DataStore::new());
        Self {
            tree,
            store,
            base,
            mount,
        }
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.mount.root(), key).unwrap()
    }

    fn value(&self) -> &UiValue {
        let tabs = self.base.control(self.node("tabs")).unwrap();
        self.base.state(tabs).unwrap().accepted_value()
    }

    fn set(&mut self, state: &str, value: impl Into<UiValue>) {
        let path = self.mount.state_path(None, state).unwrap();
        assert!(self.store.set(path, value.into()));
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
    }

    fn focus(&mut self, key: &str) {
        let node = self.node(key);
        assert!(self.tree.set_focus_in(self.mount.root(), node));
    }

    fn assert_focus(&self, key: &str) {
        assert_eq!(self.tree.focused(), Some(self.node(key)), "{key}");
    }

    fn key(&mut self, key: KeyCode, shift: bool) {
        self.stroke(
            key,
            Modifiers {
                shift,
                ..Default::default()
            },
            false,
        );
    }

    fn stroke(&mut self, key: KeyCode, modifiers: Modifiers, repeat: bool) -> bool {
        let stroke = KeyStroke::logical(key, modifiers);
        let response = self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat,
            },
            Default::default(),
        );
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            InputEvent::KeyUp { stroke },
            Default::default(),
        );
        response.consumed
    }

    fn actions(&mut self) -> Vec<UiAction> {
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>()
    }

    fn assert_selected(&self, tab: &str, panel: &str) {
        assert!(
            self.tree
                .pseudo_state(self.node(tab))
                .contains(PseudoState::SELECTED)
        );
        assert_eq!(
            self.tree.state_attr(self.node(panel), "data-state"),
            Some("active")
        );
    }
}

const TYPED: &str = r#"
@fret(1)
state signed: Int = 1
state unsigned: u64 = 1u64
action close(CloseKey) = "close"
component MixedTabs() wraps headless::Tabs {
    event close(key: CloseKey)
    col(key: "tabs") {
        row(key: "signed", item_key: signed) as export part tab
        row(key: "unsigned", item_key: unsigned) as export part tab
        row(key: "string", item_key: "1") as export part tab
        row(key: "fallback") as export part tab
        row(key: "signed-panel", item_key: signed) as export part panel
        row(key: "unsigned-panel", item_key: unsigned) as export part panel
        row(key: "string-panel", item_key: "1") as export part panel
    }
}
export component Main() {
    MixedTabs {
        on close(key) => emit close(key)
    }
}
"#;

#[test]
fn row_keys_keep_type_and_full_width_through_value_and_focus_addresses() {
    let values = [
        UiValue::I64(1),
        UiValue::U64(1),
        UiValue::from("1"),
        UiValue::I64(i64::MIN),
        UiValue::U64(u64::MAX),
        UiValue::from("\0i1"),
    ];
    let mut logical = std::collections::HashSet::new();
    for value in values {
        let key = RowKey::from_value(&value).unwrap();
        assert_eq!(key.to_value(), value);
        assert_eq!(RowKey::from_focus_key(&key.focus_key()), Some(key.clone()));
        assert!(logical.insert(key.focus_key()));
    }
}

#[test]
fn typed_tabs_keep_selection_panel_and_close_distinct() {
    for close_type in ["Int", "u64", "String"] {
        let mut ui = TestUi::new(&TYPED.replace("CloseKey", close_type));
        ui.focus("signed");
        for (header, panel, value, kind) in [
            ("signed", "signed-panel", UiValue::I64(1), "Int"),
            ("unsigned", "unsigned-panel", UiValue::U64(1), "u64"),
            ("string", "string-panel", UiValue::from("1"), "String"),
        ] {
            ui.assert_focus(header);
            assert_eq!(ui.value(), &value);
            ui.assert_selected(header, panel);
            if kind == close_type {
                ui.key(KeyCode::Delete, false);
                assert!(
                    matches!(ui.actions().as_slice(), [UiAction::Trigger { payload: Some(payload), .. }] if payload == &value)
                );
            }
            ui.key(KeyCode::Arrow(NavDirection::Right), false);
        }
        assert_eq!(ui.value(), &UiValue::from("fallback"));
        ui.set("signed", i64::MIN);
        ui.key(KeyCode::Arrow(NavDirection::Right), false);
        assert_eq!(ui.value(), &UiValue::I64(i64::MIN));
        ui.assert_selected("signed", "signed-panel");
        let target = ui.node("unsigned");
        assert!(
            ui.base
                .handle(
                    &mut ui.tree,
                    &mut ui.store,
                    ui.mount.root(),
                    ControlInput {
                        target,
                        seat: SeatId::PRIMARY,
                        source: ChangeSource::Programmatic,
                        event: ControlEvent::Activate,
                    },
                )
                .is_some()
        );
        assert_eq!(ui.value(), &UiValue::U64(1));
    }
}

#[test]
fn controlled_tabs_accept_the_emitted_numeric_key_without_coercion() {
    let source = r#"@fret(1)
state active: u64 = 7u64
action select(u64)
export component Main() {
    tabs(key: "tabs", value: active) {
        on change(key) => emit select(key)
        row(key: "first", item_key: 7u64) as part tab
        row(key: "last", item_key: 18446744073709551615u64) as part tab
        row(key: "first-panel", item_key: 7u64) as part panel
        row(key: "last-panel", item_key: 18446744073709551615u64) as part panel
    }
}
"#;
    let mut ui = TestUi::new(source);
    ui.assert_selected("first", "first-panel");
    ui.focus("first");
    ui.key(KeyCode::Arrow(NavDirection::Right), false);
    let actions = ui.actions();
    assert!(matches!(
        actions.as_slice(),
        [UiAction::Trigger {
            payload: Some(UiValue::U64(u64::MAX)),
            ..
        }]
    ));
    assert_eq!(ui.value(), &UiValue::U64(7));
    let key = ui.base.edit_key_for_action(&actions[0]).unwrap();
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        key,
        WriteOutcome::Accepted {
            canonical: UiValue::U64(u64::MAX),
            revision: 10,
        }
    ));
    assert_eq!(ui.value(), &UiValue::U64(u64::MAX));
    ui.assert_selected("last", "last-panel");
}

#[test]
fn activating_a_numeric_tab_while_previewing_another_header_emits_the_typed_key() {
    let source = r#"@fret(1)
action select(Key)
component NumericTabs() wraps headless::Tabs {
    event change(Key)
    tabs(key: "tabs", value: other_key) {
        row(key: "numeric", item_key: chosen_key) as part tab
        row(key: "other", item_key: other_key) as part tab
        row(key: "string", item_key: "a") as part tab
    }
}
export component Main() {
    NumericTabs { on change(key) => emit select(key) }
}
"#;
    let handle = |ui: &mut TestUi, header, event| {
        let target = ui.node(header);
        ui.base.handle(
            &mut ui.tree,
            &mut ui.store,
            ui.mount.root(),
            ControlInput {
                target,
                seat: SeatId::PRIMARY,
                source: ChangeSource::Programmatic,
                event,
            },
        )
    };
    for (ty, other, chosen, preview, selected) in [
        ("Int", "-1", "7", UiValue::I64(-1), UiValue::I64(7)),
        ("u64", "1u64", "7u64", UiValue::U64(1), UiValue::U64(7)),
    ] {
        let mut ui = TestUi::new(
            &source
                .replace("Key", ty)
                .replace("other_key", other)
                .replace("chosen_key", chosen),
        );
        let key = handle(&mut ui, "other", ControlEvent::Preview(preview.clone())).unwrap();
        assert_eq!(
            ui.base.state(key.control).unwrap().draft_value(),
            Some(&preview)
        );
        let actions = ui
            .store
            .publish_frame(&mut ui.tree, [&mut ui.mount])
            .unwrap()
            .actions;
        let [begin, live] = actions.as_slice() else {
            panic!("expected tab preview Begin and Live, got {actions:?}");
        };
        assert_eq!(begin.edit_phase(), Some(EditPhase::Begin));
        assert_eq!(live.edit_phase(), Some(EditPhase::Live));
        assert_eq!(begin.edit.as_ref().unwrap().tx.0, key.tx);
        assert_eq!(live.edit.as_ref().unwrap().tx.0, key.tx);
        let root = ui.node("tabs");
        for request in [begin, live] {
            assert!(
                matches!(&request.action, UiAction::Trigger { action, source, payload: Some(payload), .. }
                if ui.store.action_interner().resolve(*action) == Some("select") && *source == root && *payload == preview)
            );
        }
        assert_eq!(
            handle(&mut ui, "numeric", ControlEvent::Activate),
            Some(key)
        );
        let actions = ui
            .store
            .publish_frame(&mut ui.tree, [&mut ui.mount])
            .unwrap()
            .actions;
        let [commit] = actions.as_slice() else {
            panic!("expected one tab activation Commit, got {actions:?}");
        };
        assert_eq!(commit.edit_phase(), Some(EditPhase::Commit));
        assert_eq!(commit.edit.as_ref().unwrap().tx.0, key.tx);
        assert!(
            matches!(&commit.action, UiAction::Trigger { action, source, payload: Some(payload), .. }
            if ui.store.action_interner().resolve(*action) == Some("select") && *source == root && *payload == selected)
        );
    }
}

#[test]
fn tab_removal_only_writes_null_to_a_two_way_port() {
    let fixture = r#"
@fret(1)
state active: String? = "a"
state present: Bool = true
action select(String?) = "select"
export component TabStrip(inout selected: String?, present: Bool) {
    tabs &tabs(key: "tabs", value <=>? selected) {
        on change(value) => emit select(value)
        if (present) {
            row(key: "a") as export part tab
        }
        row(key: "disabled", disabled: true) as export part tab
    }
}
export component Main() {
    TabStrip(selected: active, present: present)
}
"#;
    let mut controlled = TestUi::new(fixture);
    let target = controlled.node("a");
    assert!(
        controlled
            .base
            .handle(
                &mut controlled.tree,
                &mut controlled.store,
                controlled.mount.root(),
                ControlInput {
                    target,
                    seat: SeatId::PRIMARY,
                    source: ChangeSource::Programmatic,
                    event: ControlEvent::Commit(UiValue::Null),
                },
            )
            .is_none()
    );
    assert!(controlled.actions().is_empty());
    controlled.set("present", false);
    assert!(controlled.actions().is_empty());
    let id = controlled.base.control(controlled.node("tabs")).unwrap();
    assert!(controlled.base.state(id).unwrap().edit_key().is_none());

    let mut two_way = TestUi::new(&fixture.replace("selected: active", "selected <=> active"));
    two_way.set("present", false);
    let queued = two_way.tree.pending_actions();
    assert!(
        matches!(queued, [UiAction::SetPath {
            mode: EditMode::Absolute(initial),
            phase: EditPhase::Begin,
            tx: begin,
            ..
        }, UiAction::SetPath {
            mode: EditMode::Absolute(UiValue::Null),
            phase: EditPhase::Commit,
            tx: commit,
            ..
        }] if initial.as_str() == Some("a") && begin == commit),
        "{queued:?}"
    );
    assert!(two_way.actions().is_empty());
    let active = two_way.mount.state_path(None, "active").unwrap();
    assert_eq!(two_way.store.get(active), Some(&UiValue::Null));
}

const ROVING: &str = r#"
@fret(1)
export component Main() {
    col {
        button(key: "before", value: "Before")
        tabs &tabs(key: "tabs", activation: "manual", default_value: "a") {
            row(key: "a") as export part tab
            row(key: "b") as export part tab
            row(key: "panel", item_key: "a") as export part panel {
                text("Static panel")
            }
        }
        button(key: "after", value: "After")
    }
}
"#;

#[test]
fn panel_tab_stop_tracks_descendant_focus_eligibility() {
    let source = ROVING
        .replace("@fret(1)", "@fret(1)\nstate disabled: Bool = true")
        .replace(
            r#"text("Static panel")"#,
            r#"button(key: "inside", value: "Inside", disabled: disabled)"#,
        );
    let mut ui = TestUi::new(&source);
    let panel = ui.node("panel");
    assert_eq!(ui.tree.focus_mode(panel), FocusMode::All);
    ui.set("disabled", false);
    assert_eq!(ui.tree.focus_mode(panel), FocusMode::None);
    ui.focus("a");
    ui.key(KeyCode::Tab, false);
    ui.assert_focus("inside");
    ui.set("disabled", true);
    assert_eq!(ui.tree.focus_mode(panel), FocusMode::All);
}

#[test]
fn removing_the_last_focusable_child_restores_the_panel_tab_stop() {
    let source = ROVING
        .replace("@fret(1)", "@fret(1)\nstate show: Bool = true")
        .replace(
            r#"text("Static panel")"#,
            r#"if (show) { button(key: "inside", value: "Inside") }"#,
        );
    let mut ui = TestUi::new(&source);
    let panel = ui.node("panel");
    assert_eq!(ui.tree.focus_mode(panel), FocusMode::None);
    ui.set("show", false);
    assert_eq!(ui.tree.focus_mode(panel), FocusMode::All);
    ui.focus("a");
    ui.key(KeyCode::Tab, false);
    ui.assert_focus("panel");
}

#[test]
fn disabled_tabs_keep_their_selection_and_destroy_policy_panel_occupant() {
    let source = r#"
@fret(1)
state disabled: Bool = false
export component Main() {
    tabs &tabs(key: "tabs", disabled: disabled, default_value: "b", keep_lifecycle: "destroy") {
        row(key: "a") as export part tab
        row(key: "b") as export part tab
        row(key: "panel-a", item_key: "a") as export part panel
        row(key: "panel-b", item_key: "b") as export part panel {
            button(key: "inside", value: "Inside")
        }
    }
}
"#;
    let mut ui = TestUi::new(source);
    let inside = ui.tree.occupant_id(ui.node("inside")).unwrap();
    ui.set("disabled", true);
    assert_eq!(ui.value().as_str(), Some("b"));
    ui.assert_selected("b", "panel-b");
    assert!(inside.is_live_in(&ui.tree));
    assert!(!ui.tree.set_focus_in(ui.mount.root(), ui.node("b")));
    assert!(ui.actions().is_empty());
    ui.set("disabled", false);
    ui.assert_selected("b", "panel-b");
    assert_eq!(ui.tree.occupant_id(ui.node("inside")), Some(inside));
    assert_eq!(ui.tree.focus_mode(ui.node("panel-b")), FocusMode::None);
}

const DORMANT_PANEL: &str = r#"
@fret(1)
export component Main() {
    tabs &tabs(key: "tabs", default_value: "a", keep_lifecycle: "destroy") {
        row(key: "a") as export part tab
        row(key: "b") as export part tab
        row(key: "panel-a", item_key: "a") as export part panel
        row &wrapper(key: "wrapper") {
            row &body(key: "body", item_key: "b") as export part panel {
                text("Now ordinary content", key: "body-text")
            }
        }
    }
}
"#;

fn assert_dormant_panel_children_remount(next: &str) {
    let mut ui = TestUi::new(DORMANT_PANEL);
    let body = ui.node("body");
    assert_eq!(ui.tree.find_by_key(body, "body-text"), None);
    ui.base
        .reload(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.mount,
            parse_blueprint(next).unwrap(),
        )
        .unwrap();
    assert_eq!(ui.node("body"), body);
    assert!(ui.base.part_owner(body).is_none());
    assert!(ui.tree.find_by_key(body, "body-text").is_some());
}

#[test]
fn unbinding_a_destroyed_panel_remounts_the_surviving_nodes_children() {
    assert_dormant_panel_children_remount(&DORMANT_PANEL.replace(" as export part panel {", " {"));
}

#[test]
fn retagging_a_wrapper_releases_its_descendants_panel_dormancy() {
    assert_dormant_panel_children_remount(&DORMANT_PANEL.replace("row &wrapper", "form &wrapper"));
}

#[test]
fn deleting_a_destroyed_panel_does_not_leave_its_identity_dormant() {
    let mut ui = TestUi::new(DORMANT_PANEL);
    let previous = ui.tree.occupant_id(ui.node("body")).unwrap();
    assert!(ui.tree.children(previous.node).is_empty());
    let deleted = DORMANT_PANEL.replace(
        "row &body(key: \"body\", item_key: \"b\") as export part panel {\n                text(\"Now ordinary content\", key: \"body-text\")\n            }",
        "",
    );
    let ordinary = DORMANT_PANEL.replace(" as export part panel {", " {");
    for source in [&deleted, &ordinary] {
        ui.base
            .reload(
                &mut ui.tree,
                &mut ui.store,
                &mut ui.mount,
                parse_blueprint(source).unwrap(),
            )
            .unwrap();
        assert!(!previous.is_live_in(&ui.tree));
    }
    let body = ui.node("body");
    assert!(ui.base.part_owner(body).is_none());
    assert_eq!(ui.tree.parent(ui.node("body-text")), Some(body));
}

#[test]
fn reload_readmits_only_final_destroy_panels_and_prepares_nested_tabs() {
    let source = r#"@fret(1)
extern readonly selected: String
export component Main() {
    tabs(key: "outer", value: selected, keep_lifecycle: "destroy") {
        row(key: "a") as export part tab
        row(key: "b") as export part tab
        row(key: "panel-a", item_key: "a") as export part panel
        row(key: "panel-b", item_key: "b") as export part panel {
            tabs(key: "inner", default_value: "x", keep_lifecycle: "destroy") {
                row(key: "x") as export part tab
                row(key: "y") as export part tab
                row(key: "panel-x", item_key: "x") as export part panel {
                    text("Live", key: "nested-live")
                }
                row(key: "panel-y", item_key: "y") as export part panel
            }
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let selected = store.path("selected");
    assert!(store.set(selected, "a".into()));
    let mut base = BaseRuntime::default();
    let namespace = fret_data::MountId("mod.tabs_quota".into());
    let mut policy = fret_data::SandboxPolicy::for_mount(namespace.clone());
    policy.allow_read("selected");
    policy.limits.max_nodes = 12;
    let mut mount = fret_data::BlueprintDraft::new(parse_blueprint(source).unwrap())
        .mount_with_tags(
            &mut tree,
            &mut store,
            "Main",
            fret_data::patch::MountOptions {
                namespace: Some(namespace),
                track_changes: true,
                ..Default::default()
            },
            &policy,
            fret_base::CONTROL_TAGS,
        )
        .unwrap();
    base.attach(&mut tree, &mut store, &mount).unwrap();
    base.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert!(tree.find_by_key(mount.root(), "inner").is_none());
    let next = source.replace(
        "row(key: \"panel-y\", item_key: \"y\") as export part panel",
        r#"row(key: "panel-y", item_key: "y") as export part panel {
            for id in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15] key id {
                text("Dormant", key: "must-not-mount")
            }
        }"#,
    );
    store.enable_ingress().submit(selected, "b".into());
    base.reload(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&next).unwrap(),
    )
    .unwrap();
    let inner = tree.find_by_key(mount.root(), "inner").unwrap();
    let panel = tree.find_by_key(inner, "panel-y").unwrap();
    assert!(tree.children(panel).is_empty());
    assert!(tree.find_by_key(inner, "nested-live").is_some());
    assert!(tree.find_by_key(inner, "must-not-mount").is_none());
    assert_eq!(
        base.state(base.control(inner).unwrap())
            .unwrap()
            .accepted_value(),
        &UiValue::from("x")
    );
}

#[test]
fn retagging_publishes_the_replacement_controllers_default() {
    let source = r#"
@fret(1)
export component Main() {
    toggle &picker(key: "picker", default_value: false) {
        row(key: "trigger") as export part trigger
    }
    if &picker.value {
        text("Active", key: "selected")
    }
}
"#;
    let mut ui = TestUi::new(source);
    let root = ui.mount.root();
    let picker = ui.node("picker");
    let former = ui.base.control(picker).unwrap();
    let occupant = ui.tree.occupant_id(picker).unwrap();
    ui.focus("trigger");
    ui.key(KeyCode::Space, false);
    ui.base
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert_eq!(
        ui.base.state(former).unwrap().accepted_value(),
        &UiValue::Bool(true)
    );
    assert!(ui.tree.find_by_key(root, "selected").is_some());

    let replacement = source.replace("toggle &picker", "switch &picker");
    ui.base
        .reload(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.mount,
            parse_blueprint(&replacement).unwrap(),
        )
        .unwrap();
    let current = ui.base.control(ui.node("picker")).unwrap();
    assert!(!occupant.is_live_in(&ui.tree));
    assert!(ui.base.state(former).is_none());
    assert_eq!(
        ui.base.state(current).unwrap().accepted_value(),
        &UiValue::Bool(false)
    );
    assert!(ui.tree.find_by_key(root, "selected").is_none());
}

#[test]
fn removed_active_tab_swaps_destroy_policy_panels_in_one_flush() {
    let source = r#"
@fret(1)
state show_b: Bool = true
export component Main() {
    tabs(key: "tabs", default_value: "b", keep_lifecycle: "destroy") {
        row(key: "a") as export part tab
        if (show_b) {
            row(key: "b") as export part tab
        }
        row(key: "c") as export part tab
        row(key: "panel-a", item_key: "a") as export part panel
        row(key: "panel-b", item_key: "b") as export part panel {
            text("B", key: "body-b")
        }
        row(key: "panel-c", item_key: "c") as export part panel {
            text("C", key: "body-c")
        }
    }
}
"#;
    let mut ui = TestUi::new(source);
    let previous = ui.tree.occupant_id(ui.node("body-b")).unwrap();
    assert!(ui.tree.find_by_key(ui.node("panel-c"), "body-c").is_none());
    ui.set("show_b", false);
    ui.assert_selected("c", "panel-c");
    assert!(!previous.is_live_in(&ui.tree));
    assert!(ui.tree.find_by_key(ui.node("panel-c"), "body-c").is_some());
}

#[test]
fn reenabling_a_tab_preserves_the_local_fallbacks_destroy_policy_panel() {
    let source = r#"
@fret(1)
state disabled: Bool = false
export component Main() {
    tabs(key: "tabs", default_value: "b", keep_lifecycle: "destroy") {
        row(key: "a") as export part tab
        row(key: "b", disabled: disabled) as export part tab
        row(key: "panel-a", item_key: "a") as export part panel {
            text("A", key: "body-a")
        }
        row(key: "panel-b", item_key: "b") as export part panel {
            text("B", key: "body-b")
        }
    }
}
"#;
    let mut ui = TestUi::new(source);
    ui.assert_selected("b", "panel-b");
    ui.set("disabled", true);
    ui.assert_selected("a", "panel-a");
    let body = ui.tree.occupant_id(ui.node("body-a")).unwrap();
    ui.set("disabled", false);
    ui.assert_selected("a", "panel-a");
    assert!(body.is_live_in(&ui.tree));
    assert!(ui.tree.children(ui.node("panel-b")).is_empty());
}

#[test]
fn an_inactive_panel_added_in_a_structural_flush_starts_dormant() {
    let source = r#"
@fret(1)
state show: Bool = false
state selected: String = "a"
export component Main() {
    tabs(key: "tabs", value <=> selected, keep_lifecycle: "destroy") {
        row(key: "a") as export part tab
        row(key: "b") as export part tab
        row(key: "panel-a", item_key: "a") as export part panel {
            text("A", key: "body-a")
        }
        if (show) {
            row(key: "panel-b", item_key: "b") as export part panel {
                text("B", key: "body-b")
            }
        }
    }
}
"#;
    let mut ui = TestUi::new(source);
    ui.set("show", true);
    assert!(ui.tree.children(ui.node("panel-b")).is_empty());
    assert!(ui.tree.find_by_key(ui.node("panel-a"), "body-a").is_some());

    ui.set("selected", "b");
    ui.assert_selected("b", "panel-b");
    assert!(ui.tree.children(ui.node("panel-a")).is_empty());
    assert!(ui.tree.find_by_key(ui.node("panel-b"), "body-b").is_some());
}

#[test]
fn hiding_the_focused_close_button_restores_its_own_header() {
    let source = r#"
@fret(1)
state closable: Bool = true
export component Main() {
    tabs &tabs(key: "tabs", default_value: "a") {
        row(key: "a") as export part tab
        row(key: "b", closable: closable) as export part tab
        row(key: "close-b", item_key: "b") as export part close
    }
}
"#;
    let mut ui = TestUi::new(source);
    let close = ui.node("close-b");
    assert!(ui.tree.set_accessibility_focus(ui.mount.root(), close));
    ui.set("closable", false);
    assert!(!ui.tree.is_available(close));
    ui.assert_focus("b");
    assert_eq!(ui.value().as_str(), Some("a"));
}

#[test]
fn a_secondary_seat_restores_a_replaced_close_or_the_next_tab_after_modal_close() {
    let source = r#"
@fret(1)
state old_close: Bool = true
state show_tab: Bool = true
state dirty: Bool = false
export component Main() {
    col {
        tabs(key: "tabs", default_value: "a") {
            row(key: "a", dirty: dirty) as export part tab
            if (show_tab) {
                row(key: "b", closable: true) as export part tab
                if (old_close) {
                    row(key: "old-close", item_key: "b") as export part close
                }
                else {
                    row(key: "new-close", item_key: "b") as export part close
                }
            }
            row(key: "c") as export part tab
        }
    }
}
"#;
    for remove_tab in [false, true] {
        for refresh_first in [false, true] {
            let mut ui = TestUi::new(source);
            let surface = ui.mount.root();
            let seat = SeatId(7);
            ui.focus("a");
            let close = ui.node("old-close");
            assert!(ui.tree.set_focus_for_seat(surface, seat, close));
            let modal = ui
                .tree
                .spawn_child(surface, NodeKind::Box, NodeStyle::default())
                .unwrap();
            ui.tree
                .open_layer_for_seat(surface, Layer::new(modal, LayerKind::Modal), seat)
                .unwrap();
            assert_eq!(ui.tree.focused_for_seat(seat), Some(modal));

            ui.set(if remove_tab { "show_tab" } else { "old_close" }, false);
            assert!(ui.tree.kind(close).is_none());
            ui.set("dirty", true);
            assert!(ui.tree.close_layer(modal));
            assert_eq!(ui.tree.focused_for_seat(seat), Some(ui.node("tabs")));
            let expected = ui.node(if remove_tab { "c" } else { "new-close" });

            if refresh_first {
                fret_base::UiSurfaceRuntime::new(
                    SurfaceFrame {
                        tree: &mut ui.tree,
                        store: &mut ui.store,
                        text: &mut Default::default(),
                        paint_cache: &mut Default::default(),
                        draw_list: &mut Default::default(),
                    },
                    &mut ui.base,
                )
                .refresh_input_state();
                assert_eq!(
                    ui.tree.focused_for_seat(seat),
                    Some(expected),
                    "{remove_tab}"
                );
            }
            ui.set("dirty", false);
            assert_eq!(
                ui.tree.focused_for_seat(seat),
                Some(expected),
                "{remove_tab}, {refresh_first}"
            );
            ui.assert_focus("a");
            assert_eq!(ui.value().as_str(), Some("a"));
        }
    }
}

const CLOSABLE: &str = r#"
@fret(1)
state selected: String = "a"
action close(String) = "close"
export component Main() {
    tabs &tabs(key: "tabs", value: selected) {
        on close(key) => emit close(key)
        row(key: "a", closable: true) as export part tab
        row(key: "b", closable: false) as export part tab
        row(key: "panel-a", item_key: "a") as export part panel {
            text("Static panel")
        }
        row(item_key: "b") as export part panel {
            button(key: "inside-b", value: "Inside B")
        }
    }
}
"#;

#[test]
fn primary_w_closes_the_focused_header_or_active_panel_only_when_closable() {
    for (platform, other) in [
        (ShortcutPlatform::MacOs, ShortcutPlatform::Control),
        (ShortcutPlatform::Control, ShortcutPlatform::MacOs),
    ] {
        let mut ui = TestUi::new(CLOSABLE);
        ui.tree.set_shortcut_platform(platform);
        let primary = platform.primary_modifiers();
        let close = KeyCode::Character("w".into());
        for target in ["a", "panel-a"] {
            ui.focus(target);
            assert!(ui.stroke(close.clone(), primary, false));
            assert!(
                matches!(ui.actions().as_slice(), [UiAction::Trigger { payload: Some(value), .. }]
                    if value.as_str() == Some("a"))
            );
        }
        for (modifiers, repeat) in [
            (other.primary_modifiers(), false),
            (
                Modifiers {
                    shift: true,
                    ..primary
                },
                false,
            ),
            (
                Modifiers {
                    alt: true,
                    ..primary
                },
                false,
            ),
            (primary, true),
        ] {
            assert!(!ui.stroke(close.clone(), modifiers, repeat));
            assert!(ui.actions().is_empty());
        }
        ui.focus("b");
        assert!(!ui.stroke(close.clone(), primary, false));
        ui.set("selected", "b");
        ui.focus("inside-b");
        assert!(!ui.stroke(close, primary, false));
        assert!(ui.actions().is_empty());
    }
}

#[test]
fn primary_w_yields_tab_close_to_bound_shortcuts_and_chord_prefixes() {
    use fret_core::input::{CommandDescriptor, KeyBinding, KeyChord};

    for platform in [ShortcutPlatform::MacOs, ShortcutPlatform::Control] {
        for chord_prefix in [false, true] {
            let mut ui = TestUi::new(CLOSABLE);
            let root = ui.mount.root();
            ui.tree.set_shortcut_platform(platform);
            ui.focus("a");
            let primary = platform.primary_modifiers();
            let first = KeyStroke::logical(KeyCode::Character("w".into()), primary);
            let next = KeyStroke::logical(KeyCode::Character("x".into()), primary);
            let chord = if chord_prefix {
                KeyChord::new([first.clone().into(), next.clone().into()]).unwrap()
            } else {
                KeyChord::single(first.clone())
            };
            let command = ui.store.action_interner_mut().intern("command");
            ui.tree
                .commands_mut()
                .register(CommandDescriptor::new(command, "Command"));
            assert!(
                ui.tree
                    .install_keymap(root, vec![KeyBinding::new(chord, command)])
            );
            assert!(ui.stroke(first.key, primary, false));
            if chord_prefix {
                assert!(ui.tree.pending_key_chord().is_some());
                assert!(ui.actions().is_empty());
                assert!(ui.stroke(next.key, primary, false));
            }
            let actions = ui.actions();
            assert!(
                matches!(actions.as_slice(), [UiAction::Trigger { action, .. }] if *action == command),
                "{platform:?}, chord prefix = {chord_prefix}, {actions:?}"
            );
        }
    }
}

#[test]
fn reentry_uses_selected_header_with_or_without_a_strip_and_visits_static_panel() {
    let with_strip = ROVING.replace(
        r#"row(key: "a") as export part tab
            row(key: "b") as export part tab"#,
        r#"row as export part strip {
    row(key: "a") as export part tab
    row(key: "b") as export part tab
}"#,
    );
    assert!(with_strip != ROVING && with_strip.contains("as export part strip"));
    for source in [ROVING, &with_strip] {
        let mut ui = TestUi::new(source);
        assert_eq!(ui.tree.focus_mode(ui.node("panel")), FocusMode::All);
        ui.focus("before");
        ui.key(KeyCode::Tab, false);
        ui.assert_focus("a");
        ui.key(KeyCode::Arrow(NavDirection::Right), false);
        ui.assert_focus("b");
        ui.key(KeyCode::Tab, false);
        ui.assert_focus("panel");
        ui.key(KeyCode::Tab, true);
        ui.assert_focus("a");
        ui.key(KeyCode::Tab, false);
        ui.assert_focus("panel");
        ui.key(KeyCode::Tab, false);
        ui.assert_focus("after");
    }
}

const CONTROLLED: &str = r#"
@fret(1)
state selected: String = "a"
action select(String?) = "select"
export component Main() {
    tabs &tabs(key: "tabs", value: selected) {
        on change(value) => emit select(value)
        row(key: "a") as export part tab
        row(key: "b") as export part tab
        row(key: "c") as export part tab
        row(key: "panel-a", item_key: "a") as export part panel
        row(key: "panel-b", item_key: "b") as export part panel
        row(key: "panel-c", item_key: "c") as export part panel
    }
}
"#;

#[test]
fn an_accepted_or_rejected_receipt_replays_only_the_latest_focused_tab() {
    for accept in [false, true] {
        let mut ui = TestUi::new(CONTROLLED);
        ui.focus("a");
        ui.key(KeyCode::Arrow(NavDirection::Right), false);
        let actions = ui.actions();
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("b"))
        );
        let key = ui.base.edit_key_for_action(&actions[0]).unwrap();
        ui.key(KeyCode::Arrow(NavDirection::Right), false);
        ui.assert_focus("c");
        assert!(ui.actions().is_empty());
        ui.assert_selected("a", "panel-a");
        let outcome = if accept {
            WriteOutcome::Accepted {
                canonical: "b".into(),
                revision: 10,
            }
        } else {
            WriteOutcome::Rejected(WriteRejection {
                code: "veto".into(),
                message: "Selection not accepted".into(),
            })
        };
        assert!(
            ui.base
                .acknowledge_write(&mut ui.tree, &mut ui.store, key, outcome)
        );
        let actions = ui.actions();
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("c"))
        );
        let key = ui.base.edit_key_for_action(&actions[0]).unwrap();
        assert!(ui.base.acknowledge_write(
            &mut ui.tree,
            &mut ui.store,
            key,
            WriteOutcome::Accepted {
                canonical: "c".into(),
                revision: 11,
            }
        ));
        ui.assert_focus("c");
        ui.assert_selected("c", "panel-c");
        assert!(ui.actions().is_empty());
    }
}

#[test]
fn queued_activation_is_discarded_when_focus_leaves_the_header() {
    let mut ui = TestUi::new(CONTROLLED);
    ui.focus("a");
    ui.key(KeyCode::Arrow(NavDirection::Right), false);
    let actions = ui.actions();
    let key = ui.base.edit_key_for_action(&actions[0]).unwrap();
    ui.key(KeyCode::Arrow(NavDirection::Right), false);
    ui.assert_focus("c");
    ui.key(KeyCode::Tab, false);
    ui.assert_focus("panel-a");
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        key,
        WriteOutcome::Accepted {
            canonical: "b".into(),
            revision: 10,
        }
    ));
    ui.assert_selected("b", "panel-b");
    assert!(ui.actions().is_empty());
}

#[test]
fn a_superseded_tab_edit_discards_the_queued_activation() {
    let mut ui = TestUi::new(CONTROLLED);
    ui.focus("a");
    ui.key(KeyCode::Arrow(NavDirection::Right), false);
    let actions = ui.actions();
    let key = ui.base.edit_key_for_action(&actions[0]).unwrap();
    ui.key(KeyCode::Arrow(NavDirection::Right), false);
    ui.assert_focus("c");
    assert!(ui.actions().is_empty());
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        key,
        WriteOutcome::Conflict {
            current: "b".into(),
            revision: 10,
        },
    ));
    ui.assert_selected("b", "panel-b");
    assert!(ui.actions().is_empty());
}

#[test]
fn rejected_activation_hands_off_to_a_live_seat_after_the_latest_focus_round_trip() {
    let mut ui = TestUi::new(CONTROLLED);
    ui.focus("a");
    ui.key(KeyCode::Arrow(NavDirection::Right), false);
    let actions = ui.actions();
    let key = ui.base.edit_key_for_action(&actions[0]).unwrap();
    let surface = ui.mount.root();
    let a = ui.node("a");
    let b = ui.node("b");
    let c = ui.node("c");
    let live = SeatId(7);
    let stale = SeatId(8);
    for (seat, from, to) in [(live, b, c), (stale, a, b)] {
        assert!(ui.tree.set_focus_for_seat(surface, seat, from));
        ui.base.dispatch(
            &mut ui.tree,
            &mut ui.store,
            surface,
            InputEvent::Navigate {
                direction: NavDirection::Right,
                device: ActiveInputDevice::Gamepad,
                seat,
            },
            Default::default(),
        );
        assert_eq!(ui.tree.focused_for_seat(seat), Some(to));
    }
    assert!(ui.tree.set_focus_for_seat(surface, stale, a));
    assert!(ui.tree.set_focus_for_seat(surface, stale, b));
    assert!(ui.actions().is_empty());
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        key,
        WriteOutcome::Rejected(WriteRejection {
            code: "veto".into(),
            message: "Selection not accepted".into()
        }),
    ));
    let actions = ui.actions();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { payload: Some(value), seat, .. }]
        if value.as_str() == Some("c") && *seat == live),
        "{actions:?}"
    );
}

#[test]
fn controlled_readback_replays_the_latest_focused_tab() {
    let mut ui = TestUi::new(CONTROLLED);
    ui.focus("a");
    ui.key(KeyCode::Arrow(NavDirection::Right), false);
    assert_eq!(ui.actions().len(), 1);
    ui.key(KeyCode::Arrow(NavDirection::Right), false);
    ui.set("selected", "b");
    ui.assert_focus("c");
    ui.assert_selected("b", "panel-b");
    assert!(
        matches!(ui.actions().as_slice(), [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("c"))
    );
    ui.set("selected", "c");
    ui.assert_selected("c", "panel-c");
}

#[test]
fn nested_tabs_selection_survives_reprojection_inside_a_closed_accordion() {
    let source = r#"
@fret(1)
state opened: String? = "fold"
state dirty: Bool = false
export component Main() {
    accordion &accordion(value: opened, collapsible: true, reveal_duration: 0) {
        row(item_key: "fold") as export part trigger
        row(item_key: "fold") as export part content {
            tabs &tabs(key: "tabs", default_value: "b") {
                row(key: "a") as export part tab
                row(key: "b", dirty: dirty) as export part tab
                row(key: "panel-a", item_key: "a") as export part panel
                row(key: "panel-b", item_key: "b") as export part panel
            }
        }
    }
}
"#;
    let mut ui = TestUi::new(source);
    ui.assert_selected("b", "panel-b");
    ui.set("opened", UiValue::Null);
    assert!(!ui.tree.is_available(ui.node("b")));
    ui.set("dirty", true);
    assert_eq!(ui.value().as_str(), Some("b"));
    ui.assert_selected("b", "panel-b");
    ui.set("opened", "fold");
    assert!(ui.tree.is_available(ui.node("panel-b")));
}

#[test]
fn replacing_the_active_tab_and_panel_in_one_batch_restores_focus() {
    let source = r#"
@fret(1)
state old: Bool = true
export component Main() {
    tabs &tabs(key: "tabs", default_value: "old") {
        if (old) {
            row(key: "old") as export part tab
            row(key: "old-panel", item_key: "old") as export part panel {
                button(key: "inside", value: "Inside old panel")
            }
        }
        else {
            row(key: "new") as export part tab
            row(key: "new-panel", item_key: "new") as export part panel
        }
    }
}
"#;
    for focused in ["old", "inside"] {
        let mut ui = TestUi::new(source);
        ui.focus(focused);
        ui.set("old", false);
        ui.assert_focus("new");
        ui.assert_selected("new", "new-panel");
    }
}

#[test]
fn manual_tab_rejection_releases_the_removed_selection_fallback_once() {
    let source = CONTROLLED
        .replace(
            "state selected: String = \"a\"",
            "state selected: String = \"a\"\nstate has_a: Bool = true",
        )
        .replace("key: \"tabs\"", "key: \"tabs\", activation: \"manual\"")
        .replace(
            "row(key: \"a\") as export part tab",
            "if (has_a) { row(key: \"a\") as export part tab }",
        )
        .replace(
            "row(key: \"b\") as export part tab\n        row(key: \"c\") as export part tab",
            "row(key: \"c\") as export part tab\n        row(key: \"b\") as export part tab",
        );
    let mut ui = TestUi::new(&source);
    ui.focus("b");
    ui.key(KeyCode::Enter, false);
    let requested = ui.actions();
    assert!(
        matches!(requested.as_slice(), [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("b"))
    );
    let key = ui.base.edit_key_for_action(&requested[0]).unwrap();
    ui.set("has_a", false);
    assert!(ui.actions().is_empty());
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        key,
        WriteOutcome::Rejected(WriteRejection {
            code: "veto".into(),
            message: "Selection rejected".into()
        })
    ));
    let fallback = ui.actions();
    assert!(
        matches!(fallback.as_slice(), [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("c")),
        "{fallback:?}"
    );
    assert!(ui.actions().is_empty());
}
