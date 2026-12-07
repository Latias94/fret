use std::time::Duration;

use fret_base::{BaseRuntime, ControlEvent, ControlInput, WriteOutcome};
use fret_core::{
    ChangeSource, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, NodeId, PointerButton,
    PointerId, PseudoState, SeatId, UiAction, UiTree,
    input::PointerCapture,
    layout::{LayoutPass, Length, ViewportMetrics},
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

const TABS: &str = r#"
@fret(1)

state first: String = "a"
state middle: Bool = true
state disabled: Bool = false
state active: String = "b"
action close(RowKey) = "close"
action select(Value?) = "select"
template Main {
    box {
        flex-direction: "column"
        button &before { key: "before";
            value: "Before"
            width: 100px
            height: 30px
        }
        tabs &tabs { key: "tabs";
            activation: "manual"
            value: active
            on change(value) => emit select(value)
            on close(request) => emit close(request.key)
            box @part(strip) {
                height: 30px
                box &a @part(tab) { key: "a";
                    item-key: first
                    width: 80px
                    height: 30px
                }
                if (middle) {
                    box &b @part(tab) { key: "b";
                        item-key: "b"
                        width: 80px
                        height: 30px
                        disabled: disabled
                        box @part(close) {
                            id: "close-b"
                            item-key: "b"
                            width: 24px
                            height: 24px
                        }
                    }
                }
                box &c @part(tab) { key: "c";
                    item-key: "c"
                    width: 80px
                    height: 30px
                }
            }
            if (middle) {
                box &panel @part(panel) { key: "panel";
                    item-key: "b"
                    button &inside { key: "inside";
                        value: "Inside"
                        width: 100px
                        height: 30px
                    }
                }
            }
        }
        button &after { key: "after";
            value: "After"
            width: 100px
            height: 30px
        }
    }
}
"#;

struct Ui {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
    text: TextLayoutCache,
}

impl Ui {
    fn new(source: &str) -> Self {
        let blueprint = parse_blueprint(source).unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(&mut tree, &mut store, blueprint, "Main", Default::default())
            .unwrap();
        let mut ui = Self {
            tree,
            store,
            runtime,
            mount,
            text: TextLayoutCache::new(),
        };
        ui.layout();
        ui
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([640.0, 480.0])).with_text(&mut self.text, 1.0),
        );
        self.runtime.sync_layout(&mut self.tree);
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.mount.root(), key).unwrap()
    }

    fn set(&mut self, name: &str, value: UiValue) {
        let path = self
            .store
            .find_path(&self.mount.namespace().qualify(name))
            .unwrap();
        let _ = self.store.set(path, value);
        self.runtime
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
        self.layout();
    }

    fn dispatch(&mut self, input: InputEvent) {
        self.runtime.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            input,
            Default::default(),
        );
    }

    fn focus(&mut self, key: &str) {
        let target = self.node(key);
        assert!(self.tree.set_focus_in(self.mount.root(), target));
    }

    fn key(&mut self, key: KeyCode, up: bool) {
        let stroke = KeyStroke {
            key,
            modifiers: Modifiers::default(),
            physical_key: None,
        };
        self.dispatch(if up {
            InputEvent::KeyUp { stroke }
        } else {
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            }
        });
    }

    fn middle(&mut self, target: &str, up: bool) {
        self.pointer(target, PointerButton::Middle, up);
    }

    fn pointer(&mut self, target: &str, button: PointerButton, up: bool) {
        let bounds = self.tree.bounds(self.node(target)).unwrap();
        let point = [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ];
        let id = PointerId::Mouse;
        self.dispatch(if up {
            InputEvent::PointerUp { id, point, button }
        } else {
            InputEvent::PointerDown { id, point, button }
        });
    }

    fn payloads(&mut self) -> Vec<UiValue> {
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .map(|action| match action {
                UiAction::Trigger {
                    payload: Some(payload),
                    ..
                } => payload,
                unexpected => panic!("unexpected action: {unexpected:?}"),
            })
            .collect()
    }

    fn value(&self, name: &str) -> &UiValue {
        let id = self.runtime.control(self.node(name)).unwrap();
        self.runtime.state(id).unwrap().accepted_value()
    }

    fn tick(&mut self, mut millis: u64) {
        while millis > 0 {
            let frame = millis.min(50);
            self.runtime.advance(
                &mut self.tree,
                &mut self.store,
                self.runtime.frame_counter() + 1,
                Duration::from_millis(frame),
            );
            millis -= frame;
        }
    }
}

