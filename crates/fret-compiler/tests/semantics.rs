use fret_compiler::{CompileOptions, CompileOutput, MemoryPackageFs, Severity, compile_package};

fn compile(fs: &mut MemoryPackageFs, source: &str, manifest: &str) -> CompileOutput {
    fs.insert_text("ui/fret.toml", format!("[package]\nname = 'ui'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n{manifest}"));
    let source = format!("@fret(1)\n{source}");
    let parsed = fret_syntax::parse(&source);
    assert!(parsed.is_ok(), "{:#?}", parsed.diagnostics());
    fs.insert_text("ui/src/main.fret", &source);
    compile_package(fs, "ui", None, &CompileOptions::default())
}

fn fails(output: CompileOutput, code: &str) {
    assert!(output.fretb.is_none());
    assert!(
        output
            .diagnostics
            .iter()
            .any(|d| d.code == code && d.severity == Severity::Error),
        "expected {code}: {:#?}",
        output.diagnostics
    );
}

#[test]
fn exhaustiveness_tracks_an_enum_through_a_cross_package_type_alias() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("lib/fret.toml", "[package]\nname = 'palette'\nversion = '1.0.0'\nrole = 'library'\n[exports]\n'.' = 'src/types.fret'\n");
    fs.insert_text(
        "lib/src/types.fret",
        "@fret(1)\nexport enum Mode { Light, Dark }\n",
    );
    let deps = "[dependencies]\npalette = { path = '../lib' }\n";
    let source = r#"
import { Mode } from "palette"
type Alias = Mode
export component App(mode: Alias) {
    text(match mode { .Light => "light", .Dark => "dark" })
}
"#;
    fails(compile(&mut fs, source, deps), "E213");
    let exhaustive = source.replace(".Dark => \"dark\"", "_ => \"dark\"");
    let output = compile(&mut fs, &exhaustive, deps);
    assert!(output.fretb.is_some(), "{:#?}", output.diagnostics);
}

#[test]
fn enum_payload_patterns_determine_coverage_and_reachability() {
    let mut fs = MemoryPackageFs::new();
    let source = |arms: &str| {
        format!(
            "enum E {{ A(Bool), B }}\nexport component App(e: E) {{\n    let result = match e {{ {arms} }}\n    text(f\"{{result}}\")\n}}"
        )
    };
    let partial = compile(&mut fs, &source(".A(true) => 1, .B => 2"), "");
    assert!(
        partial.diagnostics.iter().any(|d| {
            d.code == "E213" && d.severity == Severity::Error && d.message.contains(".A(false)")
        }),
        "{:#?}",
        partial.diagnostics
    );
    assert!(partial.fretb.is_none());

    for (first, warn) in [(".A(true)", false), (".A(_)", true)] {
        let input = source(format!("{first} => 1, .A(false) => 2, .B => 3").as_str());
        let output = compile(&mut fs, &input, "[lints]\nunreachable_match_arm = 'warn'\n");
        assert!(output.fretb.is_some(), "{:#?}", output.diagnostics);
        let warnings: Vec<_> = output
            .diagnostics
            .iter()
            .filter(|d| d.code == "unreachable_match_arm")
            .collect();
        assert_eq!(
            warnings.len(),
            usize::from(warn),
            "{:#?}",
            output.diagnostics
        );
        if let [warning] = warnings.as_slice() {
            assert_eq!(warning.severity, Severity::Warning);
            let (start, end) = warning.span.unwrap();
            assert_eq!(
                &format!("@fret(1)\n{input}")[start as usize..end as usize],
                ".A(false)"
            );
        }
    }
}

