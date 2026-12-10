use std::{collections::BTreeSet, sync::Arc};

use fret_core::{UiTree, layout::Length};
use fret_data::{
    DataStore, PathPrivacy, UiValue,
    asset::{AssetBytes, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint},
    parse_blueprint,
    patch::{CompiledModule, MountOptions},
};
use fret_tooling::stress::{StressVariant, synthesize};

const ENTRY: &[u8] = br#"@fret(1)
import "library.fret" as lib
extern readonly records: List<lib::Record>? = "host.records"
extern readonly visible: Bool = "host.visible"
extern readonly secret passphrase: String = "host.passphrase"
export template Main {
    col {
        lib::RecordList(records: records)
        lib::RecordList(records: [], heading: "Authored actual")
        if (visible) { text("Visible") }
    }
}
"#;

const LIBRARY: &[u8] = br#"@fret(1)
export enum Status { Ready, Error(String) }
export struct Identity { code: String }
export struct Record {
    identity: Identity
    label: String
    ordinal: u64
    offset: Vec3
    width: Length
    stats: Map<u64>
    status: Status
    style: String = "default"
}
export template RecordList {
    param records: List<Record>? = null
    param heading: String = "Authored default"
    col {
        text(heading)
        for row in (records) key (row.identity.code) {
            text(row.label)
        }
    }
}
"#;

fn imported_module() -> Arc<CompiledModule> {
    let roots = PackageRoots::new();
    let uri = roots.resolve("main.fret").unwrap();
    let mut assets = MemoryAssetProvider::new(roots);
    assets
        .insert("main.fret", AssetBytes::Static(ENTRY))
        .unwrap();
    assets
        .insert("library.fret", AssetBytes::Static(LIBRARY))
        .unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &uri).unwrap() else {
        panic!("in-memory assets must be ready");
    };
    blueprint.compile(&[]).unwrap()
}

fn field<'a>(value: &'a UiValue, name: &str) -> &'a UiValue {
    &value.as_object().unwrap()[name]
}

fn key(record: &UiValue) -> &str {
    field(field(record, "identity"), "code").as_str().unwrap()
}

#[test]
fn typed_imported_records_mount_in_all_six_variants() {
    let compiled = imported_module();
    let fixtures =
        StressVariant::ALL.map(|variant| synthesize(&compiled, "Main", variant).unwrap());
    let rows = fixtures
        .each_ref()
        .map(|fixture| fixture.host_data["host.records"].as_list().unwrap());
    let [empty, dense, overflow, rtl, text_scale, contrast] = rows;
    assert!(empty.is_empty());
    assert!(dense.len() > 1 && overflow.len() > dense.len());
    assert_eq!(dense, text_scale);
    assert_eq!(dense, contrast);
    assert_eq!(dense.len(), rtl.len());
    assert!(field(&overflow[0], "label").as_str().unwrap().len() > 150);
    assert!(field(&rtl[0], "label").as_str().unwrap().contains("معاينة"));
    assert_eq!(
        dense.iter().map(key).collect::<Vec<_>>(),
        overflow[..dense.len()].iter().map(key).collect::<Vec<_>>()
    );
    assert_eq!(
        dense.iter().map(key).collect::<Vec<_>>(),
        rtl.iter().map(key).collect::<Vec<_>>()
    );
    assert_eq!(
        overflow.iter().map(key).collect::<BTreeSet<_>>().len(),
        overflow.len()
    );
    assert!(matches!(field(&dense[0], "ordinal"), UiValue::U64(1)));
    assert!(matches!(field(&dense[0], "offset"), UiValue::Vec3(_)));
    assert!(matches!(
        field(&dense[0], "width"),
        UiValue::Length(Length::Px(_))
    ));
    assert!(matches!(
        field(field(&dense[0], "stats"), "sample-0001"),
        UiValue::U64(1)
    ));
    assert_eq!(field(&dense[0], "status").as_str(), Some("Ready"));
    assert!(
        field(field(&dense[1], "status"), "Error")
            .as_str()
            .is_some()
    );
    assert_eq!(field(&dense[0], "style").as_str(), Some("default"));
    assert_eq!(
        fixtures[2],
        synthesize(&imported_module(), "Main", StressVariant::Overflow).unwrap()
    );

    for (variant, fixture) in StressVariant::ALL.into_iter().zip(fixtures) {
        assert!(
            fixture.limits.is_empty(),
            "{variant:?}: {:?}",
            fixture.limits
        );
        let mut store = DataStore::new();
        let mut tree = UiTree::new();
        assert_eq!(fixture.install_host_data(&mut store).len(), 3);
        let secret = store.find_path("host.passphrase").unwrap();
        assert_eq!(store.privacy(secret), Some(PathPrivacy::Secret));
        assert_eq!(store.public_value(secret), None);
        let synthetic = store.get(secret).unwrap().as_str().unwrap();
        assert!(synthetic.is_empty() || synthetic.starts_with("stress-only-not-a-secret-"));
        let mounted = compiled
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let text: Vec<_> = mounted
            .live_nodes()
            .filter_map(|node| mounted.active_prop(&store, node, "value"))
            .collect();
        for authored in ["Authored default", "Authored actual"] {
            assert!(text.contains(&authored.into()), "{variant:?}: {text:?}");
        }
        assert_eq!(
            text.contains(&"Visible".into()),
            variant != StressVariant::Empty
        );
        assert_eq!(store.public_value(secret), None);
    }
}