#[test]
fn tab_removal_skips_an_unavailable_successor_and_supersedes_its_receipt() {
    let source = TABS.replace("@fret(1)", "@fret(1)\nstate removed: Bool = false\nstate blocked: Bool = false").replace(
        "box &c @part(tab) { key: \"c\";\n                    item-key: \"c\"\n                    width: 80px\n                    height: 30px\n                }",
        r#"box &c @part(tab) { key: "c";
                    item-key: "c"
                    when: !removed
                    disabled: blocked
                    width: 80px
                    height: 30px
                }
                box &d @part(tab) { key: "d"; item-key: "d"; width: 80px; height: 30px }"#,
    );
    for unavailable in ["removed", "blocked"] {
        for sequential in [false, true] {
            for focused in ["b", "close-b", "inside"] {
                let mut ui = Ui::new(&source);
                ui.focus(focused);
                let stale = if sequential {
                    ui.set("middle", false.into());
                    let actions = ui
                        .store
                        .publish_frame(&mut ui.tree, [])
                        .unwrap()
                        .into_actions()
                        .collect::<Vec<_>>();
                    assert!(
                        matches!(&actions[..], [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("c"))
                    );
                    Some(ui.runtime.edit_key_for_action(&actions[0]).unwrap())
                } else {
                    let middle = ui
                        .store
                        .find_path(&ui.mount.namespace().qualify("middle"))
                        .unwrap();
                    assert!(ui.store.set(middle, false.into()));
                    None
                };
                ui.set(unavailable, true.into());
                assert_eq!(
                    ui.tree.focused(),
                    Some(ui.node("d")),
                    "{unavailable}/{sequential}/{focused}"
                );
                assert!(
                    ui.tree
                        .pseudo_state(ui.node("d"))
                        .contains(PseudoState::SELECTED)
                );
                let actions = ui
                    .store
                    .publish_frame(&mut ui.tree, [])
                    .unwrap()
                    .into_actions()
                    .collect::<Vec<_>>();
                assert!(
                    matches!(&actions[..], [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("d"))
                );
                let request = ui.runtime.edit_key_for_action(&actions[0]).unwrap();
                if let Some(stale) = stale {
                    assert!(!ui.runtime.acknowledge_write(
                        &mut ui.tree,
                        &mut ui.store,
                        stale,
                        WriteOutcome::Accepted {
                            canonical: "c".into(),
                            revision: u64::MAX
                        }
                    ));
                }
                assert!(ui.runtime.acknowledge_write(
                    &mut ui.tree,
                    &mut ui.store,
                    request,
                    WriteOutcome::Accepted {
                        canonical: "d".into(),
                        revision: u64::MAX
                    }
                ));
                assert_eq!(ui.value("tabs").as_str(), Some("d"));
                assert!(ui.payloads().is_empty());
            }
        }
    }
}

#[test]
fn tab_removal_does_not_request_fallback_when_selection_changes_or_tabs_retire() {
    let source = TABS
        .replace("@fret(1)", "@fret(1)\nstate alive: Bool = true")
        .replace(
            "tabs &tabs { key: \"tabs\";",
            "if (alive) { tabs &tabs { key: \"tabs\";",
        )
        .replace(
            "button &after { key: \"after\";",
            "}\n        button &after { key: \"after\";",
        );
    for (path, value) in [("active", "a".into()), ("alive", false.into())] {
        let mut ui = Ui::new(&source);
        let middle = ui
            .store
            .find_path(&ui.mount.namespace().qualify("middle"))
            .unwrap();
        assert!(ui.store.set(middle, false.into()));
        ui.set(path, value);
        assert!(
            ui.store
                .publish_frame(&mut ui.tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        if path == "active" {
            assert_eq!(ui.value("tabs").as_str(), Some("a"));
        } else {
            assert!(ui.tree.find_by_key(ui.mount.root(), "tabs").is_none());
        }
    }
}

#[test]
fn middle_click_uses_hit_targets_even_under_a_primary_capture() {
    let source = TABS.replace(
        "box &a @part(tab) { key: \"a\";",
        "box &a @part(tab) { key: \"a\"; closable: true;",
    );
    let mut ui = Ui::new(&source);
    let first = ui.node("a");
    ui.pointer("a", PointerButton::Primary, false);
    assert_eq!(
        ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
        first
    );
    ui.middle("b", false);
    ui.middle("b", true);
    assert_eq!(ui.payloads(), [UiValue::from("b")]);
}

#[test]
fn middle_click_cannot_close_a_tab_during_explicit_primary_capture() {
    let source = TABS.replace(
        "box &a @part(tab) { key: \"a\";",
        "box &a @part(tab) { key: \"a\"; closable: true;",
    );
    let mut ui = Ui::new(&source);
    let first = ui.node("a");
    ui.pointer("a", PointerButton::Primary, false);
    let capture = PointerCapture {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        target: first,
        pointer_lock: false,
        cancel_on_escape: false,
    };
    assert!(ui.tree.capture_pointer(capture));
    ui.middle("b", false);
    ui.middle("b", true);
    assert!(ui.payloads().is_empty());
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_some());
    ui.pointer("a", PointerButton::Primary, true);
    ui.middle("b", false);
    ui.middle("b", true);
    assert_eq!(ui.payloads(), [UiValue::from("b")]);
}

#[test]
fn read_only_and_lost_focus_revoke_armed_button_gestures() {
    let mut ui = Ui::new(
        r#"
@fret(1)

state locked: Bool = false
action press() = "press"
template Main {
    box {
        base_button {
            box &button @part(trigger) { key: "button";
                on press => emit press()
                read-only: locked
                width: 100px
                height: 40px
            }
        }
        hold_button {
            hold-duration: 100ms
            box &hold @part(trigger) { key: "hold";
                on press => emit press()
                read-only: locked
                width: 100px
                height: 40px
            }
        }
    }
}
"#,
    );
    ui.focus("button");
    ui.key(KeyCode::Space, false);
    ui.set("locked", true.into());
    ui.key(KeyCode::Space, true);
    assert!(ui.payloads().is_empty());
    ui.set("locked", false.into());
    ui.pointer("hold", PointerButton::Primary, false);
    ui.tick(50);
    ui.set("locked", true.into());
    ui.tick(100);
    ui.pointer("hold", PointerButton::Primary, true);
    assert_eq!(
        ui.tree.state_attr(ui.node("hold"), "data-progress"),
        Some("0")
    );
    assert!(ui.payloads().is_empty());

    let target = ui.node("hold");
    let activate = |ui: &mut Ui| {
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
        )
    };
    assert!(activate(&mut ui).is_none());
    ui.set("locked", false.into());
    ui.focus("button");
    assert!(activate(&mut ui).is_none());
    assert_eq!(ui.tree.focused(), Some(target));
    ui.tick(100);
    assert_eq!(ui.tree.state_attr(target, "data-state"), Some("ready"));
    ui.focus("button");
    ui.layout();
    assert_eq!(ui.tree.state_attr(target, "data-progress"), Some("0"));
    assert!(activate(&mut ui).is_none());
    assert!(ui.payloads().is_empty());
}

#[test]
fn indicator_preserves_authored_thickness_and_insets_in_both_orientations() {
    let mut ui = Ui::new(
        r#"
@fret(1)

state axis: String = "horizontal"
template Main {
    tabs &tabs { key: "tabs";
        orientation: axis
        default-value: "b"
        box @part(strip) {
            flex-direction: axis == "horizontal" ? "row" : "column"
            width: 180px
            height: 96px
            padding: 5px
            box @part(tab) {
                item-key: "a"
                width: 52px
                height: 28px
            }
            box @part(tab) {
                item-key: "b"
                width: 52px
                height: 28px
            }
            box &marker @part(indicator) { key: "marker";
                position: "absolute"
                width: axis == "vertical" ? 2 : 0
                height: axis == "horizontal" ? 2 : 0
                inset-left: axis == "vertical" ? 3 : 0
                inset-top: axis == "horizontal" ? 4 : 0
            }
        }
    }
}
"#,
    );
    let marker = ui.node("marker");
    for axis in ["horizontal", "vertical", "horizontal"] {
        ui.set("axis", axis.into());
        let style = ui.tree.style(marker).unwrap();
        if axis == "horizontal" {
            assert_eq!(style.width, Length::Px(52.0));
            assert_eq!(style.height, Length::Px(2.0));
            assert_eq!(style.inset.top, Length::Px(4.0));
            assert!(matches!(style.inset.left, Some(Length::Px(px)) if px > 0.0));
        } else {
            assert_eq!(style.width, Length::Px(2.0));
            assert_eq!(style.height, Length::Px(28.0));
            assert_eq!(style.inset.left, Some(Length::Px(3.0)));
            assert!(matches!(style.inset.top, Length::Px(px) if px > 0.0));
        }
    }
}

#[test]
fn middle_release_uses_the_pressed_logical_key() {
    let mut ui = Ui::new(TABS);
    let node = ui.node("a");
    ui.middle("a", false);
    ui.set("first", UiValue::from("renamed"));
    assert_eq!(ui.node("a"), node);
    ui.middle("a", true);
    assert!(ui.payloads().is_empty());
    ui.middle("a", false);
    ui.middle("a", true);
    assert_eq!(ui.payloads(), [UiValue::from("renamed")]);
}

#[test]
fn removing_the_active_tab_recovers_from_header_close_and_panel_focus() {
    for focus in ["b", "close-b", "inside"] {
        let mut ui = Ui::new(TABS);
        ui.focus(focus);
        ui.set("middle", UiValue::Bool(false));
        assert_eq!(ui.tree.focused(), Some(ui.node("c")), "{focus}");
        assert!(
            ui.tree
                .pseudo_state(ui.node("c"))
                .contains(PseudoState::SELECTED)
        );
        assert_eq!(ui.payloads(), [UiValue::from("c")]);
        ui.set("first", UiValue::from("renamed"));
        assert!(ui.payloads().is_empty());
    }
}

#[test]
fn roving_headers_are_accessible_and_close_is_out_of_tab_order() {
    let mut ui = Ui::new(TABS);
    let root = ui.mount.root();
    let node = ui.node("c");
    assert!(ui.tree.set_accessibility_focus(root, node));
    ui.focus("b");
    ui.key(KeyCode::Delete, false);
    assert_eq!(ui.payloads(), [UiValue::from("b")]);
    ui.key(KeyCode::Tab, false);
    assert_eq!(ui.tree.focused(), Some(ui.node("inside")));
}

const CHOICES: &str = r#"
@fret(1)

state multiple: Bool = true
state switch_value: Bool = true
state radio_value: String = "first"
state locked: Bool = true
action press(String) = "press"
template Main {
    box {
        flex-direction: "column"
        width: 440px
        base_button &button { key: "button";
            on press => emit press("button")
            box &button_hit @part(trigger) { key: "button_hit";
                width: 120px
                height: 24px
            }
        }
        hold_button &hold { key: "hold";
            on press => emit press("hold")
            hold-duration: 60ms
            box &hold_hit @part(trigger) { key: "hold_hit";
                width: 120px
                height: 24px
                box &hold_icon { key: "hold_icon";
                    width: 18px
                    height: 18px
                }
            }
        }
        accordion &fold { key: "fold";
            multiple: multiple
            collapsible: false
            reveal-duration: 0
            box &first_fold @part(trigger) { key: "first_fold";
                item-key: "first"
                width: 120px
                height: 22px
            }
            box &first_contents @part(content) { key: "first_contents";
                item-key: "first"
                width: 120px
                height: 22px
            }
            box &second_fold @part(trigger) { key: "second_fold";
                item-key: "second"
                width: 120px
                height: 22px
            }
            box &second_contents @part(content) { key: "second_contents";
                item-key: "second"
                width: 120px
                height: 22px
            }
        }
        switch &switch { key: "switch";
            value: switch_value
            box &switch_hit @part(trigger) { key: "switch_hit";
                width: 120px
                height: 24px
            }
        }
        checkbox_group &checks { key: "checks";
            box &checks_hit @part(trigger) { key: "checks_hit";
                width: 120px
                height: 24px
            }
            box &check_first @part(item) { key: "check_first";
                item-key: "first"
                width: 120px
                height: 24px
            }
            box &check_second @part(item) { key: "check_second";
                item-key: "second"
                width: 120px
                height: 24px
            }
            box &check_third @part(item) { key: "check_third";
                item-key: "third"
                read-only: locked
                width: 120px
                height: 24px
            }
        }
        button &before_radio { key: "before_radio";
            value: "Before radio"
            width: 120px
            height: 24px
        }
        radio_group &radios { key: "radios";
            value: radio_value
            activation: "manual"
            box &radio_first @part(item) { key: "radio_first";
                item-key: "first"
                width: 120px
                height: 24px
            }
            box &radio_second @part(item) { key: "radio_second";
                item-key: "second"
                width: 120px
                height: 24px
            }
        }
        button &after_radio { key: "after_radio";
            value: "After radio"
            width: 120px
            height: 24px
        }
    }
}
"#;

#[test]
fn button_space_releases_once_and_hold_owns_a_press_on_a_child() {
    let mut ui = Ui::new(CHOICES);
    ui.focus("button_hit");
    ui.key(KeyCode::Space, false);
    assert!(ui.payloads().is_empty());
    ui.key(KeyCode::Space, true);
    assert_eq!(ui.payloads(), [UiValue::from("button")]);

    ui.pointer("hold_icon", PointerButton::Primary, false);
    ui.tick(59);
    assert!(ui.payloads().is_empty());
    ui.focus("after_radio");
    ui.tick(1);
    assert!(ui.payloads().is_empty());
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    ui.pointer("hold_icon", PointerButton::Primary, true);

    ui.pointer("hold_icon", PointerButton::Primary, false);
    ui.tick(60);
    assert_eq!(ui.payloads(), [UiValue::from("hold")]);
    ui.tick(60);
    ui.pointer("hold_icon", PointerButton::Primary, true);
    assert!(ui.payloads().is_empty());
}

#[test]
fn rebound_press_actions_cancel_armed_space_and_hold_gestures() {
    let source = r#"
@fret(1)
state button_action: Action<String> = button_press
state hold_action: Action<String> = hold_press
state delay: Duration = 60ms
action button_press(String)
action hold_press(String)
action replacement(String)
template Main {
    box {
        flex-direction: "column"
        width: 440px
        base_button &button { key: "button";
            box &button_hit @part(trigger) { key: "button_hit"; width: 120px; height: 24px }
        }
        hold_button &hold { key: "hold";
            hold-duration: delay
            box &hold_hit @part(trigger) { key: "hold_hit";
                width: 120px
                height: 24px
                box &hold_icon { key: "hold_icon"; width: 18px; height: 18px }
            }
        }
    }
}
"#;
    for on_trigger in [false, true] {
        let (button_owner, hold_owner) = if on_trigger {
            ("key: \"button_hit\";", "key: \"hold_hit\";")
        } else {
            ("key: \"button\";", "key: \"hold\";")
        };
        let source = source
            .replace(
                button_owner,
                &format!("{button_owner} on press => emit (button_action)(\"button\");"),
            )
            .replace(
                hold_owner,
                &format!("{hold_owner} on press => emit (hold_action)(\"hold\");"),
            );
        let mut ui = Ui::new(&source);
        let button = ui.node("button_hit");
        ui.focus("button_hit");
        ui.key(KeyCode::Space, false);
        ui.set("button_action", "replacement".into());
        assert_eq!(ui.node("button_hit"), button);
        ui.key(KeyCode::Space, true);
        assert!(ui.payloads().is_empty());
        ui.key(KeyCode::Space, false);
        ui.key(KeyCode::Space, true);
        let assert_replacement = |ui: &mut Ui, expected: &str| {
            let actions = ui
                .store
                .publish_frame(&mut ui.tree, [])
                .unwrap()
                .into_actions()
                .collect::<Vec<_>>();
            assert!(
                matches!(
                    actions.as_slice(),
                    [UiAction::Trigger { action, payload: Some(payload), .. }]
                        if ui.store.action_interner().resolve(*action) == Some("replacement")
                            && payload.as_str() == Some(expected)
                ),
                "{actions:?}"
            );
        };
        assert_replacement(&mut ui, "button");
        for (path, value) in [
            ("hold_action", "replacement".into()),
            ("delay", 100.0.into()),
        ] {
            ui.pointer("hold_icon", PointerButton::Primary, false);
            ui.tick(30);
            ui.set(path, value);
            assert_eq!(
                ui.tree.state_attr(ui.node("hold_hit"), "data-progress"),
                Some("0")
            );
            ui.tick(200);
            ui.pointer("hold_icon", PointerButton::Primary, true);
            assert!(ui.payloads().is_empty());
        }
        ui.pointer("hold_icon", PointerButton::Primary, false);
        ui.tick(100);
        assert_replacement(&mut ui, "hold");
    }
}

#[test]
fn invalid_group_values_are_rejected_before_writes_or_receipts() {
    let mut ui = Ui::new(
        r#"
@fret(1)

state picks: String = "a"
state opened: Value = null
action change(Value) = "change"
template Main {
    box {
        toggle_group &group { key: "group";
            value <=> picks
            allow-empty: false
            box &choice @part(item) { key: "choice";
                item-key: "a"
                width: 100px
                height: 30px
            }
            box @part(item) {
                item-key: "b"
                width: 100px
                height: 30px
            }
        }
        accordion &fold { key: "fold";
            value: opened
            on change(value) => emit change(value)
            multiple: true
            box &reveal @part(trigger) { key: "reveal";
                item-key: "a"
                width: 100px
                height: 30px
            }
            box @part(content) {
                item-key: "a"
                width: 100px
                height: 30px
            }
        }
    }
}
"#,
    );
    let handle = |ui: &mut Ui, node, event| {
        ui.runtime.handle(
            &mut ui.tree,
            &mut ui.store,
            ui.mount.root(),
            ControlInput {
                target: node,
                seat: SeatId::PRIMARY,
                source: ChangeSource::Programmatic,
                event,
            },
        )
    };
    let choice = ui.node("choice");
    for value in [UiValue::Null, "unknown".into()] {
        assert!(handle(&mut ui, choice, ControlEvent::Commit(value)).is_none());
        assert_eq!(ui.value("group").as_str(), Some("a"));
        assert!(ui.payloads().is_empty());
    }
    let reveal = ui.node("reveal");
    let key = handle(&mut ui, reveal, ControlEvent::Activate).unwrap();
    let canonical = UiValue::from(vec!["a".into()]);
    assert_eq!(ui.payloads(), std::slice::from_ref(&canonical));
    assert!(!ui.runtime.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        key,
        WriteOutcome::Accepted {
            canonical: vec!["a".into(), "a".into()].into(),
            revision: u64::MAX,
        }
    ));
    assert!(ui.runtime.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        key,
        WriteOutcome::Accepted {
            canonical: canonical.clone(),
            revision: u64::MAX,
        }
    ));
    assert_eq!(ui.value("fold"), &canonical);
}

