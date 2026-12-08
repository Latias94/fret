use fret_base::{
    BaseRuntime, ControlEvent, ControlInput, ControlState, EditKey, WriteIssue, WriteOutcome,
};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NodeId, SeatId, UiAction,
    UiTree,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

const NUMBER: &str = r#"
@fret(1)
extern amount: Number?
template Main {
    drag_number {
        key: "number"
        value <=> amount
        relative: true
        unit: "deg"
        text_input @part(input) { key: "input"; width: 160px; height: 28px }
    }
}
"#;

const RADIAL: &str = r#"
@fret(1)
extern choice: String?
template Main {
    radial_menu {
        key: "wheel"
        width: 200px; height: 200px
        value <=> choice
        box @part(item) { key: "east"; item-key: "east" }
        box @part(item) { key: "west"; item-key: "west" }
    }
}
"#;

struct Ui {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
}

impl Ui {
    fn mount(source: &str, name: &str, value: UiValue) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let path = store.path(name);
        let _ = store.set(path, value);
        let mut base = BaseRuntime::default();
        let mount = base
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        Self {
            tree,
            store,
            base,
            mount,
        }
    }

    fn number(source: &str, value: UiValue) -> Self {
        let mut ui = Self::mount(source, "amount", value);
        ui.tree
            .layout(LayoutPass::new(ViewportMetrics::new([200.0, 60.0])));
        ui.base.sync_layout(&mut ui.tree);
        ui
    }

    fn root(&self) -> NodeId {
        self.mount.root()
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.root(), key).unwrap()
    }

    fn state(&self) -> &ControlState {
        self.base
            .state(self.base.control(self.node("number")).unwrap())
            .unwrap()
    }

    fn dispatch(&mut self, event: InputEvent) {
        let root = self.root();
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            root,
            event,
            Default::default(),
        );
    }

    fn enter_number(&mut self, text: &str) {
        let root = self.root();
        let input = self.node("input");
        assert!(self.tree.set_focus_in(root, input));
        self.tree.set_text_editing(input, true);
        self.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                KeyCode::Character("a".into()),
                self.tree.shortcut_platform().primary_modifiers(),
            ),
            repeat: false,
        });
        self.dispatch(InputEvent::TextCommit(text.into()));
        self.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
            repeat: false,
        });
    }

    fn edits(&mut self) -> Vec<UiAction> {
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect()
    }

    fn commit(&mut self, text: &str) -> (EditMode, EditKey) {
        self.enter_number(text);
        let edits = self.edits();
        let [
            UiAction::SetPath {
                phase: EditPhase::Begin,
                tx: begin,
                ..
            },
            commit @ UiAction::SetPath {
                phase: EditPhase::Commit,
                tx,
                mode,
                ..
            },
        ] = edits.as_slice()
        else {
            panic!("expected one Begin and Commit for {text:?}, got {edits:?}");
        };
        assert_eq!(begin, tx);
        (mode.clone(), self.base.edit_key_for_action(commit).unwrap())
    }
}

#[test]
fn spaced_plus_commits_relative_delta_and_settles_from_the_host() {
    let mut ui = Ui::number(NUMBER, 20.0.into());
    let (mode, key) = ui.commit("+ 2.5");
    assert_eq!(mode, EditMode::RelativeDelta(2.5));
    assert_eq!(mode.apply_to(&20.0.into()), Some(22.5.into()));
    assert_eq!(ui.state().accepted_value(), &20.0.into());
    let path = ui.store.path("amount");
    let canonical = UiValue::F64(22.0);
    assert!(ui.store.set(path, canonical.clone()));
    let revision = ui.store.revision(path).unwrap();
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        key,
        WriteOutcome::Accepted {
            canonical,
            revision
        },
    ));
    assert_eq!(ui.state().accepted_value(), &22.0.into());
    assert!(ui.state().edit_key().is_none());
}

#[test]
fn number_entry_preserves_absolute_and_existing_relative_syntax() {
    for (value, text, expected) in [
        (20.0.into(), "+2.5", EditMode::Absolute(2.5.into())),
        (20.0.into(), "-2.5", EditMode::Absolute((-2.5).into())),
        (20.0.into(), "=+ 2.5", EditMode::Absolute(2.5.into())),
        (20.0.into(), "+=2.5", EditMode::RelativeDelta(2.5)),
        (UiValue::Null, "+2.5", EditMode::RelativeDelta(2.5)),
        (UiValue::Null, "+ 2.5", EditMode::RelativeDelta(2.5)),
        (UiValue::Null, "=+2.5", EditMode::Absolute(2.5.into())),
    ] {
        let mut ui = Ui::number(NUMBER, value);
        assert_eq!(ui.commit(text).0, expected, "{text:?}");
    }
    let absolute = NUMBER.replace("relative: true", "relative: false");
    for (text, expected) in [("+ 2.5", 2.5), ("+=2.5", 22.5), ("* 1.5", 30.0)] {
        let mut ui = Ui::number(&absolute, 20.0.into());
        assert_eq!(
            ui.commit(text).0,
            EditMode::Absolute(expected.into()),
            "{text:?}"
        );
    }
}

