use fret_base::{
    ControlEvent, ControlInput, EditKey, FieldValidationState, WriteOutcome, WriteRejection,
};
use fret_core::{ChangeSource, EditMode, EditPhase, SeatId, UiAction};
use fret_data::UiValue;

use super::Scene;

const FORM: &str = r#"@fret(1)
extern native_value: String
extern amount: Number
template Main {
    col {
        form { key: "form"; flex-direction: "column"
            field { key: "checkbox-field"
                box @part(input) {
                    checkbox { key: "checkbox"; default-value: false
                        button @part(trigger) { key: "check"; width: 60px; height: 20px }
                    }
                }
            }
            field {
                box @part(input) {
                    switch { key: "switch"; default-value: true
                        button @part(trigger) { key: "switch-button"; width: 60px; height: 20px }
                    }
                }
            }
            field {
                box @part(input) {
                    radio_group { key: "radio"; default-value: "first"
                        button @part(item) { key: "first"; item-key: "first"; width: 60px; height: 20px }
                        button @part(item) { key: "second"; item-key: "second"; width: 60px; height: 20px }
                    }
                }
            }
            field { key: "managed"; default-value: "Title"
                text_input @part(input) { key: "title"; width: 100px; height: 20px }
            }
            field { key: "native-field"
                text_input @part(input) { key: "native"; value <=> native_value using blur; width: 100px; height: 20px }
            }
            field {
                box @part(input) {
                    pin_input { key: "pin"; default-value: "12"; length: 4
                        text_input @part(input) { key: "digits"; width: 100px; height: 20px }
                    }
                }
            }
            field {
                box @part(input) {
                    slider { key: "slider"; default-value: 2.0; min: 0; max: 10
                        box @part(track) { width: 100px; height: 20px
                            box @part(thumb) { key: "thumb"; width: 12px; height: 20px }
                        }
                    }
                }
            }
            field { key: "amount-field"
                box @part(input) {
                    drag_number { key: "amount"; value <=> amount
                        text_input @part(input) { key: "number"; width: 100px; height: 20px }
                    }
                }
            }
        }
        button { key: "outside"; width: 100px; height: 24px }
    }
}
"#;

fn commit(scene: &mut Scene, target: &str, value: UiValue) -> EditKey {
    let target = scene.node(target);
    scene
        .base
        .handle(
            &mut scene.tree,
            &mut scene.store,
            scene.mount.root(),
            ControlInput {
                target,
                seat: SeatId::PRIMARY,
                source: ChangeSource::Mouse,
                event: ControlEvent::Commit(value),
            },
        )
        .unwrap()
}

fn assert_clean(scene: &Scene) {
    for key in [
        "form",
        "checkbox-field",
        "amount-field",
        "managed",
        "native-field",
    ] {
        for attr in [
            "data-dirty",
            "data-touched",
            "data-error",
            "data-error-code",
            "data-validating",
        ] {
            assert_eq!(
                scene.tree.state_attr(scene.node(key), attr),
                None,
                "{key} {attr}"
            );
        }
    }
}

fn accept_amount(scene: &mut Scene, key: EditKey, value: f64) {
    let path = scene.store.path("amount");
    assert!(scene.store.set(path, value.into()));
    let revision = scene.store.revision(path).unwrap();
    assert!(scene.base.acknowledge_write(
        &mut scene.tree,
        &mut scene.store,
        key,
        WriteOutcome::Accepted {
            canonical: value.into(),
            revision,
        }
    ));
    scene.flush();
}

