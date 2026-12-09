use fret_compiler::{
    CompileOptions, CompileOutput, MemoryPackageFs, Severity, Taint, blake3_128_domain,
    compile_package,
};
use fret_loader::{
    MountProfile, SafeBytes, SectionKind, TAINT_CONTAINS_SECRET, TAINT_OUTER_SECRET, TAINT_PUBLIC,
    verify_fretb_envelope,
};

fn check(body: &str, lints: &str) -> CompileOutput {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "ui/fret.toml",
        format!("[package]\nname = 'ui'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[lints]\n{lints}"),
    );
    let source = format!("@fret(1)\n{body}");
    let parsed = fret_syntax::parse(&source);
    assert!(parsed.is_ok(), "{:#?}", parsed.diagnostics());
    fs.insert_text("ui/src/main.fret", source);
    compile_package(&fs, "ui", None, &CompileOptions::default())
}

fn assert_error(source: &str, code: &str) {
    let output = check(source, "security = 'allow'");
    assert!(
        output
            .diagnostics
            .iter()
            .any(|d| d.code == code && d.severity == Severity::Error && d.span.is_some()),
        "expected {code}: {:#?}",
        output.diagnostics
    );
    assert!(output.fretb.is_none());
}

#[test]
fn outer_secret_values_cannot_control_structure_or_leak_into_properties() {
    for (parameters, body) in [
        ("s: Secret<Bool>", "if s { row }"),
        ("s: Secret<Bool>", "let output = s ? 1 : 0"),
        ("s: Secret<Bool>", "row { when s { opacity: 0.5 } }"),
        ("s: Secret<String?>", "if let v = s { row }"),
        ("s: Secret<String?>", "if s != null { row }"),
        ("s: Secret<String?>", "let output = s ?? \"public\""),
        (
            "s: Secret<Bool>",
            "let output = match s { true => 1, _ => 0 }",
        ),
        ("s: Secret<List<Int>>", "for item in s key item { row }"),
        ("s: Secret<List<Int>>", "let output = [...s]"),
        ("s: Secret<List<Int>>", "let output = s[0]"),
        ("s: Secret<Int>", "for item in [1, 2] key s { row }"),
        ("s: Secret<Length>", "row(w: s)"),
        ("s: Secret<Color>", "row(bg: s)"),
        ("s: Secret<Number>", "row(transform: { scale: s })"),
        ("s: Secret<String>", "row(font_family: s)"),
        ("s: Secret<Bool>", "row(skin: Chip(enabled: s))"),
        ("s: Secret<String>", "text(s)"),
        (
            "s: Secret<String>",
            "text(s, w: 100dp, truncate: true, max_lines: 2)",
        ),
    ] {
        let source = format!(
            "skin Chip(enabled: Bool = false) {{ when enabled {{ opacity: 0.5 }} }}\nexport component App({parameters}) {{\n    {body}\n}}\n"
        );
        assert_error(&source, "E501");
    }
}

#[test]
fn contains_secret_keeps_public_fields_and_outer_presence_available() {
    assert_eq!(Taint::Public as u8, TAINT_PUBLIC);
    assert_eq!(Taint::ContainsSecret as u8, TAINT_CONTAINS_SECRET);
    assert_eq!(Taint::OuterSecret as u8, TAINT_OUTER_SECRET);
    let source = r#"
struct Account { enabled: Bool, id: Int, code: Secret<String> }
action submit(account: Account) = "ui.submit"
component Code(value: Secret<String>) {
    text(value, w: 120dp, truncate: true)
}
export component App(accounts: List<Account>, active: Account?, guest: Secret<String>?) {
    col {
        if let account = active {
            if account.enabled {
                Code(value: account.code)
                row { on press => emit submit(account: account) }
            }
        }
        for account in accounts key account.id {
            text(f"{account.id}")
        }
        if guest != null {
            Code(value: guest ?? "guest")
        }
    }
}
"#;
    let output = check(source, "");
    assert!(output.fretb.is_some(), "{:#?}", output.diagnostics);
}

#[test]
fn secret_equality_and_generic_specialization_cannot_launder_secrets() {
    for source in [
        r#"export component App(code: Secret<String>) { if code == "guess" { row } }"#,
        r#"
struct Pair { id: Int, code: Secret<String> }
export component App(left: Pair, right: Pair) { if left == right { row } }
"#,
        r#"
component Read<T>(value: T) { if value { row } }
export component App(code: Secret<Bool>) { Read(value: code) }
"#,
        r#"
fn test<T>(value: T) -> Bool = value ? true : false
export component App(code: Secret<Bool>) { row(wrap: test(code)) }
"#,
        r#"
struct Packet<T> { flag: T }
type Inbox<T> = List<Packet<T>>
fn test<T>(values: Inbox<T>) -> Bool = values[0].flag ? true : false
export component App(codes: Inbox<Secret<Bool>>) { row(wrap: test(codes)) }
"#,
        r#"
component Read<T>(values: List<T>) {
    for value, index in values key index { if value { row } }
}
export component App(codes: List<Secret<Bool>>) { Read(values: codes) }
"#,
    ] {
        assert_error(source, "E501");
    }
}

