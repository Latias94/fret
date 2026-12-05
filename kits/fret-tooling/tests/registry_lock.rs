use fret_tooling::registry_lock::{LockReadError, read_package_mappings, validate_relative_path};
use serde_json::json;

#[test]
fn mapping_only_and_full_locks_project_the_same_package_paths() {
    let mut lock = json!({"schema_version": 1, "packages": {
        "@vendor/ui": ".fret/packages/vendor/ui",
        "@local/assets": "vendor/Local Assets"
    }});
    let mappings = read_package_mappings(lock.to_string().as_bytes()).unwrap();
    assert_eq!(mappings["@vendor/ui"], ".fret/packages/vendor/ui");
    assert_eq!(mappings["@local/assets"], "vendor/Local Assets");
    lock["installs"] =
        json!([{ "recipe": "@vendor/ui", "mode": "import", "dest": ".fret/packages" }]);
    assert_eq!(
        read_package_mappings(lock.to_string().as_bytes()).unwrap(),
        mappings
    );
}

#[test]
fn lock_requires_schema_v1_and_valid_package_ids() {
    assert!(matches!(
        read_package_mappings(br#"{"schema_version":2,"packages":{}}"#),
        Err(LockReadError::SchemaVersion(2))
    ));
    assert!(matches!(
        read_package_mappings(br#"{"schema_version":1,"packages":{"vendor/ui":"vendor"}}"#),
        Err(LockReadError::Package(_))
    ));
    assert!(matches!(
        read_package_mappings(br#"{"schema_version":1}"#),
        Err(LockReadError::Json(_))
    ));
}

#[test]
fn mappings_normalize_safe_relative_spellings() {
    for path in ["./vendor/ui", "vendor/ui/", "vendor//./ui"] {
        let lock = json!({"schema_version": 1, "packages": {"@vendor/ui": path}});
        assert_eq!(
            read_package_mappings(lock.to_string().as_bytes()).unwrap()["@vendor/ui"],
            "vendor/ui"
        );
        assert!(
            validate_relative_path(path).is_err(),
            "writes use canonical paths"
        );
    }
}

#[test]
fn mappings_reject_nonportable_paths() {
    for path in [
        "",
        ".",
        "..",
        "/vendor",
        "../vendor",
        "vendor/../ui",
        "vendor\\ui",
        "C:/vendor",
        "C:vendor",
        "//server/share",
        "asset://vendor/ui",
        "@other/ui",
        "vendor/.GiT/ui",
        "vendor/NUL.txt",
        "vendor/ui.",
    ] {
        let lock = json!({"schema_version": 1, "packages": {"@vendor/ui": path}});
        assert!(
            matches!(
                read_package_mappings(lock.to_string().as_bytes()),
                Err(LockReadError::Path(_))
            ),
            "{path:?}"
        );
    }
}
