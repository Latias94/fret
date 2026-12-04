use std::{
    fs::{self, File},
    time::{Duration, UNIX_EPOCH},
};

use fret_bindgen::{Options, generate};
use fret_data::parse_blueprint;

#[test]
fn visual_edits_preserve_generated_bytes_and_mtime_but_contract_edits_rewrite() {
    let source = r#"@fret(1)

extern model_hp: Int @host-path("model.hp")
action hud_cast() @host-action("hud.cast")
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
    @animation(track: "fade", frames: "fade", duration: 1000.0ms, curve: "linear", fill: "both")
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
    let directory = tempfile::tempdir().unwrap();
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
        .replace("width=100", "width=160")
        .replace("opacity 0", "opacity 0.25")
        .replace("duration=\"1s\"", "duration=\"2s\"");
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
