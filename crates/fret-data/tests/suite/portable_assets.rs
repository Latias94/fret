use std::sync::Arc;

use fret_core::{NodeKind, UiTree};
#[cfg(feature = "source")]
use fret_data::asset::{AssetBytes, AssetLoader, AssetUri, LoadOutcome, MemoryAssetProvider};
use fret_data::{
    DataStore, SandboxPolicy,
    patch::{CompiledIr, CompiledModule, CustomTagSpec, FretbArchive, FretbError, FretbHost},
    schema::{EngineRegistryPins, EngineSchemaManifest},
};

#[cfg(feature = "source")]
const SINGLE: &[(&str, &str)] = &[(
    "main.fret",
    "@fret(1)\ntemplate Main { text(\"single\") }\n",
)];
#[cfg(feature = "source")]
const ALIASED: &[(&str, &str)] = &[
    (
        "main.fret",
        "@fret(1)\nimport \"caption.fret\" as ui\nimport { Caption as Alternate } from \"caption.fret\"\ntemplate Main { ui::Caption }\n",
    ),
    (
        "caption.fret",
        "@fret(1)\nexport template Caption { Internal }\ntemplate Internal { text(\"alias\") }\n",
    ),
];
#[cfg(feature = "source")]
const SHARED: &[(&str, &str)] = &[
    (
        "main.fret",
        "@fret(1)\nimport { Left } from \"left.fret\"\nimport { Right } from \"right.fret\"\ntemplate Main { Left; Right }\n",
    ),
    (
        "left.fret",
        "@fret(1)\nimport { Caption } from \"caption.fret\"\nexport template Left { Caption(value: \"left\") }\n",
    ),
    (
        "right.fret",
        "@fret(1)\nimport { Caption } from \"caption.fret\"\nexport template Right { Caption(value: \"right\") }\n",
    ),
    (
        "caption.fret",
        "@fret(1)\nexport struct Envelope<T> { value: T }\nexport template Caption { param value: String; let item: Envelope<String> = {value}; text(item.value) }\n",
    ),
];

const SINGLE_BINARY: &[u8] = include_bytes!("../fixtures/portable-assets/single.fretb");
const ALIASED_BINARY: &[u8] = include_bytes!("../fixtures/portable-assets/aliased.fretb");
const SHARED_BINARY: &[u8] = include_bytes!("../fixtures/portable-assets/shared.fretb");

#[cfg(feature = "source")]
#[test]
fn provider_modules_export_portable_executables() {
    for (name, files, bytes, expected) in [
        ("single", SINGLE, SINGLE_BINARY, &["single"][..]),
        ("aliased", ALIASED, ALIASED_BINARY, &["alias"][..]),
        ("shared", SHARED, SHARED_BINARY, &["left", "right"][..]),
    ] {
        let mut provider = MemoryAssetProvider::default();
        for &(uri, text) in files {
            provider
                .insert(uri, AssetBytes::Static(text.as_bytes()))
                .unwrap();
        }
        let LoadOutcome::Ready(source) = AssetLoader::new(&mut provider, &mut Default::default())
            .load(&AssetUri::new("main.fret").unwrap())
            .unwrap()
        else {
            panic!("all module sources are ready")
        };
        assert_eq!(source.dependencies[0].uri.as_str(), "main.fret");
        let program = source.compile(&[]).unwrap();
        assert_texts(&program, "Main", expected);
        let (ir, symbols) = program.compiled_ir().unwrap();
        let exported = ir.to_fretb(&manifest(), &[]).unwrap();
        let sidecar = symbols.to_fretsym(&exported).unwrap();
        assert_eq!(
            symbols,
            fret_data::patch::DebugMap::from_fretsym(&sidecar, &exported).unwrap()
        );
        if let Some(output) = std::env::var_os("FRET_PORTABLE_FIXTURES_OUTPUT") {
            let path = std::path::Path::new(&output).join(format!("{name}.fretb"));
            std::fs::write(path, &exported).unwrap();
        } else {
            assert_eq!(
                exported, bytes,
                "{name} output differs from the portable fixture"
            );
        }
    }
}