#[test]
fn radio_group_rejects_null_at_the_row_key_request_boundary() {
    let mut ui = Ui::new(
        r#"
@fret(1)
action select(RowKey)
template Main {
    radio_group &group { key: "group"
        value: "a"
        on change(value) => emit select(value)
        box @part(item) { key: "a" }
        box @part(item) { key: "b" }
    }
}
"#,
    );
    let target = ui.node("b");
    let handle = |ui: &mut Ui, event| {
        ui.runtime.handle(
            &mut ui.tree,
            &mut ui.store,
            ui.mount.root(),
            ControlInput {
                target,
                source: ChangeSource::Keyboard,
                seat: SeatId::PRIMARY,
                event,
            },
        )
    };
    assert!(handle(&mut ui, ControlEvent::Commit(UiValue::Null)).is_none());
    assert!(ui.payloads().is_empty());
    assert!(handle(&mut ui, ControlEvent::Activate).is_some());
    assert_eq!(ui.payloads(), [UiValue::from("b")]);
}

#[test]
fn accordion_pairs_and_toggles_numeric_and_string_keys_independently() {
    let source = r#"
@fret(1)
state opened: Value = 7
action change(Value?) = "change"
template Main {
    accordion &fold {
        key: "fold"
        value: opened
        on change(value) => emit change(value)
        multiple: false
        reveal-duration: 0
        box @part(trigger) { key: "numeric-trigger"; item-key: 7 }
        box @part(trigger) { key: "string-trigger"; item-key: "7" }
        box @part(content) { key: "numeric-content"; item-key: 7 }
        box @part(content) { key: "string-content"; item-key: "7" }
    }
}
"#;
    let numeric = UiValue::I64(7);
    let string = UiValue::from("7");
    for (source, last_trigger, changes) in [
        (
            source.to_owned(),
            "numeric-trigger",
            [string.clone(), numeric.clone(), UiValue::Null],
        ),
        (
            source.replace("multiple: false", "multiple: true"),
            "string-trigger",
            [
                vec![numeric.clone(), string.clone()].into(),
                vec![string.clone()].into(),
                Vec::<UiValue>::new().into(),
            ],
        ),
    ] {
        let mut ui = Ui::new(&source);
        for (trigger, content, open) in [
            ("numeric-trigger", "numeric-content", true),
            ("string-trigger", "string-content", false),
        ] {
            let trigger = ui.node(trigger);
            let content = ui.node(content);
            assert_eq!(ui.tree.semantic_node(trigger).unwrap().controls, [content]);
            assert!(
                ui.tree
                    .semantic_node(content)
                    .unwrap()
                    .labelled_by_targets()
                    .eq([trigger])
            );
            assert_eq!(
                ui.tree.pseudo_state(content).contains(PseudoState::OPEN),
                open
            );
        }
        for (index, (trigger, expected)) in ["string-trigger", "numeric-trigger", last_trigger]
            .into_iter()
            .zip(changes)
            .enumerate()
        {
            let target = ui.node(trigger);
            let key = ui
                .runtime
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
                .unwrap();
            assert_eq!(ui.payloads(), std::slice::from_ref(&expected));
            assert!(ui.runtime.acknowledge_write(
                &mut ui.tree,
                &mut ui.store,
                key,
                WriteOutcome::Accepted {
                    canonical: expected,
                    revision: 10 + index as u64,
                },
            ));
        }
    }
}

