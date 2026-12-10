use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/l10n"))
        .arg("l10n")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn checks_imported_and_nested_calls_against_values_and_attributes() {
    for source in ["valid/src/main.fret", "valid/src"] {
        let output = run(&[source, "valid/en"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn extracts_calls_from_both_branches_of_a_component_port_read() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("main.fret");
    let catalog = dir.path().join("en.ftl");
    std::fs::write(
        &source,
        "@fret(1)\nexport component Entry(inout active: Bool = false) {\n    text(active ? t(\"active\") : t(\"idle\"))\n}\n",
    )
    .unwrap();
    std::fs::write(&catalog, "active = Active\nidle = Idle\n").unwrap();
    let output = run(&[source.to_str().unwrap(), catalog.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn reports_missing_unused_and_mismatched_parameters_with_source_locations() {
    let output = run(&["invalid/src/ui.fret", "invalid/en.ftl"]);
    assert!(!output.status.success());
    let diagnostics = String::from_utf8(output.stderr).unwrap();
    for expected in [
        "ui.fret:5:14",
        "missing key `missing`",
        "missing key `menu.wrong`",
        "missing key `menu.unknown`",
        "parameter mismatch for `greeting`",
        "missing $name",
        "unexpected $user",
        "parameter mismatch for `plain`",
        "unexpected $extra",
        "invalid/en.ftl:5",
        "unused key `unused`",
        "unused key `menu.label`",
        "invalid/en.ftl:6: missing Fluent reference `missing-message`",
    ] {
        assert!(diagnostics.contains(expected), "{expected}: {diagnostics}");
    }
}

#[test]
fn reports_reachable_fluent_reference_cycles() {
    let output = run(&["cycles/src/ui.fret", "cycles/en.ftl"]);
    let diagnostics = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success(), "{diagnostics}");
    assert!(
        diagnostics.contains("cycles/en.ftl:2: cyclic Fluent reference: a -> b -> a"),
        "{diagnostics}"
    );
    assert!(
        diagnostics
            .contains("cycles/en.ftl:5: cyclic Fluent reference: -first -> -second -> -first"),
        "{diagnostics}"
    );
}

#[test]
fn allows_a_fluent_reference_cycle_that_depends_on_a_select_branch() {
    let output = run(&["cycles/src/conditional.fret", "cycles/conditional.ftl"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn each_catalog_must_cover_the_source_and_malformed_fluent_fails() {
    let output = run(&["valid/src/main.fret", "valid/en", "invalid/en.ftl"]);
    assert!(!output.status.success());
    let diagnostics = String::from_utf8(output.stderr).unwrap();
    assert!(diagnostics.contains("missing key `title` in invalid/en.ftl"));
    assert!(!diagnostics.contains("missing key `title` in valid/en"));

    let malformed = run(&["invalid/src/ui.fret", "invalid/malformed.ftl"]);
    assert!(!malformed.status.success());
    let diagnostics = String::from_utf8(malformed.stderr).unwrap();
    assert!(diagnostics.contains("invalid/malformed.ftl:1"));
    assert!(diagnostics.contains("invalid Fluent"));
}
