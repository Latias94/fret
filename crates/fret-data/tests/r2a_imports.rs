use fret_core::UiTree;
use fret_data::asset::{
    AssetBytes, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider, PackageRoots,
    load_native_blueprint,
};
use fret_data::patch::mount_blueprint;
use fret_data::{DataStore, UiBlueprint};

fn catalog(roots: PackageRoots, files: &[(&str, &'static str)]) -> MemoryAssetProvider {
    let mut provider = MemoryAssetProvider::new(roots);
    for &(uri, source) in files {
        provider
            .insert(uri, AssetBytes::Static(source.as_bytes()))
            .unwrap();
    }
    provider
}

fn root(provider: &mut MemoryAssetProvider) -> UiBlueprint {
    let result = load_native_blueprint(provider, &AssetUri::new("root.fret").unwrap()).unwrap();
    let LoadOutcome::Ready(blueprint) = result else {
        panic!("expected ready source graph");
    };
    blueprint
}

const LEAF: &str = r#"@fret(1)
@tokens { export glow: Number = 0.5; }
export style (.leaf) { opacity: $(glow); }
template Private { box { key: "private"; } }
export template Button { Private; }
"#;

#[test]
fn nested_barrel_aliases_preserve_template_token_and_style_scope() {
    let mut provider = catalog(
        PackageRoots::new(),
        &[
            (
                "root.fret",
                r#"@fret(1)
import "barrel/index.fret" as ui
template Main { ui::style::Button; box { key: "painted"; class: "leaf"; } }
"#,
            ),
            (
                "barrel/index.fret",
                "@fret(1)\nexport import \"middle.fret\"\n",
            ),
            (
                "barrel/middle.fret",
                "@fret(1)\nexport import \"../leaf.fret\" as style\n",
            ),
            ("leaf.fret", LEAF),
        ],
    );
    let blueprint = root(&mut provider);
    let leaf = &blueprint.dependencies[3];
    assert_eq!(leaf.namespace, "ui::style");
    assert_eq!(leaf.uri.as_str(), "leaf.fret");
    for (dep, exported) in blueprint.dependencies.iter().zip([false, true, true]) {
        assert_eq!(dep.native.as_ref().unwrap().imports[0].exported, exported);
    }
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    assert!(tree.find_by_key(mounted.root(), "private").is_some());
    let painted = tree.find_by_key(mounted.root(), "painted").unwrap();
    assert_eq!(
        mounted.active_prop(&store, painted, "opacity"),
        Some(0.5.into())
    );
}

#[test]
fn private_edge_keeps_symbols_for_their_direct_importer() {
    let files = [
        (
            "root.fret",
            r#"@fret(1)
import "barrel.fret"
template Main { Wrapper; box { key: "unpainted"; class: "leaf"; } }
"#,
        ),
        (
            "barrel.fret",
            "@fret(1)\nimport \"leaf.fret\"\nexport template Wrapper { Button; }\n",
        ),
        ("leaf.fret", LEAF),
    ];
    let mut provider = catalog(PackageRoots::new(), &files);
    let blueprint = root(&mut provider);
    let module = blueprint.clone().compile(&[]).unwrap();
    assert!(module.is_entry_template("Wrapper"));
    assert!(!module.is_entry_template("Button"));
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint.clone(), "Main", None).unwrap();
    assert!(tree.find_by_key(mounted.root(), "private").is_some());
    let unpainted = tree.find_by_key(mounted.root(), "unpainted").unwrap();
    assert_eq!(mounted.active_prop(&store, unpainted, "opacity"), None);

    let error = mount_blueprint(&mut tree, &mut store, blueprint, "Button", None).unwrap_err();
    assert!(error.message.contains("Button"), "{error:?}");
}

#[test]
fn public_conflicts_report_both_definitions_after_deduplicating_a_diamond() {
    let mut provider = catalog(
        PackageRoots::new(),
        &[
            (
                "root.fret",
                "@fret(1)\nimport \"left.fret\"\nimport \"right.fret\"\n",
            ),
            ("left.fret", "@fret(1)\nexport import \"leaf.fret\"\n"),
            ("right.fret", "@fret(1)\nexport import \"./leaf.fret\"\n"),
            ("leaf.fret", LEAF),
            ("other.fret", "@fret(1)\nexport template Button {}\n"),
        ],
    );
    let blueprint = root(&mut provider);
    assert_eq!(blueprint.dependencies.len(), 4);
    assert_eq!(blueprint.declarations("style").count(), 1);

    let uri = AssetUri::new("root.fret").unwrap();
    provider
        .insert(
            "right.fret",
            AssetBytes::Static(b"@fret(1)\nexport import \"other.fret\"\n"),
        )
        .unwrap();
    let error = load_native_blueprint(&mut provider, &uri).unwrap_err();
    assert_eq!(error.message, "ambiguous imported template `Button`");
    assert_eq!(error.diagnostics[0].uri.as_deref(), Some("other.fret"));
    assert_eq!(error.diagnostics[1].uri.as_deref(), Some("leaf.fret"));

    provider
        .insert(
            "right.fret",
            AssetBytes::Static(b"@fret(1)\nimport \"other.fret\"\n"),
        )
        .unwrap();
    assert_eq!(root(&mut provider).declarations("template").count(), 3);
}

#[test]
fn public_aliases_are_unique_even_for_disjoint_symbols() {
    let mut provider = catalog(
        PackageRoots::new(),
        &[
            (
                "root.fret",
                "@fret(1)\nimport \"barrel.fret\"\nimport \"right.fret\" as ui\n",
            ),
            (
                "barrel.fret",
                "@fret(1)\nexport import \"left.fret\" as ui\n",
            ),
            ("left.fret", "@fret(1)\nexport template Left {}\n"),
            ("right.fret", "@fret(1)\nexport template Right {}\n"),
        ],
    );
    let error =
        load_native_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap_err();
    assert_eq!(error.message, "ambiguous import alias `ui`");
    assert_eq!(error.diagnostics.len(), 2);
}

#[test]
fn enum_and_struct_exports_share_a_type_namespace() {
    let mut provider = catalog(
        PackageRoots::new(),
        &[
            ("root.fret", "@fret(1)\nimport \"barrel.fret\"\n"),
            (
                "barrel.fret",
                "@fret(1)\nexport import \"left.fret\"\nexport import \"right.fret\"\n",
            ),
            ("left.fret", "@fret(1)\nexport enum Mode { Active }\n"),
            (
                "right.fret",
                "@fret(1)\nexport struct Mode { active: Bool }\n",
            ),
        ],
    );
    let error =
        load_native_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap_err();
    assert_eq!(error.message, "ambiguous imported type `Mode`");
    assert_eq!(error.diagnostics[0].uri.as_deref(), Some("right.fret"));
    assert_eq!(error.diagnostics[1].uri.as_deref(), Some("left.fret"));
}

#[test]
fn injected_library_role_validates_effective_public_layers() {
    let mut roots = PackageRoots::new();
    roots.insert_library("@org/library").unwrap();
    let uri = AssetUri::new("@org/library/index.fret").unwrap();
    for (source, rejected) in [
        (
            "@fret(1)\n@layer(overrides)\nexport style (.x) { opacity: 0.5; }\n",
            true,
        ),
        (
            "@fret(1)\nexport theme dark { layer overrides { style (.x) { opacity: 0.5; } } }\n",
            true,
        ),
        (
            "@fret(1)\nlayer overrides { style (.x) { opacity: 0.5; } }\n",
            false,
        ),
        ("@fret(1)\nexport style (.x) { opacity: 0.5; }\n", false),
    ] {
        let mut provider = catalog(roots.clone(), &[(uri.as_str(), source)]);
        let result = load_native_blueprint(&mut provider, &uri);
        if rejected {
            let error = result.unwrap_err();
            assert!(error.message.contains("`overrides`"));
            assert_eq!(error.diagnostics[0].uri.as_deref(), Some(uri.as_str()));
        } else {
            result.unwrap();
        }
    }
}

#[test]
fn library_role_survives_provider_composition_and_checks_barrel_exports() {
    let mut roots = PackageRoots::new();
    roots.insert_library("@library").unwrap();
    let primary = catalog(
        PackageRoots::new(),
        &[(
            "@app/override.fret",
            "@fret(1)\nexport style layer overrides (.x) { opacity: 0.5; }\n",
        )],
    );
    let fallback = catalog(
        roots,
        &[(
            "@library/index.fret",
            "@fret(1)\nexport import \"@app/override.fret\"\n",
        )],
    );
    let mut provider = CompositeAssetProvider::new(primary, fallback).unwrap();
    let error = load_native_blueprint(
        &mut provider,
        &AssetUri::new("@library/index.fret").unwrap(),
    )
    .unwrap_err();
    assert!(error.message.contains("`overrides`"));
    assert_eq!(
        error.diagnostics[0].uri.as_deref(),
        Some("@app/override.fret")
    );
}