#[test]
fn variants_expose_independent_presentation_axes() {
    let slugs: BTreeSet<_> = StressVariant::ALL
        .into_iter()
        .map(StressVariant::as_str)
        .collect();
    assert_eq!(slugs.len(), StressVariant::ALL.len());
    for variant in StressVariant::ALL {
        assert_eq!(variant.rtl(), variant == StressVariant::Rtl);
        assert_eq!(
            variant.text_scale(),
            if variant == StressVariant::TextScale2x {
                2.0
            } else {
                1.0
            }
        );
        assert_eq!(
            variant.high_contrast(),
            variant == StressVariant::HighContrast
        );
    }
}

#[test]
fn text_and_list_state_are_seeded_through_live_owners() {
    let compiled = parse_blueprint(
        r#"@fret(1)
export struct Item { id: Int; label: String }
state rows: List<Item> = []
state range: List<Number> = [0.25, 0.75]

template Panel {
    state note: String = "Original note"
    text(note)
}
template Main {
    state title: String = "Original title"
    col {
        text(title)
        text(f"Range has {len(range)} entries")
        for row in (rows) key (row.id) { text(row.label) }
        Panel
        Panel
    }
}
template Other {
    state title: String = "Unrelated title"
    text(title)
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let fixture = synthesize(&compiled, "Main", StressVariant::Dense).unwrap();
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let mut mounted = compiled
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    assert!(fixture.host_data.is_empty());
    assert!(fixture.limits.is_empty(), "{:?}", fixture.limits);
    assert!(fixture.install_local_state(&mounted, &mut store).is_empty());
    mounted.flush(&mut tree, &mut store).unwrap();

    let row_path = store
        .find_path(&mounted.namespace().qualify("rows"))
        .unwrap();
    let range_path = store
        .find_path(&mounted.namespace().qualify("range"))
        .unwrap();
    let rows = store.get(row_path).unwrap().as_list().unwrap();
    assert!(rows.len() > 1);
    assert_eq!(store.get(range_path).unwrap().as_list().unwrap().len(), 2);
    assert_eq!(
        mounted.get_local(&store, mounted.root_instance(), "title"),
        Some(&"Sample title".into())
    );
    let text: Vec<_> = mounted
        .live_nodes()
        .filter_map(|node| mounted.active_prop(&store, node, "value"))
        .collect();
    assert_eq!(
        text.iter()
            .filter(|value| value.as_str() == Some("Sample note"))
            .count(),
        2
    );
    assert!(text.contains(&field(&rows[0], "label").clone()));
}

#[test]
fn finite_keys_and_nested_bounds_preserve_mountable_row_sets() {
    let compiled = parse_blueprint(
        r#"@fret(1)
export enum Band { Low, Mid, High }
export struct Child { id: u64; label: String }
export struct Row {
    band: Band
    children: List<Child>
}
extern readonly rows: List<Row>
extern readonly bands: List<Band>
template Main {
    col {
        for row in (rows) key (row.band) {
            for child in (row.children) key (child.id) @bounded(max: 1) {
                text(child.label)
            }
        }
        for band in (bands) key (band.self) {
            text("Band")
        }
    }
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let fixture = synthesize(&compiled, "Main", StressVariant::Overflow).unwrap();
    let rows = fixture.host_data["rows"].as_list().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        fixture.host_data["bands"].as_list().unwrap(),
        ["Low".into(), "Mid".into(), "High".into()]
    );
    assert!(
        rows.iter()
            .all(|row| field(row, "children").as_list().unwrap().len() == 1)
    );
    assert!(
        fixture
            .limits
            .iter()
            .any(|limit| limit.name == "rows" && limit.reason.contains("finite key"))
    );
    let mut store = DataStore::new();
    fixture.install_host_data(&mut store);
    compiled
        .mount(
            &mut UiTree::new(),
            &mut store,
            "Main",
            MountOptions::default(),
        )
        .unwrap();
}

#[test]
fn reports_missing_host_capabilities_without_forging_handles_or_writers() {
    let compiled = parse_blueprint(
        r#"@fret(1)
extern readonly textures: Texture?
extern readonly shader: Material @codec("registered-material-id")
extern readonly unknown_rows: List<Value>
template Main {
    param inout! caption: String
    text(caption)
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let fixture = synthesize(&compiled, "Main", StressVariant::Dense).unwrap();
    assert_eq!(fixture.host_data["textures"], UiValue::Null);
    assert_eq!(fixture.host_data["shader"], UiValue::I64(0));
    assert!(
        fixture.host_data["unknown_rows"]
            .as_list()
            .unwrap()
            .is_empty()
    );
    let limited: Vec<_> = fixture
        .limits
        .iter()
        .map(|limit| limit.name.as_str())
        .collect();
    assert_eq!(
        limited,
        ["Main::caption", "shader", "textures", "unknown_rows"]
    );
    assert!(synthesize(&compiled, "Missing", StressVariant::Dense).is_err());
}