#[test]
fn nested_nullable_tuple_and_named_payload_patterns_share_coverage() {
    let mut fs = MemoryPackageFs::new();
    let source = r#"
enum Inner { Flag(Bool), Empty }
enum Outer { Data(flag: Inner?, enabled: Bool), Unit }
export component App(value: (Outer?, Bool)) {
    let result = match value {
        (null, _) => 0,
        (.Unit, _) => 1,
        (.Data(flag: null, ...), _) => 2,
        (.Data(flag: .Empty, ...), _) => 3,
        (.Data(flag: .Flag(true | false), enabled: false), _) => 4,
        (.Data(flag: .Flag(_), enabled: true), true | false) => 5,
    }
    text(f"{result}")
}
"#;
    let manifest = "[lints]\nunreachable_match_arm = 'deny'\n";
    let output = compile(&mut fs, source, manifest);
    assert!(output.fretb.is_some(), "{:#?}", output.diagnostics);
    let partial = source.replace(".Flag(true | false)", ".Flag(true)");
    fails(compile(&mut fs, &partial, manifest), "E213");
}

#[test]
fn theme_inheritance_and_token_cycles_are_distinguished_from_invalid_slots() {
    let mut fs = MemoryPackageFs::new();
    for source in [
        "tokens Palette as palette { a: Length = $palette.b; b: Length = $palette.a }\n",
        "tokens Palette { pad: Length = 4dp }\ntheme light for Palette extends dark { pad = 6dp }\ntheme dark for Palette extends light { pad = 8dp }\n",
    ] {
        fails(compile(&mut fs, source, ""), "E409");
    }
    for source in [
        "tokens Palette { pad: Length = 50% }\n",
        "tokens Palette { pad: Length = 4dp }\ntheme dark for Palette { missing = 8dp }\n",
    ] {
        fails(compile(&mut fs, source, ""), "E413");
    }
    let acyclic = r#"
export tokens Palette as palette { base: Color = srgba(0.2, 0.3, 0.4, 1.0); accent: Color = $palette.base }
theme light for Palette { base = #fefefe }
theme lighter for Palette extends light { base = with_alpha(#fff, 0.8) }
export component App() { row(bg: $palette.accent) @theme(apply: lighter) }
"#;
    let output = compile(&mut fs, acyclic, "");
    assert!(output.fretb.is_some(), "{:#?}", output.diagnostics);
}

#[test]
fn live_reads_are_rejected_in_skins_and_keyframes() {
    let mut fs = MemoryPackageFs::new();
    fails(
        compile(
            &mut fs,
            "extern value: Number\nskin Faded { opacity: value }\n",
            "",
        ),
        "E416",
    );
    fails(
        compile(
            &mut fs,
            "extern value: Number\nkeyframes fade { to { opacity: value } }\n",
            "",
        ),
        "E417",
    );
}

#[test]
fn reads_of_unbacked_inout_follow_short_circuit_presence_facts() {
    let mut fs = MemoryPackageFs::new();
    let relay = r#"
component Relay(inout value: Bool) {
    if is_provided(value) && value { row }
    if !is_provided(value) || value { row }
    row(wrap: is_provided(value) ? value : false)
}
export component App() { Relay() }
"#;
    let output = compile(&mut fs, relay, "");
    assert!(output.fretb.is_some(), "{:#?}", output.diagnostics);
    fails(
        compile(
            &mut fs,
            &relay.replace("is_provided(value) && value", "is_provided(value) || value"),
            "",
        ),
        "E415",
    );
}

#[test]
fn sources_check_declared_fonts_assets_and_canonical_message_keys() {
    let mut fs = MemoryPackageFs::new();
    fails(
        compile(
            &mut fs,
            "export component App() { text(\"text\", font_family: \"Missing\") }",
            "",
        ),
        "E605",
    );
    fails(
        compile(
            &mut fs,
            "export component App() { image(\"assets/missing.png\") }",
            "",
        ),
        "E606",
    );
    fs.insert_text("ui/locales/en-US.ftl", "known = Hello {$who}\n");
    let manifest = "[i18n]\ncanonical = 'locales/en-US.ftl'\n";
    fails(
        compile(
            &mut fs,
            "export component App() { text(t(\"unknown\")) }",
            manifest,
        ),
        "E607",
    );
    fails(
        compile(
            &mut fs,
            "export component App() { text(t(\"known\", args: { name: \"A\" })) }",
            manifest,
        ),
        "E607",
    );
    fails(
        compile(
            &mut fs,
            "export component App(code: Secret<String>) { text(t(\"known\", args: { who: code })) }",
            manifest,
        ),
        "E501",
    );
}
