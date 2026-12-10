use fret_core::{Direction, UiTree};
use fret_data::{BlueprintError, DataStore, UiBlueprint, UiValue};
use fret_fluent::{FluentCatalog, FluentLocalizer};

const MANIFEST: &str = r#"
[package]
name = "inventory"
version = "1.0.0"
role = "app"
entry = "src/main.fret"

[i18n]
canonical = "locales/en.ftl"
locales = ["ar"]
"#;

const SOURCE: &str = r#"@fret(1)
extern readonly count: Int = "inventory.count"

export component Main() {
    text &caption(t("items", args: { count: count }))
}
"#;

const ENGLISH: &str = "items = Items: { $count }\n";
const ARABIC: &str = "items = العناصر: { $count }\n";

fn package(source: &str) -> Result<UiBlueprint, BlueprintError> {
    UiBlueprint::from_package_files(
        "inventory",
        [
            ("inventory/fret.toml", MANIFEST),
            ("inventory/src/main.fret", source),
            ("inventory/locales/en.ftl", ENGLISH),
            ("inventory/locales/ar.ftl", ARABIC),
        ]
        .map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())),
    )
}

fn install(store: &mut DataStore, locale: &str, source: &str) {
    let catalog = FluentCatalog::new(locale, [source]).unwrap();
    store.set_localizer(Some(Box::new(FluentLocalizer::new(catalog))));
}

#[test]
fn package_catalog_tracks_extern_values_and_fluent_locale() {
    let module = package(SOURCE).unwrap().compile(&[]).unwrap();
    assert!(module.fretb_bytes().is_some());
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let count = store.path("inventory.count");
    assert!(store.set(count, UiValue::I64(1)));
    install(&mut store, "en", ENGLISH);
    store.flush(&mut tree);
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let caption = mount.named_node("caption").unwrap();
    assert_eq!(tree.text_content(caption).unwrap().as_str(), "Items: 1");
    assert_eq!(
        (tree.root_locale(), tree.root_direction()),
        (Some("en"), Direction::Ltr)
    );

    assert!(store.set(count, UiValue::I64(9_007_199_254_740_993)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.text_content(caption).unwrap().as_str(),
        "Items: 9007199254740993"
    );

    install(&mut store, "ar-EG", ARABIC);
    store.flush(&mut tree);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        (tree.root_locale(), tree.root_direction()),
        (Some("ar-EG"), Direction::Rtl)
    );
    assert_eq!(
        tree.text_content(caption).unwrap().as_str(),
        "العناصر: 9007199254740993"
    );

    install(&mut store, "de", "items = Anzahl: { $count }");
    store.flush(&mut tree);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        (tree.root_locale(), tree.root_direction()),
        (Some("de"), Direction::Ltr)
    );
    assert_eq!(
        tree.text_content(caption).unwrap().as_str(),
        "Items: 9007199254740993"
    );
}

#[test]
fn package_compiler_rejects_a_missing_catalog_argument() {
    let source = SOURCE.replace(r#"t("items", args: { count: count })"#, r#"t("items")"#);
    let error = package(&source).unwrap_err();
    assert!(error.to_string().contains("E607"), "{error}");
}
