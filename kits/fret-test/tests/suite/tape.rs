#![cfg(feature = "cpu-golden")]

use std::time::Duration;

use fret_core::{InputEvent, KeyCode, KeyStroke, PointerButton, PointerId};
use fret_data::{DataStore, UiValue, parse_blueprint, schema::EngineRegistryPins};
use fret_test::{TapeDelta, TapeError, TapeRecorder};

#[test]
fn binary_tape_replays_public_input_and_extern_deltas_and_strips_secrets() {
    let source = r#"@fret(1)
extern secret password: String = "user.secret"
extern title: String = "project.title"
export template Tape {
    col {
        width: 120px
        height: 64px
        bg: #182838
        text_input { key: "credential"; secret: true; width: 120px; height: 24px }
        text_input { key: "public"; value <=> title; width: 120px; height: 24px }
    }
}
"#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let digest = "0".repeat(64);
    let manifest = module
        .engine_schema_manifest(
            1,
            EngineRegistryPins {
                intrinsics: digest.clone(),
                codecs: digest.clone(),
                directives: digest.clone(),
                capabilities: digest.clone(),
                reflection: digest,
            },
        )
        .unwrap();
    let asset = module
        .compiled_ir()
        .unwrap()
        .0
        .to_fretb(&manifest, &[])
        .unwrap();
    let mut store = DataStore::new();
    let password = store.path("user.secret");
    let title = store.path("project.title");
    assert!(store.set(password, UiValue::Str("sensitive-seed".into())));
    assert!(store.set(title, UiValue::Str("public-seed".into())));
    let mut recorder =
        TapeRecorder::new(asset, &manifest, &[], "Tape", (120.0, 64.0), store).unwrap();
    let store = &recorder.tester().store;
    let password = store.find_path("user.secret").unwrap();
    assert!(store.is_diagnostic_redacted(password));
    assert_eq!(store.get(password), Some(&UiValue::Null));
    let (_, start) = recorder.pump(Duration::ZERO).unwrap();
    let click = |recorder: &mut TapeRecorder, key| {
        let ui = recorder.tester();
        let node = ui.tree.find_by_key(ui.root(), key).unwrap();
        let bounds = ui.tree.visual_bounds(node).unwrap();
        let point = [bounds.x + 4.0, bounds.y + 8.0];
        recorder
            .dispatch(InputEvent::PointerDown {
                id: PointerId::Mouse,
                point,
                button: PointerButton::Primary,
            })
            .unwrap();
        recorder
            .dispatch(InputEvent::PointerUp {
                id: PointerId::Mouse,
                point,
                button: PointerButton::Primary,
            })
            .unwrap();
    };
    click(&mut recorder, "credential");
    let hidden_stroke = KeyStroke::logical(
        KeyCode::Character("sensitive-key-release".into()),
        Default::default(),
    );
    for stroke in [
        hidden_stroke.clone(),
        KeyStroke::logical(KeyCode::Numpad7, Default::default()),
    ] {
        assert!(
            recorder
                .dispatch(InputEvent::KeyDown {
                    stroke,
                    repeat: false
                })
                .is_none()
        );
    }
    assert!(
        recorder
            .dispatch(InputEvent::ImePreedit {
                text: "sensitive-preedit".into(),
                selection_utf16: None
            })
            .is_none()
    );
    assert!(matches!(
        recorder.set_extern("user.secret", UiValue::Str("sensitive-external".into())),
        Err(TapeError::Extern)
    ));
    click(&mut recorder, "public");
    assert!(
        recorder
            .dispatch(InputEvent::KeyUp {
                stroke: hidden_stroke
            })
            .is_none()
    );
    assert!(
        recorder
            .dispatch(InputEvent::TextCommit("sensitive-late-ime".into()))
            .is_none()
    );
    assert!(
        recorder
            .dispatch(InputEvent::TextCommit("public-edit".into()))
            .is_some()
    );
    let (frame, _) = recorder.pump(Duration::from_millis(11)).unwrap();
    assert_eq!(frame.elapsed, Duration::from_millis(11));
    assert!(
        recorder
            .set_extern("project.title", UiValue::Str("public-update".into()))
            .unwrap()
    );
    let (_, expected) = recorder.pump(Duration::from_millis(17)).unwrap();
    assert_ne!(start, expected);
    let tape = recorder.finish();
    let diagnostic = format!("{tape:?}");
    for secret in [
        "user.secret",
        "sensitive-seed",
        "sensitive-preedit",
        "sensitive-external",
        "sensitive-key-release",
        "sensitive-late-ime",
    ] {
        assert!(!diagnostic.contains(secret));
    }
    assert!(tape.entries().iter().any(
        |entry| matches!(&entry.delta, TapeDelta::Extern { path, .. } if path == "project.title")
            && entry.at == Duration::from_millis(11)
    ));
    let replay = tape.replay(&manifest, &[]).unwrap();
    assert_eq!(replay.frames, 3);
    assert_eq!(replay.final_image, Some(expected));
}