#[test]
fn disclosure_normalizes_mode_and_keeps_its_only_trigger_focusable() {
    let mut ui = Ui::new(CHOICES);
    for target in ["first_fold", "second_fold"] {
        ui.focus(target);
        ui.key(KeyCode::Enter, false);
    }
    assert_eq!(ui.value("fold").as_list().unwrap().len(), 2);
    ui.set("multiple", false.into());
    let selected = ui.value("fold").as_str().unwrap().to_owned();
    let target = format!("{selected}_fold");
    ui.focus(&target);
    ui.key(KeyCode::Space, false);
    assert_eq!(ui.value("fold").as_str(), Some(selected.as_str()));
    assert!(
        ui.tree
            .pseudo_state(ui.node(&target))
            .contains(PseudoState::OPEN)
    );
}

#[test]
fn a_content_shrink_does_not_change_the_first_closing_frame() {
    let mut ui = Ui::new(
        r#"
        @fret(1)

        state open: Bool = true
        state extra: Bool = false
        template Main {
            collapsible {
                open: open
                reveal-duration: 100
                flex-direction: "column"
                box @part(trigger) {
                    width: 120px
                    height: 24px
                }
                box &panel @part(content) { key: "panel";
                    width: 120px
                    flex-direction: "column"
                    box {
                        height: 20px
                    }
                    if (open) {
                        box {
                            height: 80px
                        }
                        if (extra) {
                            box { height: 80px }
                        }
                    }
                }
            }
        }
        "#,
    );
    let panel = ui.node("panel");
    let height = |ui: &Ui| ui.tree.bounds(panel).unwrap().height;
    assert_eq!(height(&ui), 100.0);
    ui.set("open", false.into());
    assert!((height(&ui) - 100.0).abs() < 0.01);
    ui.tick(50);
    ui.layout();
    assert!((height(&ui) - 12.5).abs() < 1.0);
    let closing_height = height(&ui);
    ui.set("open", true.into());
    assert_eq!(height(&ui), closing_height);
    ui.set("extra", true.into());
    ui.tick(25);
    ui.layout();
    assert!(height(&ui) > 150.0 && height(&ui) < 180.0);
    ui.tick(24);
    ui.layout();
    assert!((height(&ui) - 180.0).abs() < 1.0);
    ui.tick(1);
    ui.layout();
    assert_eq!(height(&ui), 180.0);
}

