use fret_base::{Collection, EditKey, WriteIssue, WriteOutcome, WriteRejection};
use fret_core::{
    ChangeSource, EditMode, EditPhase, FrameClockSample, InputEvent, KeyCode, KeyStroke,
    NavDirection, NodeKind, OccupantId, PseudoState, SeatId, TransactionId, UiAction, Utf16Range,
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole},
};
use fret_data::{UiValue, frame::SettlementOutcome};

use super::Scene;

fn mount(kind: &str, properties: &str, selected: Option<&str>) -> Scene {
    let opener = if kind == "select" {
        "button @part(trigger)"
    } else {
        "text_input @part(input)"
    };
    let source = format!(
        r#"@fret(1)
extern selected: String?
extern shown: Bool
extern disable_birch: Bool
template Main {{
    col {{
        {kind} {{
            key: "collection"; width: 200px
            value <=> selected
            {properties}
            {opener} {{ key: "opener"; width: 200px; height: 24px }}
            col @part(content) {{
                text("Disabled first") @part(option) {{ key: "first"; disabled: true; height: 24px }}
                text("Aster") @part(option) {{ key: "aster"; height: 24px }}
                text("Birch") @part(option) {{ key: "birch"; disabled: disable_birch; height: 24px }}
                text("Cedar") @part(option) {{ key: "cedar"; height: 24px }}
                text("Disabled last") @part(option) {{ key: "last"; disabled: true; height: 24px }}
            }}
        }}
        button("Outside") {{ key: "outside"; width: 200px; height: 24px }}
    }}
}}
"#
    );
    let mut values = vec![("shown", false.into()), ("disable_birch", false.into())];
    if let Some(selected) = selected {
        values.push(("selected", selected.into()));
    }
    let mut scene = Scene::new(&source, &values);
    focus(&mut scene, "opener");
    advance(&mut scene, 1);
    scene
}

fn focus(scene: &mut Scene, key: &str) {
    let node = scene.node(key);
    assert!(scene.tree.set_focus_in(scene.mount.root(), node));
}

fn advance(scene: &mut Scene, frame: u64) {
    scene.base.advance_with_timer_clock(
        &mut scene.tree,
        &mut scene.store,
        FrameClockSample {
            frame_epoch: frame,
            dt_seconds: 0.0,
            monotonic_ns: frame * 16_000_000,
        },
    );
}

fn press(scene: &mut Scene, key: KeyCode) {
    let stroke = KeyStroke::logical(key, Default::default());
    assert!(
        scene
            .send(InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            })
            .consumed
    );
    scene.send(InputEvent::KeyUp { stroke });
}

fn flush(scene: &mut Scene) {
    scene
        .base
        .flush(&mut scene.tree, &mut scene.store, &mut scene.mount)
        .unwrap();
    scene.layout();
}

fn actions(scene: &mut Scene) -> Vec<UiAction> {
    scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect()
}

fn collection(scene: &Scene) -> &Collection {
    scene
        .base
        .collection(scene.base.control(scene.node("collection")).unwrap())
        .unwrap()
}

fn assert_active(scene: &Scene, expected: Option<&str>) {
    assert_eq!(
        collection(scene).open_state(&scene.tree).presented,
        expected.is_some()
    );
    let opener = scene.node("opener");
    assert_eq!(scene.tree.focused(), Some(opener));
    let semantics = scene.tree.semantic_node(opener).unwrap();
    assert_eq!(
        semantics.flags.contains(SemanticsFlags::EXPANDED),
        expected.is_some()
    );
    assert_eq!(
        semantics.active_descendant,
        expected.map(|key| scene.node(key))
    );
}

