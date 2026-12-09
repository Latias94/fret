use std::collections::BTreeSet;

use fret_compiler::{
    CompileOptions, MemoryPackageFs, Severity, blake3_128_domain, compile_package,
};
use fret_loader::{BundleRole, MountProfile, SafeBytes, SectionKind, verify_fretb_envelope};

const APP: &str = r#"
[package]
name = "localized_app"
version = "1.0.0"
role = "app"
entry = "src/main.fret"

[i18n]
canonical = "locales/en.ftl"
locales = ["fr"]
"#;

fn fixture() -> MemoryPackageFs {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("app/fret.toml", APP);
    fs.insert_text(
        "app/src/main.fret",
        "@fret(1)\nexport component App() {\n    text(t(\"shared.name\"))\n}\n",
    );
    fs.insert_text("app/locales/fr.ftl", "shared.name = Bonjour\n");
    fs
}

fn string(pool: &SafeBytes<'_>, id: u32) -> String {
    let index = 32 + id as usize * 8;
    let offset = pool.u32_le(index).unwrap() as usize;
    let len = pool.u32_le(index + 4).unwrap() as usize;
    let data = 32 + pool.u32_le(0).unwrap() as usize * 8;
    std::str::from_utf8(pool.slice(data + offset, len).unwrap())
        .unwrap()
        .to_owned()
}

#[test]
fn same_key_in_app_and_library_retains_separate_translations() {
    let mut fs = fixture();
    fs.insert_text(
        "app/fret.toml",
        format!("{APP}\n[dependencies]\nlabels = {{ path = '../labels' }}\n"),
    );
    fs.insert_text(
        "app/src/main.fret",
        r#"@fret(1)
import { Label } from "labels"

export component App() {
    col {
        text(t("shared.name", args: { count: 2 }))
        Label()
    }
}
"#,
    );
    fs.insert_text("app/locales/en.ftl", "shared.name = App { $count }\n");
    fs.insert_text("app/locales/fr.ftl", "shared.name = Appli { $count }\n");
    fs.insert_text(
        "labels/fret.toml",
        r#"
[package]
name = "labels"
version = "1.0.0"
role = "library"

[exports]
"." = "src/label.fret"

[i18n]
canonical = "locales/en.ftl"
locales = ["fr"]
"#,
    );
    fs.insert_text(
        "labels/src/label.fret",
        r#"@fret(1)
export component Label() {
    text(t("shared.name"))
}
"#,
    );
    fs.insert_text("labels/locales/en.ftl", "shared.name = Library\n");
    fs.insert_text("labels/locales/fr.ftl", "shared.name = Bibliothèque\n");

    let opts = CompileOptions::default();
    let output = compile_package(&fs, "app", None, &opts);
    assert!(
        output
            .diagnostics
            .iter()
            .all(|diag| diag.severity != Severity::Error),
        "{:#?}",
        output.diagnostics
    );
    assert!(output.usage.used_i18n_keys.contains("shared.name"));
    let bytes = output.fretb.unwrap();
    let (header, sections) = verify_fretb_envelope(
        &bytes,
        None,
        &MountProfile::default(),
        blake3_128_domain,
        |_, _| false,
    )
    .unwrap();
    assert_eq!(header.role, BundleRole::App);
    let section = |kind| {
        sections
            .iter()
            .flatten()
            .find(|section| section.kind == kind)
            .unwrap()
            .slice(&bytes)
            .unwrap()
    };
    let pool = SafeBytes(section(SectionKind::StringAndSymPool));
    let catalog = SafeBytes(section(SectionKind::I18nCatalog));
    assert_eq!(catalog.u32_le(0), Some(2));
    let mut groups = BTreeSet::new();
    for offset in [16, 20] {
        let record = 24 + catalog.u32_le(offset).unwrap() as usize;
        assert_eq!(
            string(&pool, catalog.u32_le(record).unwrap()),
            "shared.name"
        );
        assert_eq!(catalog.u16_le(record + 4), Some(2));
        let arg_count = catalog.u16_le(record + 6).unwrap();
        let mut locale = record + 12 + usize::from(arg_count) * 4;
        let mut literals = Vec::new();
        for expected in ["en", "fr"] {
            assert_eq!(string(&pool, catalog.u32_le(locale).unwrap()), expected);
            assert_eq!(catalog.u8_at(locale + 10), Some(1));
            literals.push(string(&pool, catalog.u32_le(locale + 11).unwrap()));
            locale += 8 + catalog.u32_le(locale + 4).unwrap() as usize;
        }
        groups.insert((arg_count, literals));
    }
    assert_eq!(
        groups,
        BTreeSet::from([
            (0, vec!["Library".to_owned(), "Bibliothèque".to_owned()]),
            (1, vec!["App ".to_owned(), "Appli ".to_owned()]),
        ])
    );
    assert!(!(0..pool.u32_le(0).unwrap()).any(|id| string(&pool, id).contains("{ $count }")));
    assert_eq!(compile_package(&fs, "app", None, &opts).fretb, Some(bytes));
}

#[test]
fn reports_malformed_translation_at_its_ftl_byte_offset() {
    let mut fs = fixture();
    fs.insert_text("app/locales/en.ftl", "shared.name = Hello\n");
    let translation = "shared.name = 日本語 { NUMBER($count) }\n";
    fs.insert_text("app/locales/fr.ftl", translation);

    let output = compile_package(&fs, "app", None, &CompileOptions::default());
    assert!(output.fretb.is_none());
    let expected = translation.find("NUMBER").unwrap() as u32;
    assert!(
        output.diagnostics.iter().any(|diag| diag.code == "E607"
            && diag.path.ends_with("locales/fr.ftl")
            && diag.span == Some((expected, expected + 1))),
        "{:#?}",
        output.diagnostics
    );
}