#[test]
fn text_and_inline_spans_require_explicit_null_handling_at_both_layers() {
    for (ty, content) in [
        ("Secret<String>?", "text(value, w: 100dp, truncate: true)"),
        ("Secret<String?>", "text(value, w: 100dp, truncate: true)"),
        (
            "Secret<String>?",
            "rich_text(rich([span(value)]), w: 100dp, h: 30dp)",
        ),
        (
            "Secret<RichSpan>?",
            "rich_text(rich([value]), w: 100dp, h: 30dp)",
        ),
    ] {
        assert_error(
            &format!("export component App(value: {ty}) {{ {content} }}"),
            "E205",
        );
    }
}

#[test]
fn relative_secret_text_sizes_require_extrinsic_parent_axes() {
    for width in ["1fr", "50%", ".fill", "clamp(20dp, 50%, 120dp)", "pct(0.5)"] {
        let source = format!(
            "export component App(value: Secret<String>) {{\n    row(w: .fit, h: 48dp) {{\n        text(value, w: {width}, truncate: true)\n    }}\n}}"
        );
        assert_error(&source, "E501");
        let fixed = check(&source.replace("w: .fit", "w: 240dp"), "");
        assert!(
            fixed.diagnostics.is_empty(),
            "{width}: {:#?}",
            fixed.diagnostics
        );
        assert!(fixed.fretb.is_some());
    }

    let source = r#"
export component App(value: Secret<String>) {
    col(w: 240dp, h: .fit) {
        row(w: 50%, h: 1fr) {
            rich_text(rich([span(value)]), w: .fill, h: 50%, max_lines: 2)
        }
    }
}
"#;
    assert_error(source, "E501");
    let fixed = check(&source.replace("h: .fit", "h: 96dp"), "");
    assert!(fixed.diagnostics.is_empty(), "{:#?}", fixed.diagnostics);
    assert!(fixed.fretb.is_some());
}

#[test]
fn relative_secret_text_in_fills_uses_the_slot_parent_axis() {
    let source = r#"
component Panel(flag: Bool) {
    if flag {
        row(w: 50%) { slot title }
    } else {
        row(w: 120dp) { slot title }
    }
}
export component App(value: Secret<String>, flag: Bool) {
    row(w: 240dp) {
        Panel(flag: flag) { fill title { text(value, w: 1fr, truncate: true) } }
    }
}
"#;
    for invalid in [
        source.replace("w: 240dp", "w: .fit"),
        source.replace("w: 120dp", "w: .fit"),
    ] {
        assert_error(&invalid, "E501");
    }
    let fixed = check(source, "");
    assert!(fixed.diagnostics.is_empty(), "{:#?}", fixed.diagnostics);
    assert!(fixed.fretb.is_some());
}

#[test]
fn secret_controller_locks_its_verified_root_in_rom() {
    let source = r#"
export component Input(value: Secret<String>, ...root: Props<Layout>) wraps headless::TextInput {
    let caption = "public"
    row &host(...root, w: 100dp) {
        text(caption)
    }
}
"#;
    let output = check(source, "");
    assert!(output.diagnostics.is_empty(), "{:#?}", output.diagnostics);
    let bytes = output.fretb.unwrap();
    let (_, sections) = verify_fretb_envelope(
        &bytes,
        None,
        &MountProfile::default(),
        blake3_128_domain,
        |_, _| false,
    )
    .unwrap();
    let rom = SafeBytes(
        sections
            .into_iter()
            .flatten()
            .find(|section| section.kind == SectionKind::TemplateRom)
            .unwrap()
            .slice(&bytes)
            .unwrap(),
    );
    assert_eq!(rom.u32_le(0), Some(1));
    let node_count = rom.u32_le(28).unwrap();
    let mut offset = 32;
    let mut nodes = Vec::new();
    for _ in 0..node_count {
        if rom.u16_le(offset) == Some(fret_syntax::SyntaxKind::Node as u16) {
            nodes.push(rom.u16_le(offset + 16).unwrap());
        }
        let refs = usize::from(rom.u16_le(offset + 2).unwrap());
        let words = usize::from(rom.u16_le(offset + 18).unwrap());
        offset += 20 + (refs + words) * 4;
    }
    const SECRET_LOCK: u16 = (1 << 2) | (1 << 3) | (1 << 4) | (1 << 12) | (1 << 13);
    assert_eq!(nodes, [SECRET_LOCK, 1 << 1]);

    let caller = source.replace("w: 100dp", "w: 50%")
        + r#"
export component App(value: Secret<String>) {
    row(w: .fit) { Input(value: value) }
}
"#;
    assert_error(&caller, "E501");
    let fixed = check(&caller.replace("w: .fit", "w: 240dp"), "");
    assert!(fixed.fretb.is_some(), "{:#?}", fixed.diagnostics);
}

