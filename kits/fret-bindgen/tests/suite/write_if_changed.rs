use std::fs;

use fret_bindgen::{Options, SyncError, assert_bindings_in_sync, generate, sync_bindings_file};
use fret_data::parse_blueprint;

#[test]
fn checked_in_sync_detects_missing_and_stale_bytes_without_writing() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("nested").join("bindings.rs");
    let blueprint = parse_blueprint("@fret(1)\naction submit()\n").unwrap();
    let options = Options::default();
    assert!(matches!(
        assert_bindings_in_sync(&blueprint, &options, &path),
        Err(SyncError::Drift(_))
    ));
    assert!(!path.exists());
    assert!(sync_bindings_file(&blueprint, &options, &path).unwrap());
    assert!(!sync_bindings_file(&blueprint, &options, &path).unwrap());
    let bytes = fs::read_to_string(&path).unwrap();
    fs::write(&path, bytes.replace('\n', "\r\n")).unwrap();
    assert_bindings_in_sync(&blueprint, &options, &path).unwrap();
    fs::write(&path, "stale").unwrap();
    assert!(matches!(
        assert_bindings_in_sync(&blueprint, &options, &path),
        Err(SyncError::Drift(_))
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), "stale");
}

#[test]
fn visual_edits_preserve_generated_bytes_and_mtime_but_port_edits_rewrite() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("bindings.rs");
    let source = include_str!("../fixtures/accessors.fret");
    let options = Options::default();
    let render = |source| generate(&parse_blueprint(source).unwrap(), &options).unwrap();
    let original = render(source);
    assert!(original.write_if_changed(&path).unwrap());
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    let visual_source = source
        .replace("160dp", "200dp")
        .replace("Int = 7", "Int = 8")
        .replace(
            "col &panel(w: 200dp) {",
            "col &panel(w: 200dp) @transition(prop: .opacity, duration: 120ms, curve: .ease_out) {",
        );
    let visual = render(&visual_source);
    assert_eq!(visual.manifest.schema_hash, original.manifest.schema_hash);
    assert!(!visual.write_if_changed(&path).unwrap());
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), mtime);

    let abi_source = source.replace("out saved: Int = draft", "out saved: String = title");
    let abi = render(&abi_source);
    assert_ne!(abi.manifest.schema_hash, original.manifest.schema_hash);
    assert!(abi.write_if_changed(&path).unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), abi.code);
}

#[test]
fn view_model_uses_another_dirty_word_after_field_sixty_three() {
    let mut source = String::from("@fret(1)\n");
    for index in 0..65 {
        source.push_str(&format!("extern field_{index:02}: Int\n"));
    }
    let output = generate(&parse_blueprint(&source).unwrap(), &Options::default()).unwrap();
    assert!(
        output
            .code
            .contains("dirty_words: [::core::primitive::u64; 2]")
    );
    assert!(output.code.contains("self.dirty_words[1] |= 0x1;"));
}