#[test]
fn switch_and_check_parent_project_only_canonical_editable_values() {
    let mut ui = Ui::new(CHOICES);
    for invalid in [UiValue::Null, UiValue::from("mixed")] {
        ui.set("switch_value", invalid);
        assert_eq!(ui.value("switch"), &UiValue::Bool(true));
        assert!(
            !ui.tree
                .pseudo_state(ui.node("switch_hit"))
                .contains(PseudoState::INDETERMINATE)
        );
    }
    let parent = ui.node("checks_hit");
    ui.focus("check_first");
    ui.key(KeyCode::Space, false);
    ui.key(KeyCode::Space, true);
    assert!(
        ui.tree
            .pseudo_state(parent)
            .contains(PseudoState::INDETERMINATE)
    );
    ui.focus("checks_hit");
    ui.key(KeyCode::Enter, false);
    assert!(
        ui.tree
            .pseudo_state(parent)
            .contains(PseudoState::INDETERMINATE)
    );
    ui.key(KeyCode::Space, false);
    ui.key(KeyCode::Space, true);
    assert!(ui.tree.pseudo_state(parent).contains(PseudoState::CHECKED));
    assert!(
        !ui.tree
            .pseudo_state(ui.node("check_third"))
            .contains(PseudoState::CHECKED)
    );
    assert!(
        !ui.tree
            .pseudo_state(ui.node("checks"))
            .intersects(PseudoState::CHECKED | PseudoState::INDETERMINATE)
    );
}

