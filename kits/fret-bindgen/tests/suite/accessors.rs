use fret_bindgen::{Error, Options, generate};
use fret_core::UiTree;
use fret_data::{DataStore, UiValue, parse_blueprint, runtime::BundleMountOptions};

use super::support;

mod generated {
    include!("../fixtures/accessors.rs");
}

const SOURCE: &str = include_str!("../fixtures/accessors.fret");

#[test]
fn bundle_reload_keeps_generated_handles_and_compatible_state_live() {
    let initial = parse_blueprint(SOURCE).unwrap();
    let output = generate(&initial, &Options::default()).unwrap();
    support::assert_fixture("accessors.rs", &output);
    let original = support::bundle(&initial.compile(&[]).unwrap());
    let replacement = SOURCE
        .replace("= 7", "= 99")
        .replace(" / ", " draft ")
        .replace("160dp", "180dp");
    let candidate = parse_blueprint(&replacement).unwrap();
    assert_eq!(
        output.code,
        generate(&candidate, &Options::default()).unwrap().code
    );
    let replacement = support::bundle(&candidate.compile(&[]).unwrap());
    assert_ne!(
        original.header().presentation_hash,
        replacement.header().presentation_hash
    );

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let bindings = generated::Bindings::bind(&original, &mut store).unwrap();
    let mut model = generated::ViewModel::bind(&original, &mut store).unwrap();
    model.set_host_title("Count".into());
    model.set_host_count(1);
    assert_eq!(model.sync_to_store(&mut store), Ok(2));

    let externs = bindings.paths.extern_paths();
    let options = BundleMountOptions {
        extern_paths: &externs,
        host_schema_hash: Some(generated::HOST_SCHEMA_HASH),
        ..Default::default()
    };
    let mut mount = original
        .mount(generated::Entries::MAIN, &mut tree, &mut store, options)
        .unwrap();
    let label = mount.named_node("label").unwrap();
    let root = mount.root();
    let saved = generated::ENTRY_PORTS[0].id;
    assert_eq!(support::text(&tree, label), "Count 1 / 7");
    assert_eq!(mount.output(saved), Some(&UiValue::I64(7)));

    mount
        .reload(
            &replacement,
            generated::Entries::MAIN,
            &mut tree,
            &mut store,
            options,
        )
        .unwrap();
    assert_eq!(mount.root(), root);
    assert_eq!(mount.named_node("label"), Some(label));
    assert!(bindings.paths.writer(&mut store).set_host_count(2));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(support::text(&tree, label), "Count 2 draft 7");
    assert_eq!(mount.output(saved), Some(&UiValue::I64(7)));

    let breaking = SOURCE.replace("out saved:", "out renamed:");
    let breaking = support::bundle(&parse_blueprint(&breaking).unwrap().compile(&[]).unwrap());
    assert!(
        mount
            .reload(
                &breaking,
                generated::Entries::MAIN,
                &mut tree,
                &mut store,
                options
            )
            .is_err()
    );
    assert_eq!(mount.named_node("label"), Some(label));
    assert_eq!(support::text(&tree, label), "Count 2 draft 7");
}

#[test]
fn private_state_is_not_a_host_path_or_an_override_target() {
    let blueprint = parse_blueprint(SOURCE).unwrap();
    let mut options = Options::default();
    let paths = generate(&blueprint, &options).unwrap().manifest.paths;
    assert_eq!(
        paths
            .iter()
            .map(|path| path.name.as_str())
            .collect::<Vec<_>>(),
        ["host.count", "host.title"]
    );
    assert!(paths[0].writable);
    assert!(!paths[1].writable);
    options
        .path_names
        .insert("local:Main::draft".into(), "draft".into());
    assert!(matches!(
        generate(&blueprint, &options),
        Err(Error::UnusedOverride { kind: "path", .. })
    ));
}
