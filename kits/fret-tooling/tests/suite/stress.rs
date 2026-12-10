use std::{collections::BTreeSet, path::Path, sync::Arc};

use fret_core::{UiTree, layout::Length};
use fret_data::{
    DataStore, PathPrivacy, UiValue,
    asset::{AssetBytes, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint},
    parse_blueprint,
    patch::{CompiledModule, MountOptions},
};
use fret_tooling::{
    project::{MemoryPackageFs, compile_project},
    stress::{
        StressVariant, parameter_fixture, project_parameter_fixture, synthesize, synthesize_project,
    },
};

const ENTRY: &[u8] = br#"@fret(1)
import "./library.fret" as lib
extern readonly records: lib::Entries<lib::Record>? = "host.records"
extern readonly visible: Bool = "host.visible"
extern readonly secret passphrase: String = "host.passphrase"
export component Main() {
    col {
        lib::RecordList(records: records ?? [])
        lib::RecordList(records: [], heading: "Authored actual")
        if (visible) { text("Visible") }
    }
}
"#;

const LIBRARY: &[u8] = br#"@fret(1)
export enum Status { Ready, Error(String), Progress(current: Int, total: Int) }
export type Entries<T> = List<T>
export struct Identity { code: String }
export struct Record {
    identity: Identity
    label: String
    ordinal: u64
    offset: (Number, Number, Number)
    width: Length
    stats: List<u64>
    status: Status
    style: String = "default"
}
export component RecordList(records: List<Record> = [], heading: String = "Authored default") {
    col {
        text(heading)
        for row in records key row.identity.code {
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
    assert_eq!(
        field(&dense[0], "offset").as_list().unwrap(),
        [0.625; 3].map(UiValue::F64),
    );
    assert!(matches!(
        field(&dense[0], "width"),
        UiValue::Length(Length::Px(_))
    ));
    assert!(matches!(
        field(&dense[0], "stats").as_list().unwrap()[0],
        UiValue::U64(1)
    ));
    assert_eq!(field(&dense[0], "status"), &UiValue::U64(0));
    let [UiValue::U64(1), error] = field(&dense[1], "status").as_list().unwrap() else {
        panic!("expected the positional enum payload");
    };
    assert!(error.as_str().is_some());
    let [UiValue::U64(2), progress] = field(&dense[2], "status").as_list().unwrap() else {
        panic!("expected the named enum payload");
    };
    assert!(matches!(field(progress, "current"), UiValue::I64(3)));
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
            .mount(&mut tree, &mut store, "Main", tracked())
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

component Panel() {
    state note: String = "Original note"
    text(note)
}
export component Main() {
    state title: String = "Original title"
    col {
        text(title)
        text(f"Range has {len(range)} entries")
        for row in rows key row.id { text(row.label) }
        Panel()
        Panel()
    }
}
export component Other() {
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
        .mount(&mut tree, &mut store, "Main", tracked())
        .unwrap();
    assert!(fixture.host_data.is_empty());
    assert!(fixture.limits.is_empty(), "{:?}", fixture.limits);
    assert!(fixture.install_local_state(&mounted, &mut store).is_empty());
    mounted.flush(&mut tree, &mut store).unwrap();

    let rows = store
        .get(mounted.state_path(None, "rows").unwrap())
        .unwrap()
        .as_list()
        .unwrap();
    assert_eq!(rows.len(), 8);
    let range_path = mounted.state_path(None, "range").unwrap();
    assert_eq!(store.get(range_path).unwrap().as_list().unwrap().len(), 2);
    assert_eq!(
        store.get(mounted.state_path(None, "title").unwrap()),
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
    assert!(text.contains(&"Sample label 01".into()));
    assert!(text.contains(&"Range has 2 entries".into()));
    let mut other_store = DataStore::new();
    let other = compiled
        .mount(&mut UiTree::new(), &mut other_store, "Other", tracked())
        .unwrap();
    assert!(
        fixture
            .install_local_state(&other, &mut other_store)
            .iter()
            .all(|limit| limit.name == "rows")
    );
    let title = other.state_path(None, "title").unwrap();
    assert_eq!(other_store.get(title), Some(&"Unrelated title".into()));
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
export component Main() {
    col {
        for row in rows key row.band {
            for child in row.children key child.id @bounded(max: 1) {
                text(child.label)
            }
        }
        for band in bands key band {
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
        [UiValue::U64(0), UiValue::U64(1), UiValue::U64(2)]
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
    let blueprint = parse_blueprint(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<String>
export component Main(inout! caption: String, heading: String = "Authored heading") {
    col {
        text(caption)
        text(heading)
        scroll_view(w: 100dp, h: 40dp) {
            for value, index in @virtual(rows, extent: 20dp, capacity: 3) {
                text(f"{index}: {value}")
            }
        }
    }
}
"#,
    )
    .unwrap();
    let compiled = blueprint.clone().compile(&[]).unwrap();
    let fixture = synthesize(&compiled, "Main", StressVariant::Dense).unwrap();
    assert!(fixture.host_data.is_empty());
    assert!(
        fixture
            .limits
            .iter()
            .any(|limit| limit.name == "Main::caption" && limit.reason.contains("caller"))
    );
    assert!(
        fixture
            .limits
            .iter()
            .any(|limit| limit.name == "rows" && limit.reason.contains("adapter"))
    );
    assert!(synthesize(&compiled, "Missing", StressVariant::Dense).is_err());

    let (entry, caller) = parameter_fixture(&blueprint, "Main").unwrap();
    assert!(
        caller
            .text()
            .contains("Main(caption <=> fret_stress_fixture0_caption)")
    );
    assert!(!caller.text().contains("fret_stress_fixture0_heading"));
    let wrapped = parse_blueprint(caller.text())
        .unwrap()
        .compile(&[])
        .unwrap();
    let fixture = synthesize(&wrapped, &entry, StressVariant::Dense).unwrap();
    assert_eq!(
        fixture.host_data["fret_stress_fixture0.caption"],
        "Sample fret stress fixture0 caption".into()
    );
    assert!(fixture.limits.iter().all(|limit| limit.name == "rows"));
}

#[test]
fn package_parameter_fixture_uses_the_reexported_components_private_types() {
    let mut fs = MemoryPackageFs::new();
    let entry = "@fret(1)\nexport { Pane as Main } from \"../pane.fret\"\n";
    let pane = r#"@fret(1)
struct Row { id: String }
export component Pane(rows: List<Row>, inout! caption: String) {
    col {
        text(caption)
        for row in rows key row.id { text(row.id) }
    }
}
"#;
    for (path, text) in [
        (
            "app/fret.toml",
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\nrole = \"app\"\nentry = \"src/views/main.fret\"\n",
        ),
        ("app/src/views/main.fret", entry),
        ("app/src/pane.fret", pane),
    ] {
        fs.insert_text(path, text);
    }
    let project =
        compile_project(&fs, Path::new("app"), |path| path.display().to_string()).unwrap();
    let (caller, fixture) = project_parameter_fixture(&project, "Main").unwrap();
    let compiled = fixture.blueprint().unwrap().unwrap().compile(&[]).unwrap();
    let rows = |variant| {
        let data = synthesize_project(&compiled, &fixture, &caller, variant).unwrap();
        assert!(data.limits.is_empty(), "{:?}", data.limits);
        let mut store = DataStore::new();
        assert_eq!(data.install_host_data(&mut store).len(), 2);
        let mut tree = UiTree::new();
        let mounted = compiled
            .mount(&mut tree, &mut store, &caller, Default::default())
            .unwrap();
        mounted.live_nodes().count()
    };
    assert!(rows(StressVariant::Empty) < rows(StressVariant::Dense));
    assert_eq!(project.entry_source().unwrap().text(), entry);
    assert_eq!(project.sources[Path::new("app/src/pane.fret")].text(), pane);
}

fn tracked() -> MountOptions {
    MountOptions {
        track_changes: true,
        ..MountOptions::default()
    }
}