#[test]
fn restore_initial_reuses_field_writers_and_survives_a_baseline_only_reset() {
    let mut scene = Scene::new(
        FORM,
        &[("native_value", "Original".into()), ("amount", 2.0.into())],
    );
    scene.click("check");
    scene.click("switch-button");
    scene.click("second");
    commit(&mut scene, "title", "Edited".into());
    commit(&mut scene, "digits", "89".into());
    commit(&mut scene, "thumb", 6.0.into());
    let native = scene.node("native");
    assert!(
        scene
            .tree
            .set_semantic_text_value(scene.mount.root(), native, "Changed")
    );
    let native_path = scene.store.path("native_value");
    assert!(scene.store.set(native_path, "Changed".into()));
    let amount_edit = commit(&mut scene, "number", 7.0.into());
    let edits = scene.actions();
    assert_eq!(
        edits
            .iter()
            .filter(|action| matches!(
                action,
                UiAction::SetPath {
                    phase: EditPhase::Commit,
                    ..
                }
            ))
            .count(),
        2
    );
    accept_amount(&mut scene, amount_edit, 7.0);
    scene.click("outside");
    let form = scene.control("form");
    let checkbox_field = scene.control("checkbox-field");
    let form_node = scene.node("form");
    assert_eq!(
        scene.tree.state_attr(form_node, "data-touched"),
        Some("true")
    );
    assert_eq!(scene.tree.state_attr(form_node, "data-dirty"), Some("true"));
    let validation = scene
        .base
        .begin_field_validation(&mut scene.tree, checkbox_field)
        .unwrap();
    assert!(scene.base.resolve_field_validation(
        &mut scene.tree,
        validation,
        Err(WriteRejection {
            code: "invalid".into(),
            message: "Host feedback".into(),
        })
    ));
    assert_eq!(
        scene
            .tree
            .state_attr(scene.node("checkbox-field"), "data-error-code"),
        Some("invalid")
    );

    let changed = [
        ("checkbox", true.into()),
        ("switch", false.into()),
        ("radio", "second".into()),
        ("managed", "Edited".into()),
        ("pin", "89".into()),
        ("slider", 6.0.into()),
        ("amount", 7.0.into()),
    ];
    assert!(scene.base.reset_form(&mut scene.tree, form));
    assert_clean(&scene);
    for (key, value) in &changed {
        assert_eq!(scene.state(key).accepted_value(), value, "{key}");
    }
    assert_eq!(scene.tree.text_edit(native).unwrap().draft(), "Changed");
    assert!(scene.actions().is_empty());

    assert!(
        scene
            .base
            .reset_form_to_initial(&mut scene.tree, &mut scene.store, form)
    );
    assert_clean(&scene);
    let locally_restored = [
        ("checkbox", false.into()),
        ("switch", true.into()),
        ("radio", "first".into()),
        ("managed", "Title".into()),
        ("pin", "12".into()),
        ("slider", 2.0.into()),
    ];
    for (key, value) in &locally_restored {
        assert_eq!(scene.state(key).accepted_value(), value, "{key}");
        assert_eq!(scene.state(key).edit_key(), None);
    }
    assert_eq!(scene.tree.text_edit(native).unwrap().draft(), "Original");
    assert_eq!(scene.state("amount").accepted_value().as_f64(), Some(7.0));
    let restored = scene.state("amount").edit_key().unwrap();
    let edits = scene.actions();
    let commits: Vec<_> = edits
        .iter()
        .filter_map(|action| match action {
            UiAction::SetPath {
                path,
                phase: EditPhase::Commit,
                mode: EditMode::Absolute(value),
                source_kind: ChangeSource::Programmatic,
                ..
            } => Some((*path, value.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(commits.len(), 2);
    assert!(commits.contains(&(native_path, "Original".into())));
    assert!(commits.contains(&(scene.store.path("amount"), 2.0.into())));
    assert!(scene.store.set(native_path, "Original".into()));
    accept_amount(&mut scene, restored, 2.0);
    assert_clean(&scene);
    assert_eq!(
        scene.base.field_validation_state(checkbox_field),
        Some(&FieldValidationState::Idle)
    );
    assert!(
        scene
            .base
            .reset_form_to_initial(&mut scene.tree, &mut scene.store, form)
    );
    assert!(scene.actions().is_empty());
}

#[test]
fn restore_initial_replaces_pending_edits_and_ignores_late_write_and_validation_receipts() {
    let mut scene = Scene::new(
        FORM,
        &[("native_value", "Original".into()), ("amount", 2.0.into())],
    );
    let form = scene.control("form");
    let field = scene.control("amount-field");
    let stale = commit(&mut scene, "number", 9.0.into());
    assert_eq!(scene.actions().len(), 2);
    let stale_validation = scene
        .base
        .begin_field_validation(&mut scene.tree, field)
        .unwrap();
    assert!(
        scene
            .base
            .reset_form_to_initial(&mut scene.tree, &mut scene.store, form)
    );
    assert_clean(&scene);

    let restored = scene.state("amount").edit_key().unwrap();
    assert_ne!(restored, stale);
    let edits = scene.actions();
    assert!(
        matches!(edits.as_slice(), [
        UiAction::SetPath { phase: EditPhase::Begin, tx: begin, .. },
        UiAction::SetPath { phase: EditPhase::Commit, tx, mode: EditMode::Absolute(UiValue::F64(2.0)), .. }
    ] if begin == tx && tx.0 == restored.tx),
        "{edits:?}"
    );
    assert!(!scene.base.acknowledge_write(
        &mut scene.tree,
        &mut scene.store,
        stale,
        WriteOutcome::Accepted {
            canonical: 9.0.into(),
            revision: 100,
        }
    ));
    assert!(!scene.base.resolve_field_validation(
        &mut scene.tree,
        stale_validation,
        Err(WriteRejection {
            code: "old".into(),
            message: "Old result".into(),
        })
    ));
    let path = scene.store.path("amount");
    let revision = scene.store.revision(path).unwrap();
    assert!(scene.base.acknowledge_write(
        &mut scene.tree,
        &mut scene.store,
        restored,
        WriteOutcome::Accepted {
            canonical: 2.0.into(),
            revision,
        }
    ));
    scene.flush();
    assert_eq!(scene.state("amount").accepted_value().as_f64(), Some(2.0));
    assert_clean(&scene);
    assert!(scene.actions().is_empty());
}