#[test]
fn provider_archives_mount_with_only_the_portable_runtime() {
    let manifest = manifest();
    let host = FretbHost::new(&manifest, &[]).unwrap();
    let policy = SandboxPolicy::trusted();
    for (bytes, expected) in [
        (SINGLE_BINARY, &["single"][..]),
        (ALIASED_BINARY, &["alias"][..]),
        (SHARED_BINARY, &["left", "right"][..]),
    ] {
        let program = host.load_fretb(bytes, &policy, None).unwrap();
        assert_texts(&program, "Main", expected);
        assert!(!program.is_entry_template("Internal"));
        assert!(!program.is_entry_template("Caption"));
    }
    let archive = FretbArchive::open(ALIASED_BINARY).unwrap();
    let load = archive.entry_loader(&manifest, &[], &policy, None);
    for alias in ["Alternate", "ui::Caption"] {
        let program = load(alias).unwrap().unwrap();
        assert_texts(&program, alias, &["alias"]);
    }
}

#[test]
fn validated_host_can_readmit_under_new_grants_and_pins() {
    let manifest = manifest();
    let host = FretbHost::new(&manifest, &[]).unwrap();
    let trusted = SandboxPolicy::trusted();
    let mut tight = trusted.clone();
    tight.limits.max_nodes = 1;
    for _ in 0..2 {
        assert!(matches!(
            host.load_fretb(SINGLE_BINARY, &tight, None),
            Err(FretbError::Invalid(_))
        ));
    }
    assert_texts(
        &host.load_fretb(SINGLE_BINARY, &trusted, None).unwrap(),
        "Main",
        &["single"],
    );

    let replacement = [CustomTagSpec::new("extra", &[])];
    assert!(matches!(
        FretbHost::new(&manifest, &replacement),
        Err(FretbError::Manifest)
    ));
    let mut updated = manifest.clone();
    updated.intrinsics = "1".repeat(64);
    let updated_host = FretbHost::new(&updated, &[]).unwrap();
    assert!(matches!(
        updated_host.load_fretb(SINGLE_BINARY, &trusted, None),
        Err(FretbError::Manifest)
    ));

    // The normal one-shot API also reuses built-in manifest validation, while
    // continuing to check each archive and the supplied registration and grants.
    for _ in 0..2 {
        assert!(matches!(
            CompiledIr::load_fretb(SINGLE_BINARY, &manifest, &[], &tight, None),
            Err(FretbError::Invalid(_))
        ));
    }
    assert!(matches!(
        CompiledIr::load_fretb(SINGLE_BINARY, &manifest, &replacement, &trusted, None),
        Err(FretbError::Manifest)
    ));
    assert!(matches!(
        CompiledIr::load_fretb(SINGLE_BINARY, &updated, &[], &trusted, None),
        Err(FretbError::Manifest)
    ));
    let program = CompiledIr::load_fretb(SINGLE_BINARY, &manifest, &[], &trusted, None).unwrap();
    assert_texts(&program, "Main", &["single"]);
}

fn manifest() -> EngineSchemaManifest {
    let pin = "0".repeat(64);
    CompiledModule::default()
        .engine_schema_manifest(
            1,
            EngineRegistryPins {
                intrinsics: pin.clone(),
                codecs: pin.clone(),
                directives: pin.clone(),
                capabilities: pin.clone(),
                reflection: pin,
            },
        )
        .unwrap()
}

fn assert_texts(program: &Arc<CompiledModule>, entry: &str, expected: &[&str]) {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = program
        .mount(&mut tree, &mut store, entry, Default::default())
        .unwrap();
    assert_eq!(
        tree.children(mount.root())
            .iter()
            .map(|&id| match tree.kind(id) {
                Some(NodeKind::Text(text)) => text.as_str(),
                kind => panic!("expected a text node, got {kind:?}"),
            })
            .collect::<Vec<_>>(),
        expected
    );
}