#[test]
fn manual_radio_reenters_at_the_latest_external_selection() {
    let mut ui = Ui::new(CHOICES);
    ui.focus("radio_first");
    ui.key(KeyCode::Arrow(NavDirection::Right), false);
    assert_eq!(ui.tree.focused(), Some(ui.node("radio_second")));
    assert_eq!(ui.value("radios").as_str(), Some("first"));
    ui.focus("radio_first");
    ui.set("radio_value", "second".into());
    assert_eq!(ui.tree.focused(), Some(ui.node("radio_first")));
    ui.focus("before_radio");
    ui.key(KeyCode::Tab, false);
    assert_eq!(ui.tree.focused(), Some(ui.node("radio_second")));
}

#[derive(Clone, Copy, Debug)]
enum UiOp {
    Press,
    Release,
    Rebind(bool),
    Cancel,
    DisableMiddle(bool),
    FocusMiddle,
    RemoveMiddle,
}

fn replay_tabs(ops: &[UiOp]) -> Result<(), &'static str> {
    let mut ui = Ui::new(TABS);
    let mut key = "a";
    let mut pressed = false;
    let mut middle = true;
    let mut disabled = false;
    for &op in ops {
        let expected = match op {
            UiOp::Press => {
                ui.middle("a", false);
                pressed = true;
                None
            }
            UiOp::Release => {
                ui.middle("a", true);
                std::mem::take(&mut pressed).then_some(key)
            }
            UiOp::Rebind(alternate) => {
                let next = if alternate { "alternate" } else { "a" };
                pressed &= next == key;
                key = next;
                ui.set("first", key.into());
                None
            }
            UiOp::Cancel => {
                ui.dispatch(InputEvent::PointerCancel {
                    id: PointerId::Mouse,
                });
                pressed = false;
                None
            }
            UiOp::DisableMiddle(next) => {
                let focused = middle && ui.tree.focused() == Some(ui.node("b"));
                ui.set("disabled", next.into());
                if focused && next && ui.tree.focused() != Some(ui.node("c")) {
                    return Err("disable did not recover to the successor");
                }
                disabled = next;
                None
            }
            UiOp::FocusMiddle => {
                if middle && !disabled {
                    ui.focus("b");
                }
                None
            }
            UiOp::RemoveMiddle => {
                let focused = middle && ui.tree.focused() == Some(ui.node("b"));
                ui.set("middle", false.into());
                if focused && ui.tree.focused() != Some(ui.node("c")) {
                    return Err("removal did not recover to the successor");
                }
                std::mem::replace(&mut middle, false).then_some("c")
            }
        };
        if ui
            .payloads()
            .into_iter()
            .ne(expected.into_iter().map(UiValue::from))
        {
            return Err("unexpected action or logical key");
        }
    }
    Ok(())
}