#[test]
fn writable_contexts_and_forwarding_chains_preserve_declared_taint() {
    let prefix = r#"
context public_text: String
context private_text: Secret<String>
component Reader(inout value: Secret<String> = "idle") {
    text(value, w: 100dp, truncate: true)
}
struct Private { value: Secret<String> }
export component App(inout upstream: Private, inout hidden: Secret<String>) {
    state public_value: String = "public"
    state private_value: Secret<String> = "private"
"#;
    for body in [
        "provide public_text <=> private_value",
        "provide public_text <=>? hidden ?? public_value",
        "provide private_text <=>? hidden ?? public_value",
        "consume private_text as value: String = \"fallback\"",
        "row { on press => emit write_intent(hidden ?? public_value, \"payload\") }",
    ] {
        assert_error(&format!("{prefix}{body}\nrow\n}}"), "E501");
    }
    let output = check(
        &format!(
            r#"{prefix}
    provide private_text <=>? upstream.value ?? private_value
    Reader(value <=>? upstream.value ?? "idle")
    row {{ on press => emit write_intent(hidden ?? private_value, "payload") }}
}}
"#
        ),
        "",
    );
    assert!(output.fretb.is_some(), "{:#?}", output.diagnostics);
}

#[test]
fn rejects_nested_secret_and_illegal_format_precision() {
    assert_error(
        "export component App(value: Secret<Secret<String>>) { row }",
        "E506",
    );
    for ty in [
        "Int",
        "String",
        "Secret<Int>",
        "Secret<String>",
        "Number?",
        "Secret<Number?>",
    ] {
        let source = format!(
            r#"export component App(value: {ty}) {{ text(f"{{value:.2}}", w: 100dp, truncate: true) }}"#
        );
        assert_error(&source, "E210");
    }
}

#[test]
fn security_lints_obey_rule_levels_and_group_forbid() {
    for (rule, source) in [
        (
            "overbroad_secret_struct",
            "struct Person { id: Int, name: String }\nexport component App(person: Secret<Person>) { row }",
        ),
        (
            "redundant_coalesce_or_opt_chain",
            "export component App(value: String) { text(value ?? \"fallback\") }",
        ),
        (
            "unreachable_match_arm",
            "export component App(value: Bool) { text(match value { true => \"yes\", true => \"duplicate\", false => \"no\" }) }",
        ),
        (
            "redundant_secret_wrap",
            "export component App(value: Secret<String>) { text(secret(value), w: 100dp, truncate: true) }",
        ),
    ] {
        for (lints, expected) in [
            (format!("{rule} = 'allow'"), None),
            (format!("{rule} = 'warn'"), Some(Severity::Warning)),
            (format!("{rule} = 'deny'"), Some(Severity::Error)),
            (
                format!("security = 'forbid'\n{rule} = 'allow'"),
                Some(Severity::Error),
            ),
        ] {
            let output = check(source, &lints);
            assert_eq!(
                output
                    .diagnostics
                    .iter()
                    .find(|d| d.code == rule)
                    .map(|d| d.severity),
                expected,
                "{rule}: {:#?}",
                output.diagnostics
            );
            assert_eq!(
                output.fretb.is_some(),
                expected != Some(Severity::Error),
                "{rule}: {:#?}",
                output.diagnostics
            );
        }
    }
}

#[test]
fn event_handlers_and_slot_fills_keep_the_declared_payload_types() {
    let source = r#"
action send(payload: Secret<String>)
action publish(payload: String)
component Relay<T>(value: T) {
    event delivered(payload: T)
    row { on press => emit self::delivered(payload: value) }
    slot caption(content: value)
}
export component App(code: Secret<String>) {
    Relay(value: code) {
        on delivered(payload: received) => emit send(payload: received)
        fill caption(content: local) { text(local, w: 120dp, truncate: true) }
    }
}
"#;
    let output = check(source, "");
    assert!(output.fretb.is_some(), "{:#?}", output.diagnostics);
    assert_error(
        &source.replace(
            "emit send(payload: received)",
            "emit publish(payload: received)",
        ),
        "E501",
    );
    assert_error(
        &source.replace(
            "text(local, w: 120dp, truncate: true)",
            r#"if local == "guess" { row }"#,
        ),
        "E501",
    );
    assert_error(
        &source.replace(
            "emit send(payload: received)",
            "emit send(misspelled: received)",
        ),
        "E205",
    );
}