#[test]
fn mixed_number_scale_emits_a_ratio_for_each_host_baseline() {
    let source = NUMBER
        .replace(
            "extern amount: Number?",
            "extern amount: Number?\naction scaled(Number?)",
        )
        .replace(
            "value <=> amount",
            r#"value: amount
        on change(value) => {
            if (value != null) {
                emit scaled(value)
            }
        }"#,
        );
    let mut ui = Ui::number(&source, UiValue::Null);
    ui.enter_number("* 1.5");
    let batch = ui
        .store
        .publish_frame(&mut ui.tree, [&mut ui.mount])
        .unwrap();
    let commit = batch
        .actions
        .iter()
        .find(|action| action.edit_phase() == Some(EditPhase::Commit))
        .unwrap_or_else(|| panic!("expected a scale commit, got {batch:?}"));
    let edit = commit.edit.as_ref().unwrap();
    assert!(
        batch
            .actions
            .iter()
            .filter_map(|action| action.edit.as_ref())
            .any(|begin| begin.phase == EditPhase::Begin && begin.tx == edit.tx),
        "expected a matching Begin, got {batch:?}"
    );
    let mode = &edit.mode;
    assert_eq!(*mode, EditMode::ScaleRatio(1.5));
    assert_eq!(mode.apply_to(&8.0.into()), Some(12.0.into()));
    assert_eq!(mode.apply_to(&20.0.into()), Some(30.0.into()));
    assert_eq!(mode.apply_to(&UiValue::Null), None);
    let key = ui.base.edit_key_for_action(&commit.action).unwrap();
    let revision = ui.state().revision();
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        key,
        WriteOutcome::Accepted {
            canonical: UiValue::Null,
            revision
        },
    ));
    assert_eq!(ui.state().accepted_value(), &UiValue::Null);
    assert!(ui.state().edit_key().is_none());
}

#[test]
fn angle_expression_accepts_declared_units_on_each_literal() {
    for (text, expected) in [
        ("30deg + 15deg", 45.0),
        ("(30 deg + 15deg) * 2", 90.0),
        ("(30 + 15) deg", 45.0),
    ] {
        let mut ui = Ui::number(NUMBER, 20.0.into());
        assert_eq!(
            ui.commit(text).0,
            EditMode::Absolute(expected.into()),
            "{text:?}"
        );
    }
}

#[test]
fn angle_expression_rejects_unknown_units_references_and_nonfinite_arithmetic() {
    for text in [
        "30deg + 15rad",
        "30deg + 15degdeg",
        "amount + 15deg",
        "30deg / (2 - 2)",
        "1e308deg * 10 / 10",
    ] {
        let mut ui = Ui::number(NUMBER, 20.0.into());
        ui.enter_number(text);
        assert!(
            ui.edits().iter().all(|action| !matches!(
                action,
                UiAction::SetPath {
                    phase: EditPhase::Commit,
                    ..
                }
            )),
            "{text:?}"
        );
        assert!(
            matches!(ui.state().issue(), Some(WriteIssue::Rejected(issue)) if issue.code == "invalid-number"),
            "{text:?}"
        );
        assert_eq!(ui.state().accepted_value(), &20.0.into());
    }
}

#[test]
fn host_supplied_radial_direction_commits_before_first_layout() {
    let mut ui = Ui::mount(RADIAL, "choice", UiValue::Null);
    let root = ui.root();
    let wheel = ui.node("wheel");
    assert_eq!(ui.tree.bounds(wheel).unwrap().width, 0.0);
    let radial = ui.base.control(wheel).unwrap();
    let west = ui.node("west");
    let seat = SeatId::PRIMARY;
    assert_eq!(
        ui.base
            .aim_radial_menu(&mut ui.tree, root, seat, radial, [-1.0, 0.0], 0.1),
        Some(west)
    );
    let key = ui
        .base
        .handle(
            &mut ui.tree,
            &mut ui.store,
            root,
            ControlInput {
                target: wheel,
                source: ChangeSource::Gamepad,
                seat,
                event: ControlEvent::Activate,
            },
        )
        .unwrap();
    assert!(matches!(ui.edits().as_slice(), [
        UiAction::SetPath { phase: EditPhase::Begin, tx: begin, .. },
        UiAction::SetPath { phase: EditPhase::Commit, mode: EditMode::Absolute(value), tx: commit, source_kind: ChangeSource::Gamepad, .. },
    ] if begin == commit && commit.0 == key.tx && value.as_str() == Some("west")));
    assert_eq!(ui.tree.bounds(wheel).unwrap().width, 0.0);
}
