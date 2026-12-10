use std::{
    fmt::Write,
    fs::{self, File},
    time::{Duration, UNIX_EPOCH},
};

use fret_bindgen::{Options, SyncError, assert_bindings_in_sync, generate, sync_bindings_file};
use fret_data::parse_blueprint;

#[test]
fn checked_in_sync_detects_missing_and_stale_bytes_without_writing() {
    let blueprint = parse_blueprint("@fret(1)\nextern readonly count: Int\n").unwrap();
    let options = Options::default();
    let directory = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = directory.path().join("generated/counter.rs");
    assert!(matches!(
        assert_bindings_in_sync(&blueprint, &options, &path),
        Err(SyncError::Drift(file)) if file == path
    ));
    assert!(!path.exists());
    assert!(sync_bindings_file(&blueprint, &options, &path).unwrap());
    assert_bindings_in_sync(&blueprint, &options, &path).unwrap();
    assert!(!sync_bindings_file(&blueprint, &options, &path).unwrap());
    let stale = parse_blueprint("@fret(1)\nextern readonly count: u64\n").unwrap();
    let original = fs::read(&path).unwrap();
    assert!(matches!(
        assert_bindings_in_sync(&stale, &options, &path),
        Err(SyncError::Drift(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), original);
    fs::write(
        &path,
        String::from_utf8(original).unwrap().replace('\n', "\r\n"),
    )
    .unwrap();
    assert_bindings_in_sync(&blueprint, &options, &path).unwrap();
}

#[test]
fn visual_edits_preserve_generated_bytes_and_mtime_but_contract_edits_rewrite() {
    let source = r#"@fret(1)

extern model_hp: Int = "model.hp"
action hud_cast() = "hud.cast"
keyframes fade {
    from {
        opacity: 0
    }
    to {
        opacity: 1
    }
}
style (button) {
    bg: #114477
    @animation(track: "fade", frames: fade, duration: 1000.0ms, curve: "linear", fill: "both")
}
template Hud {
    button {
        value: "Cast"
        width: 100px
        on click => emit hud_cast()
    }
    text {
        value: model_hp
    }
}
"#;
    let options = Options {
        entry: Some("Hud".into()),
        ..Options::default()
    };
    let generate_for =
        |source: &str| generate(&parse_blueprint(source).unwrap(), &options).unwrap();
    let initial = generate_for(source);
    let directory = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = directory.path().join("nested/hud.rs");
    assert!(initial.write_if_changed(&path).unwrap());
    let time = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let backdate = || {
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    };
    backdate();
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), time);

    let visual = source
        .replace("#114477", "#aa7700")
        .replace("width: 100px", "width: 160px")
        .replace("opacity: 0", "opacity: 0.25")
        .replace("duration: 1000.0ms", "duration: 2000.0ms");
    let same = generate_for(&visual);
    assert_eq!(same.code, initial.code);
    assert!(!same.write_if_changed(&path).unwrap());
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), time);
    assert_eq!(fs::read(&path).unwrap(), initial.code.as_bytes());

    for source in [
        visual.replace("model.hp", "model.health"),
        visual.replace("hud.cast", "hud.charge"),
    ] {
        let changed = generate_for(&source);
        assert_ne!(changed.code, initial.code);
        assert!(changed.write_if_changed(&path).unwrap());
        assert_eq!(fs::read(&path).unwrap(), changed.code.as_bytes());
        assert_ne!(fs::metadata(&path).unwrap().modified().unwrap(), time);
        backdate();
    }
}

#[test]
fn view_model_uses_another_dirty_word_after_field_sixty_three() {
    let mut source = String::from("@fret(1)\n");
    for index in 0..66 {
        writeln!(source, "extern readonly field_{index:02}: Int").unwrap();
    }
    let blueprint = parse_blueprint(&source).unwrap();
    let emitted = generate(&blueprint, &Options::default()).unwrap().code;
    assert!(emitted.contains("dirty_words: [::core::primitive::u64; 2]"));
    let setters = |field: &str| {
        emitted
            .split_once(&format!("fn set_field_{field}("))
            .unwrap()
            .1
            .split_once("\n    }")
            .unwrap()
            .0
    };
    assert!(setters("63").contains("self.dirty_words[0] |= 0x8000000000000000;"));
    assert!(setters("64").contains("self.dirty_words[1] |= 0x1;"));
    assert!(setters("65").contains("self.dirty_words[1] |= 0x2;"));
    assert!(emitted.contains("let changed = match word * 64 + bit"));
    assert!(emitted.contains("self.dirty_words[word].trailing_zeros()"));
}
