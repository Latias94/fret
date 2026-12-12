use fret_compiler::{CompileOptions, CompileOutput, MemoryPackageFs, Severity, compile_package};

fn compile(payload: &str, call: &str) -> CompileOutput {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'editor'\nversion = '1.0.0'\nrole = 'app'\nentry = 'main.fret'\n",
    );
    fs.insert_text(
        "main.fret",
        format!(
            "@fret(1)\ncomponent Field() {{ frame {{ slot editor(anchor: true, {payload}) }} }}\n\
             component Plain() {{ frame }}\n\
             component PartField() {{ frame {{ slot editor(part: content, {payload}) }} }}\n\
             export component App() {{ {call} }}\n"
        ),
    );
    compile_package(&fs, "", None, &CompileOptions::default())
}

const PAYLOAD: &str = "label: \"Name\", count: 1";

#[test]
fn zero_and_named_subset_fills_survive_payload_additions_and_reordering() {
    for payload in [
        PAYLOAD,
        "label: \"Name\", count: 1, active: true",
        "count: 1, active: true, label: \"Name\"",
    ] {
        for fill in [
            "fill editor { text(\"Static\") }",
            "fill editor(label: caption) { text(caption) }",
        ] {
            let output = compile(payload, &format!("Field() {{ {fill} }}"));
            assert!(output.fretb.is_some(), "{:#?}", output.diagnostics);
        }
    }
}

#[test]
fn invalid_fill_binders_are_rejected() {
    for (binders, code) in [
        ("(lable: _)", "E410"),
        ("(label: _, label: _)", "E410"),
        ("(_)", "E410"),
        ("()", "E410"),
        ("( /* no binders */ )", "E410"),
        ("(label: _, _)", "E101"),
        ("(label: _, relay: true)", "E410"),
        ("(relay: true)", "E410"),
    ] {
        let output = compile(
            PAYLOAD,
            &format!("Field() {{ fill editor{binders} {{ frame }} }}"),
        );
        assert!(output.fretb.is_none(), "{binders}");
        assert!(
            output
                .diagnostics
                .iter()
                .any(|item| item.severity == Severity::Error && item.code == code),
            "{binders}: {:#?}",
            output.diagnostics
        );
    }
}

#[test]
fn full_positional_and_relay_binders_are_accepted() {
    for binders in ["(_, _)", "(label: _, count: _, relay: true)"] {
        let output = compile(
            PAYLOAD,
            &format!("Field() {{ fill editor{binders} {{ frame }} }}"),
        );
        assert!(
            output.fretb.is_some(),
            "{binders}: {:#?}",
            output.diagnostics
        );
    }
}

#[test]
fn zero_binding_preserves_required_fills_cardinality_and_part_capabilities() {
    for (call, code, message) in [
        ("Field()", "E410", "requires a fill"),
        (
            "Field() { fill editor {} }",
            "E410",
            "exactly one flow root",
        ),
        (
            "Field() { fill editor { row; col } }",
            "E410",
            "exactly one flow root",
        ),
        ("PartField() { fill editor { Plain() } }", "E412", ""),
    ] {
        let output = compile(PAYLOAD, call);
        assert!(output.fretb.is_none(), "{call}");
        assert!(
            output
                .diagnostics
                .iter()
                .any(|item| item.severity == Severity::Error
                    && item.code == code
                    && item.message.contains(message)),
            "{call}: {:#?}",
            output.diagnostics
        );
    }
}