#[test]
fn tab_input_sequences_keep_press_keys_and_focus_after_mutations() {
    check_sequences(replay_tabs, |sample| match (sample >> 14) % 7 {
        0 => UiOp::Press,
        1 => UiOp::Release,
        2 => UiOp::Rebind(sample & 1 == 0),
        3 => UiOp::Cancel,
        4 => UiOp::DisableMiddle(sample & 1 == 0),
        5 => UiOp::FocusMiddle,
        _ => UiOp::RemoveMiddle,
    });
}

fn check_sequences<Op: Clone + std::fmt::Debug>(
    replay: impl Fn(&[Op]) -> Result<(), &'static str>,
    operation: impl Fn(u32) -> Op,
) {
    for seed in 0..12_u32 {
        let mut random = seed;
        let ops: Vec<_> = (0..28)
            .map(|_| {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                operation(random)
            })
            .collect();
        if let Err(error) = replay(&ops) {
            let mut minimal = ops;
            let mut index = 0;
            while index < minimal.len() {
                let mut candidate = minimal.clone();
                candidate.remove(index);
                if replay(&candidate) == Err(error) {
                    minimal = candidate;
                    index = 0;
                } else {
                    index += 1;
                }
            }
            panic!("{error}: {minimal:?}");
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum ChoiceUiOp {
    SetMultiple(bool),
    ToggleSection(bool),
    HoldStart,
    HoldCancel,
    HoldTick(u64),
    SetSwitch(Option<bool>),
    ToggleMember(usize),
    SetReadOnly(bool),
    ToggleCheckParent,
    SelectRadio(bool),
    ReenterRadio,
}

fn replay_choices(ops: &[ChoiceUiOp]) -> Result<(), &'static str> {
    let mut ui = Ui::new(CHOICES);
    let mut multiple = true;
    let mut hold = None;
    let mut switch = true;
    let mut read_only = true;
    let mut checked = [false; 3];
    let mut radio = "radio_first";
    let members = ["check_first", "check_second", "check_third"];
    for &operation in ops {
        let mut expected_press = None;
        match operation {
            ChoiceUiOp::SetMultiple(next) => {
                multiple = next;
                ui.set("multiple", next.into());
            }
            ChoiceUiOp::ToggleSection(first) => {
                let (key, trigger) = if first {
                    ("first", "first_fold")
                } else {
                    ("second", "second_fold")
                };
                ui.focus(trigger);
                ui.key(KeyCode::Enter, false);
                hold = None;
                if !multiple && ui.value("fold").as_str() != Some(key) {
                    return Err("a single non-collapsible section must remain open");
                }
            }
            ChoiceUiOp::HoldStart if hold.is_none() => {
                ui.pointer("hold_icon", PointerButton::Primary, false);
                hold = Some(0);
            }
            ChoiceUiOp::HoldStart => {}
            ChoiceUiOp::HoldCancel => {
                ui.dispatch(InputEvent::PointerCancel {
                    id: PointerId::Mouse,
                });
                hold = None;
                if ui.tree.pointer_capture(PointerId::Mouse).is_some() {
                    return Err("cancelled hold kept pointer capture");
                }
            }
            ChoiceUiOp::HoldTick(delta) => {
                ui.tick(delta);
                if let Some(elapsed) = &mut hold {
                    if *elapsed < 60 && *elapsed + delta >= 60 {
                        expected_press = Some(UiValue::from("hold"));
                    }
                    *elapsed += delta;
                }
            }
            ChoiceUiOp::SetSwitch(next) => {
                ui.set("switch_value", next.map_or(UiValue::Null, UiValue::Bool));
                switch = next.unwrap_or(switch);
            }
            ChoiceUiOp::ToggleMember(index) => {
                ui.focus(members[index]);
                ui.key(KeyCode::Space, false);
                ui.key(KeyCode::Space, true);
                hold = None;
                if index < 2 || !read_only {
                    checked[index] = !checked[index];
                }
            }
            ChoiceUiOp::SetReadOnly(next) => {
                ui.set("locked", next.into());
                read_only = next;
            }
            ChoiceUiOp::ToggleCheckParent => {
                ui.focus("checks_hit");
                ui.key(KeyCode::Space, false);
                ui.key(KeyCode::Space, true);
                hold = None;
                let writable = &mut checked[..if read_only { 2 } else { 3 }];
                let next = !writable.iter().all(|checked| *checked);
                writable.fill(next);
            }
            ChoiceUiOp::SelectRadio(first) => {
                let key = if first { "first" } else { "second" };
                radio = if first { "radio_first" } else { "radio_second" };
                ui.set("radio_value", key.into());
            }
            ChoiceUiOp::ReenterRadio => {
                ui.focus("before_radio");
                ui.key(KeyCode::Tab, false);
                hold = None;
                if ui.tree.focused() != Some(ui.node(radio)) {
                    return Err("radio did not reenter at the controlled selection");
                }
            }
        }
        if ui.payloads().into_iter().ne(expected_press) {
            return Err("hold fired at the wrong time");
        }
        let fold = ui.value("fold");
        for (key, trigger) in [("first", "first_fold"), ("second", "second_fold")] {
            let open = if multiple {
                fold.as_list()
                    .ok_or("multi accordion did not produce a list")?
                    .iter()
                    .any(|value| value.as_str() == Some(key))
            } else {
                fold.as_str() == Some(key)
            };
            if ui
                .tree
                .pseudo_state(ui.node(trigger))
                .contains(PseudoState::OPEN)
                != open
            {
                return Err("accordion trigger disagrees with the accepted value");
            }
        }
        if ui.value("switch").as_bool() != Some(switch) {
            return Err("switch accepted an invalid value");
        }
        let parent = ui.tree.pseudo_state(ui.node("checks_hit"));
        let writable = &checked[..if read_only { 2 } else { 3 }];
        let all = writable.iter().all(|checked| *checked);
        let any = writable.iter().any(|checked| *checked);
        if parent.contains(PseudoState::CHECKED) != all
            || parent.contains(PseudoState::INDETERMINATE) != (any && !all)
            || members.into_iter().zip(checked).any(|(member, checked)| {
                ui.tree
                    .pseudo_state(ui.node(member))
                    .contains(PseudoState::CHECKED)
                    != checked
            })
        {
            return Err("checkbox group lost a protected value or aggregated the wrong members");
        }
    }
    Ok(())
}

#[test]
fn choice_input_sequences_keep_accepted_state_and_cancel_holds() {
    check_sequences(replay_choices, |sample| {
        let bit = sample & 1 == 0;
        match (sample >> 14) % 13 {
            0 => ChoiceUiOp::SetMultiple(bit),
            1 => ChoiceUiOp::ToggleSection(bit),
            2 => ChoiceUiOp::HoldStart,
            3 => ChoiceUiOp::HoldCancel,
            4 => ChoiceUiOp::HoldTick(59),
            5 => ChoiceUiOp::HoldTick(1),
            6 => ChoiceUiOp::SetSwitch(None),
            7 => ChoiceUiOp::SetSwitch(Some(bit)),
            8 => ChoiceUiOp::ToggleMember((sample >> 4) as usize % 3),
            9 => ChoiceUiOp::SetReadOnly(bit),
            10 => ChoiceUiOp::ToggleCheckParent,
            11 => ChoiceUiOp::SelectRadio(bit),
            _ => ChoiceUiOp::ReenterRadio,
        }
    });
}