fn assert_option(scene: &Scene, key: &str, selected: bool, disabled: bool) {
    let node = scene.node(key);
    let option = scene.tree.semantic_node(node).unwrap();
    assert_eq!(option.role, SemanticsRole::Option);
    assert_eq!(option.flags.contains(SemanticsFlags::SELECTED), selected);
    assert_eq!(option.flags.contains(SemanticsFlags::DISABLED), disabled);
    assert_eq!(
        option.actions.contains(SemanticsActions::ACTIVATE),
        !disabled
    );
    assert_eq!(
        scene
            .tree
            .pseudo_state(node)
            .contains(PseudoState::SELECTED),
        selected
    );
    assert_eq!(
        scene.tree.state_attr(node, "data-selected"),
        Some(if selected { "true" } else { "false" })
    );
}

fn selection_edit(scene: &mut Scene, expected: &str) -> EditKey {
    selection_edit_from(scene, expected, ChangeSource::Keyboard)
}

fn selection_edit_from(scene: &mut Scene, expected: &str, source: ChangeSource) -> EditKey {
    let actions = actions(scene);
    let [
        UiAction::SetPath {
            phase: EditPhase::Begin,
            path: begin_path,
            tx: begin,
            ..
        },
        commit @ UiAction::SetPath {
            phase: EditPhase::Commit,
            path,
            tx,
            mode: EditMode::Absolute(value),
            seat: SeatId::PRIMARY,
            source_kind,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one selection transaction, got {actions:?}");
    };
    assert_eq!(begin, tx);
    assert_eq!(*source_kind, source);
    assert_eq!(*path, scene.store.path("selected"));
    assert_eq!(begin_path, path);
    assert_eq!(value.as_str(), Some(expected));
    let proposal = scene.base.proposal_for_action(&scene.tree, commit).unwrap();
    assert_eq!(
        proposal.occupant,
        scene.tree.occupant_id(scene.node("opener"))
    );
    let key = scene.base.edit_key_for_action(commit).unwrap();
    assert_eq!(scene.state("collection").edit_key(), Some(key));
    key
}

fn accept_selection(scene: &mut Scene, key: EditKey, value: &str) {
    let path = scene.store.path("selected");
    let canonical = UiValue::from(value);
    assert!(scene.store.set(path, canonical.clone()));
    let revision = scene.store.revision(path).unwrap();
    assert!(scene.base.acknowledge_write(
        &mut scene.tree,
        &mut scene.store,
        key,
        WriteOutcome::Accepted {
            canonical,
            revision
        },
    ));
    flush(scene);
    assert_eq!(
        scene.state("collection").accepted_value().as_str(),
        Some(value)
    );
    assert!(scene.state("collection").edit_key().is_none());
}

fn assert_ime_survives_late_selection(clear_preedit: bool) {
    let mut scene = mount("combobox", "", None);
    let editor = scene.node("opener");
    press(&mut scene, KeyCode::Arrow(NavDirection::Down));
    assert_active(&scene, Some("aster"));
    press(&mut scene, KeyCode::Enter);
    let edit = selection_edit(&mut scene, "aster");
    assert_eq!(scene.state("collection").accepted_value(), &UiValue::Null);
    advance(&mut scene, 2);

    assert!(
        scene
            .send(InputEvent::ImePreedit {
                text: "🌿葉".into(),
                selection_utf16: Some(Utf16Range::new(2, 3)),
            })
            .consumed
    );
    assert_eq!(
        scene.tree.marked_range_utf16(editor),
        Some(Utf16Range::new(0, 3))
    );
    assert_eq!(
        scene.tree.selected_range_utf16(editor),
        Some(Utf16Range::new(2, 3))
    );
    let (draft, marked, selection) = if clear_preedit {
        assert!(
            scene
                .send(InputEvent::ImePreedit {
                    text: "".into(),
                    selection_utf16: None,
                })
                .consumed
        );
        ("", None, Utf16Range::new(0, 0))
    } else {
        ("🌿葉", Some(Utf16Range::new(0, 3)), Utf16Range::new(2, 3))
    };
    let composition = scene.tree.capture_ime_commit(editor).unwrap();
    advance(&mut scene, 3);
    accept_selection(&mut scene, edit, "aster");

    assert_active(&scene, Some("aster"));
    assert_eq!(scene.tree.capture_ime_commit(editor), Some(composition));
    assert_eq!(scene.tree.marked_range_utf16(editor), marked);
    assert_eq!(scene.tree.selected_range_utf16(editor), Some(selection));
    assert_eq!(scene.tree.text_edit(editor).unwrap().draft(), draft);
    assert!(matches!(scene.tree.kind(editor), Some(NodeKind::Text(text)) if text == draft));
    assert_eq!(collection(&scene).inline_input_value(), draft);
    assert_eq!(collection(&scene).filter_query(), "");

    let commit = scene.send(InputEvent::TextCommit("Cedar".into()));
    assert!(commit.consumed);
    assert_eq!(commit.target, Some(editor));
    flush(&mut scene);
    assert_active(&scene, Some("cedar"));
    assert_eq!(scene.tree.marked_range_utf16(editor), None);
    assert!(!scene.tree.text_commit_is_ime(editor));
    assert_eq!(
        scene.tree.selected_range_utf16(editor),
        Some(Utf16Range::new(5, 5))
    );
    assert_eq!(scene.tree.text_edit(editor).unwrap().draft(), "Cedar");
    assert_eq!(collection(&scene).inline_input_value(), "Cedar");
    assert_eq!(collection(&scene).filter_query(), "Cedar");
    assert_eq!(
        scene.state("collection").accepted_value().as_str(),
        Some("aster")
    );
    assert!(actions(&mut scene).is_empty());
}

#[test]
fn single_combobox_late_selection_receipt_preserves_marked_text() {
    assert_ime_survives_late_selection(false);
}

#[test]
fn single_combobox_late_selection_receipt_preserves_the_pending_ime_commit() {
    assert_ime_survives_late_selection(true);
}

fn open_request(scene: &mut Scene) -> (OccupantId, TransactionId) {
    let actions = actions(scene);
    let [
        UiAction::SetPath {
            source,
            path,
            tx,
            phase: EditPhase::Commit,
            mode: EditMode::Absolute(UiValue::Bool(true)),
            seat: SeatId::PRIMARY,
            source_kind: ChangeSource::Keyboard,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one open request, got {actions:?}");
    };
    assert_eq!(*source, scene.node("collection"));
    assert_eq!(*path, scene.store.path("shown"));
    (scene.tree.occupant_id(*source).unwrap(), *tx)
}

fn accept_open(scene: &mut Scene, (occupant, tx): (OccupantId, TransactionId)) {
    let path = scene.store.path("shown");
    assert!(scene.store.set(path, true.into()));
    let revision = scene.store.revision(path).unwrap();
    assert!(scene.base.settle_collection_open_request(
        &scene.tree,
        occupant,
        tx,
        SettlementOutcome::Applied { revision },
    ));
    flush(scene);
}

#[test]
fn combobox_delayed_arrow_open_matches_the_immediate_active_descendant() {
    for (direction, second_key, expected) in [
        (NavDirection::Up, NavDirection::Down, "cedar"),
        (NavDirection::Down, NavDirection::Up, "aster"),
    ] {
        let mut immediate = mount("combobox", "", None);
        press(&mut immediate, KeyCode::Arrow(direction));
        assert_active(&immediate, Some(expected));

        let mut delayed = mount("combobox", "open <=> shown", None);
        press(&mut delayed, KeyCode::Arrow(direction));
        press(&mut delayed, KeyCode::Arrow(second_key));
        let request = open_request(&mut delayed);
        advance(&mut delayed, 2);
        flush(&mut delayed);
        assert_active(&delayed, None);

        accept_open(&mut delayed, request);
        assert_active(&delayed, Some(expected));
        assert_eq!(delayed.state("collection").accepted_value(), &UiValue::Null);
        assert!(actions(&mut delayed).is_empty());
    }
}

#[test]
fn combobox_delayed_open_discards_navigation_after_a_focus_round_trip() {
    let mut scene = mount("combobox", "open <=> shown", None);
    press(&mut scene, KeyCode::Arrow(NavDirection::Up));
    let request = open_request(&mut scene);
    let revision = scene.tree.focus_revision_for_seat(SeatId::PRIMARY);
    advance(&mut scene, 2);
    focus(&mut scene, "outside");
    focus(&mut scene, "opener");
    assert_ne!(
        scene.tree.focus_revision_for_seat(SeatId::PRIMARY),
        revision
    );
    assert_active(&scene, None);

    accept_open(&mut scene, request);
    assert_active(&scene, Some("aster"));
    assert!(actions(&mut scene).is_empty());
}

#[test]
fn select_and_combobox_preserve_selection_when_the_selected_option_is_disabled() {
    for kind in ["select", "combobox"] {
        let mut scene = mount(kind, "", Some("birch"));
        press(&mut scene, KeyCode::Arrow(NavDirection::Down));
        assert_active(&scene, Some("birch"));
        assert_option(&scene, "birch", true, false);
        let option = scene.node("birch");
        let activate =
            SemanticActionRequest::new(&scene.tree, option, SemanticsActions::ACTIVATE, None);

        let disabled = scene.store.path("disable_birch");
        assert!(scene.store.set(disabled, true.into()));
        flush(&mut scene);
        assert_eq!(scene.node("birch"), option);
        assert_option(&scene, "birch", true, true);
        assert_active(&scene, Some("aster"));
        let response = scene.base.dispatch_semantic_detailed(
            &mut scene.tree,
            &mut scene.store,
            scene.mount.root(),
            SeatId::PRIMARY,
            activate,
        );
        assert!(!response.handled && response.edit_key.is_none() && !response.consumed_activate);
        press(&mut scene, KeyCode::Arrow(NavDirection::Down));
        assert_active(&scene, Some("cedar"));
        press(&mut scene, KeyCode::Arrow(NavDirection::Up));
        assert_active(&scene, Some("aster"));
        assert_eq!(
            scene.state("collection").accepted_value().as_str(),
            Some("birch")
        );
        assert!(actions(&mut scene).is_empty());

        assert!(scene.store.set(disabled, false.into()));
        flush(&mut scene);
        assert_option(&scene, "birch", true, false);
        press(&mut scene, KeyCode::Arrow(NavDirection::Down));
        assert_active(&scene, Some("birch"));
    }
}

#[test]
fn select_close_on_select_false_keeps_the_popup_open_through_selection_receipts() {
    let mut scene = mount("select", "close-on-select: false", Some("aster"));
    press(&mut scene, KeyCode::Enter);
    assert_active(&scene, Some("aster"));
    press(&mut scene, KeyCode::Enter);
    assert_active(&scene, Some("aster"));
    assert!(scene.state("collection").edit_key().is_none());
    assert!(actions(&mut scene).is_empty());

    press(&mut scene, KeyCode::Arrow(NavDirection::Down));
    press(&mut scene, KeyCode::Enter);
    let rejected = selection_edit(&mut scene, "birch");
    assert_active(&scene, Some("birch"));
    assert_option(&scene, "aster", true, false);
    assert_option(&scene, "birch", false, false);
    advance(&mut scene, 2);
    let rejection = WriteRejection {
        code: "locked".into(),
        message: "Selection is locked".into(),
    };
    assert!(scene.base.acknowledge_write(
        &mut scene.tree,
        &mut scene.store,
        rejected,
        WriteOutcome::Rejected(rejection.clone()),
    ));
    assert_eq!(
        scene.state("collection").issue(),
        Some(&WriteIssue::Rejected(rejection))
    );
    assert_active(&scene, Some("birch"));
    assert_option(&scene, "aster", true, false);
    assert_option(&scene, "birch", false, false);
    assert_eq!(
        scene.state("collection").accepted_value().as_str(),
        Some("aster")
    );

    press(&mut scene, KeyCode::Enter);
    let accepted = selection_edit(&mut scene, "birch");
    assert_ne!(accepted, rejected);
    advance(&mut scene, 3);
    accept_selection(&mut scene, accepted, "birch");
    assert_active(&scene, Some("birch"));
    assert_option(&scene, "aster", false, false);
    assert_option(&scene, "birch", true, false);
    assert!(actions(&mut scene).is_empty());
}

#[test]
fn select_default_close_on_select_closes_for_same_and_new_values() {
    for choose_new_value in [false, true] {
        let mut scene = mount("select", "", Some("aster"));
        press(&mut scene, KeyCode::Enter);
        assert_active(&scene, Some("aster"));
        if choose_new_value {
            press(&mut scene, KeyCode::Arrow(NavDirection::Down));
        }
        press(&mut scene, KeyCode::Enter);
        if choose_new_value {
            let accepted = selection_edit(&mut scene, "birch");
            assert_active(&scene, Some("birch"));
            advance(&mut scene, 2);
            accept_selection(&mut scene, accepted, "birch");
        }
        assert_active(&scene, None);
        assert!(actions(&mut scene).is_empty());
    }
}

#[test]
fn combobox_keeps_new_query_and_popup_when_older_selection_settles() {
    let mut scene = mount("combobox", "", None);
    press(&mut scene, KeyCode::Arrow(NavDirection::Down));
    press(&mut scene, KeyCode::Enter);
    let edit = selection_edit(&mut scene, "aster");
    assert!(scene.send(InputEvent::TextCommit("Cedar".into())).consumed);
    assert_active(&scene, Some("cedar"));
    accept_selection(&mut scene, edit, "aster");
    assert_active(&scene, Some("cedar"));
    assert_eq!(collection(&scene).filter_query(), "Cedar");
    assert_eq!(
        scene.tree.text_edit(scene.node("opener")).unwrap().draft(),
        "Cedar"
    );
    assert!(actions(&mut scene).is_empty());
}

#[test]
fn autocomplete_enter_and_confirm_keep_an_unedited_numeric_key() {
    for gamepad in [false, true] {
        let mut scene = Scene::new(
            r#"@fret(1)
            extern selected: Value
            template Main {
                autocomplete { key: "collection"; value <=> selected
                    text_input @part(input) { key: "opener"; width: 160px; height: 24px }
                    col @part(content) {
                        text("Cypress") @part(option) { item-key: 42; height: 24px }
                    }
                }
            }
        "#,
            &[("selected", 42.into())],
        );
        scene.focus("opener");
        scene.click("opener");
        assert!(collection(&scene).open_state(&scene.tree).presented);
        assert_eq!(collection(&scene).inline_input_value(), "Cypress");
        if gamepad {
            assert!(
                scene
                    .send(InputEvent::Confirm {
                        seat: SeatId::PRIMARY,
                        device: fret_core::ActiveInputDevice::Gamepad
                    })
                    .consumed
            );
        } else {
            press(&mut scene, KeyCode::Enter);
        }
        assert_eq!(
            scene.state("collection").accepted_value(),
            &UiValue::I64(42)
        );
        assert!(actions(&mut scene).is_empty());
    }
}

#[test]
fn select_enter_and_confirm_commit_the_enabled_projected_highlight() {
    for gamepad in [false, true] {
        let mut scene = mount("select", "", None);
        press(&mut scene, KeyCode::Arrow(NavDirection::Down));
        press(&mut scene, KeyCode::Arrow(NavDirection::Down));
        assert_active(&scene, Some("birch"));
        let disabled = scene.store.path("disable_birch");
        assert!(scene.store.set(disabled, true.into()));
        flush(&mut scene);
        assert_active(&scene, Some("aster"));
        if gamepad {
            assert!(
                scene
                    .send(InputEvent::Confirm {
                        seat: SeatId::PRIMARY,
                        device: fret_core::ActiveInputDevice::Gamepad
                    })
                    .consumed
            );
        } else {
            press(&mut scene, KeyCode::Enter);
        }
        let source = if gamepad {
            ChangeSource::Gamepad
        } else {
            ChangeSource::Keyboard
        };
        let edit = selection_edit_from(&mut scene, "aster", source);
        accept_selection(&mut scene, edit, "aster");
        assert!(actions(&mut scene).is_empty());
    }
}

#[test]
fn select_outside_press_swallows_first_click_and_respects_host_veto() {
    let build = |controlled: bool| {
        let open_prop = if controlled { "open <=> shown," } else { "" };
        let source = format!(
            r#"@fret(1)
extern selected: String?
extern shown: Bool
extern samples: Number
component Dropdown() wraps headless::Select {{
    col(key: "collection", w: 120px, value <=> selected, {open_prop}) {{
        row(key: "opener", w: 120px, h: 24px) as export part trigger {{
            text("Choose", selectable: false)
        }}
        col(key: "popup", w: 120px) as export part content {{
            text("Aster", item_key: "aster", h: 24px, selectable: false) as export part option
            text("Birch", item_key: "birch", h: 24px, selectable: false) as export part option
        }}
    }}
}}
component Samples() wraps headless::DragNumber {{
    row(w: 120px, h: 24px, value <=> samples, step: 1) {{
        text_input(w: 64px, h: 24px) as export part input
        row(key: "samples_plus", w: 32px, h: 24px) as export part increase {{ text("+", selectable: false) }}
    }}
}}
export component Main() {{
    row(gap: 16px) {{
        Dropdown
        Samples
        button(key: "outside", w: 80px, h: 24px) {{ text("Outside") }}
    }}
}}
"#
        );
        let mut scene = Scene::new(
            &source,
            &[
                ("selected", "aster".into()),
                ("shown", controlled.into()),
                ("samples", 8.0.into()),
            ],
        );
        scene.layout();
        scene
    };

    // 1. Uncontrolled Select: first outside click on `drag_number` `+` swallows the click
    //    (preventing accidental activation of underlying controls) and queues dismissal;
    //    second click after dismissal increments `samples`.
    let mut uncontrolled = build(false);
    uncontrolled.click("opener");
    uncontrolled.layout();
    assert!(
        collection(&uncontrolled)
            .open_state(&uncontrolled.tree)
            .presented
    );

    uncontrolled.click("samples_plus");
    assert!(
        actions(&mut uncontrolled).is_empty(),
        "first outside click while Select is open must swallow activation of underlying controls"
    );
    let attempt = uncontrolled.tree.drain_dismiss_attempts().next().unwrap();
    assert_eq!(attempt.root, uncontrolled.node("popup"));
    assert_eq!(
        attempt.reason,
        fret_core::behaviors::DismissReason::PointerDownOutside
    );
    assert!(uncontrolled.base.dismiss_attempt(
        &mut uncontrolled.tree,
        &mut uncontrolled.store,
        attempt
    ));
    assert!(
        !collection(&uncontrolled)
            .open_state(&uncontrolled.tree)
            .presented
    );

    uncontrolled.click("samples_plus");
    let published = actions(&mut uncontrolled);
    assert!(
        published.iter().any(|action| matches!(
            action,
            UiAction::SetPath {
                path,
                phase: EditPhase::Commit,
                mode: EditMode::Absolute(UiValue::F64(value)),
                ..
            } if *path == uncontrolled.store.path("samples") && (*value - 9.0).abs() < 1e-6
        )),
        "expected Samples + step commit on click after Select closes, got {published:?}"
    );

    // 2. Host veto on uncontrolled Select: stays open and follow-up PointerMove does NOT spuriously blur-close.
    uncontrolled.click("opener");
    uncontrolled.layout();
    assert!(
        collection(&uncontrolled)
            .open_state(&uncontrolled.tree)
            .presented
    );
    uncontrolled.click("outside");
    let vetoed = uncontrolled.tree.drain_dismiss_attempts().next().unwrap();
    assert!(uncontrolled.base.resolve_collection_dismissal(
        &mut uncontrolled.tree,
        &uncontrolled.store,
        vetoed,
        false
    ));
    assert!(
        collection(&uncontrolled)
            .open_state(&uncontrolled.tree)
            .presented
    );
    let _ = uncontrolled.send(InputEvent::PointerMove {
        id: fret_core::PointerId::Mouse,
        point: [10.0, 10.0],
        delta: [2.0, 0.0],
    });
    assert!(
        collection(&uncontrolled)
            .open_state(&uncontrolled.tree)
            .presented,
        "a host-vetoed Select must stay open across follow-up PointerMove events"
    );

    // 3. Controlled Select: first outside click swallows activation and proposes open=false;
    //    if host vetoes, follow-up PointerMove must NOT re-emit a close proposal even if focus
    //    has moved outside.
    let mut controlled = build(true);
    flush(&mut controlled);
    assert!(
        collection(&controlled)
            .open_state(&controlled.tree)
            .presented
    );
    controlled.click("samples_plus");
    let published = actions(&mut controlled);
    assert!(
        !published.iter().any(|action| matches!(
            action,
            UiAction::SetPath { path, .. } if *path == controlled.store.path("samples")
        )),
        "first outside click while controlled Select is open must not step underlying Samples +"
    );
    assert!(published.iter().any(|action| matches!(
        action,
        UiAction::SetPath {
            path,
            phase: EditPhase::Commit,
            mode: EditMode::Absolute(UiValue::Bool(false)),
            ..
        } if *path == controlled.store.path("shown")
    )));
    // Host vetoes by leaving `shown = true` and focus is outside; PointerMove must not spam close.
    focus(&mut controlled, "outside");
    let _ = controlled.send(InputEvent::PointerMove {
        id: fret_core::PointerId::Mouse,
        point: [12.0, 12.0],
        delta: [2.0, 0.0],
    });
    assert!(
        collection(&controlled)
            .open_state(&controlled.tree)
            .presented
    );
    assert!(
        actions(&mut controlled).is_empty(),
        "vetoed controlled Select must not spam open=false on follow-up PointerMove"
    );
}

#[test]
fn managed_overlay_click_through_policies_match_control_roles() {
    for (kind, trigger) in [
        (
            "Select",
            r#"row &opener(w: 100px, h: 24px) as export part trigger { text("Open", selectable: false) }"#,
        ),
        (
            "Combobox",
            "text_input &opener(w: 100px, h: 24px) as export part input",
        ),
        (
            "Autocomplete",
            "text_input &opener(w: 100px, h: 24px) as export part input",
        ),
    ] {
        let source = r#"@fret(1)
export component Main() wraps headless::KIND {
    col {
        TRIGGER
        col(w: 100px) as export part content {
            text("Aster", item_key: "aster", h: 24px, selectable: false) as export part option
        }
    }
}
"#
        .replace("KIND", kind)
        .replace("TRIGGER", trigger);
        let mut scene = Scene::new(&source, &[]);
        assert!(scene.tree.set_focus_in(
            scene.mount.root(),
            scene.mount.named_node("opener").unwrap()
        ));
        advance(&mut scene, 1);
        press(&mut scene, KeyCode::Arrow(NavDirection::Down));
        let layers: Vec<_> = scene
            .tree
            .surface_layers(scene.mount.root())
            .filter(|layer| layer.kind == fret_core::behaviors::LayerKind::Popover)
            .collect();
        assert_eq!(layers.len(), 1, "{kind} must present one Popover layer");
        assert!(
            !layers[0].click_through_dismiss,
            "{kind} dropdown list must swallow its dismissing outside click"
        );
        assert!(
            layers[0].managed_dismissal,
            "{kind} managed layer must enable managed_dismissal"
        );
    }

    let mut popover = Scene::new(
        r#"@fret(1)
extern shown: Bool
export component Main() wraps headless::Popover {
    col(open <=> shown) {
        row &opener(w: 100px, h: 24px) as export part trigger { text("Open", selectable: false) }
        col(w: 100px) as export part content {
            text("Body")
        }
    }
}
"#,
        &[("shown", true.into())],
    );
    popover.layout();
    let layers: Vec<_> = popover
        .tree
        .surface_layers(popover.mount.root())
        .filter(|layer| layer.kind == fret_core::behaviors::LayerKind::Popover)
        .collect();
    assert_eq!(layers.len(), 1);
    assert!(
        layers[0].click_through_dismiss,
        "non-modal Popover must allow click-through dismissal"
    );
    assert!(layers[0].managed_dismissal);
}
