use fret_core::UiTree;
use fret_data::asset::{
    AssetBytes, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider, PackageRoots,
    load_blueprint,
};
use fret_data::patch::mount_blueprint;
use fret_data::{
    ActionPermission, BlueprintDraft, DataStore, MountId, SandboxPolicy, UiBlueprint,
    ValidationKind,
};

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
    let result = load_blueprint(provider, &AssetUri::new("root.fret").unwrap()).unwrap();
    let LoadOutcome::Ready(blueprint) = result else {
        panic!("expected ready source graph");
    };
    blueprint
}

const NAMED_LAYERS: &str = r#"@fret(1)
keyframes internal { to { opacity: 0.5 } }
export keyframes appear { to { translate-x: 10px } }
theme internal { style (.panel) { opacity: 0.4 } }
export theme pale { export style (.panel) { opacity: 0.5 } }
export theme dim { export style (.panel) { opacity: 0.25 } }
export template Panel {
    box @theme(apply: "internal") { key: "internal"; class: "panel" }
}
"#;

const MOTION_IMPORTS: &[(&str, &str)] = &[
    (
        "barrel.fret",
        "@fret(1)\nexport import \"skin.fret\" as skin\n",
    ),
    ("skin.fret", NAMED_LAYERS),
];

#[test]
fn motion_and_theme_names_link_in_their_declaring_module() {
    let entry = r#"@fret(1)
import "barrel.fret" as ui
enum Mode { Ready, Active }
template Main {
    state mode: Mode = Ready
    choreography flow(mode) {
        from Ready -> Active {
            &panel { play "ui::skin::appear" duration: 100ms curve: "linear" }
        }
    }
    box &panel @theme(apply: ["ui::skin::pale", r"ui::skin::dim"]) {
        class: "panel"
        key: "panel"
    }
    box @animation(track: "entrance", frames: "ui::skin::appear", duration: 100ms, curve: "linear")
    ui::skin::Panel()
}
"#;
    let files = [("root.fret", entry)]
        .into_iter()
        .chain(MOTION_IMPORTS.iter().copied());
    let mut provider = catalog(PackageRoots::new(), &files.collect::<Vec<_>>());
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted =
        mount_blueprint(&mut tree, &mut store, root(&mut provider), "Main", None).unwrap();
    for (key, opacity) in [("panel", 0.25), ("internal", 0.4)] {
        let node = tree.find_by_key(mounted.root(), key).unwrap();
        assert_eq!(tree.style(node).unwrap().opacity, opacity);
    }
}

#[test]
fn motion_and_theme_names_require_visible_exports() {
    for (imports, reference, diagnostic) in [
        (
            "import \"barrel.fret\" as ui",
            "@theme(apply: \"ui::skin::internal\")",
            "unknown theme",
        ),
        (
            "import \"barrel.fret\" as ui",
            "@animation(track: \"pulse\", frames: \"ui::skin::internal\", duration: 100ms, curve: \"linear\")",
            "unknown keyframes",
        ),
        (
            "import \"private.fret\" as ui",
            "@theme(apply: \"ui::skin::pale\")",
            "unknown theme",
        ),
        (
            "import \"private.fret\" as ui",
            "@animation(track: \"pulse\", frames: \"ui::skin::appear\", duration: 100ms, curve: \"linear\")",
            "unknown keyframes",
        ),
    ] {
        let mut provider = catalog(
            PackageRoots::new(),
            &[
                MOTION_IMPORTS[0],
                MOTION_IMPORTS[1],
                ("private.fret", "@fret(1)\nimport \"skin.fret\" as skin\n"),
            ],
        );
        let source = format!("@fret(1)\n{imports}\ntemplate Main {{ box {reference} }}");
        provider
            .insert("root.fret", AssetBytes::Shared(source.into_bytes().into()))
            .unwrap();
        let error = root(&mut provider).compile(&[]).unwrap_err();
        assert!(error.message.contains(diagnostic), "{error}");
    }
}

#[test]
fn exported_keyframes_preserve_their_declaring_module_and_mount_action_grant() {
    const ROOT: &str = r#"@fret(1)
import "motion.fret" as ui
action arrived() = "mod.editor.arrived"
style (.pulse) {
    @animation(track: "enter", frames: "ui::pulse", duration: 0ms, curve: "linear")
}
template Main { box { class: "pulse" } }
"#;
    let load = |motion| {
        root(&mut catalog(
            PackageRoots::new(),
            &[("root.fret", ROOT), ("motion.fret", motion)],
        ))
    };
    let undeclared = load(
        r#"@fret(1)
export keyframes pulse { to { emit ("mod.editor.arrived")() } }
"#,
    );
    let error = undeclared.compile(&[]).unwrap_err();
    assert!(
        error
            .message
            .contains("action is not declared without a payload in this module"),
        "{error}"
    );

    let declared = BlueprintDraft::new(load(
        r#"@fret(1)
action arrived() = "mod.editor.arrived"
export keyframes pulse { to { emit arrived() } }
"#,
    ));
    let namespace = MountId("mod.editor".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.allow_asset("motion.fret");
    let mut tree = UiTree::new();
    tree.set_reduced_motion(true);
    let mut store = DataStore::new();
    let error = declared
        .mount(
            &mut tree,
            &mut store,
            "Main",
            Some(namespace.clone()),
            &policy,
        )
        .unwrap_err();
    assert_eq!(error[0].kind, ValidationKind::Action);
    assert!(tree.pending_actions().is_empty());

    policy.allow_action("mod.editor.arrived", ActionPermission::default());
    let mut mount = declared
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let node = tree.children(mount.root())[0];
    let _ = tree.tick_animations(0.0);
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect();
    let [
        fret_core::UiAction::Trigger {
            source,
            action,
            payload: None,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one terminal marker, got {actions:?}");
    };
    assert_eq!(*source, node);
    assert_eq!(
        store.action_interner().resolve(*action),
        Some("mod.editor.arrived")
    );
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
        assert_eq!(dep.projection.imports[0].exported, exported);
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
    let error = load_blueprint(&mut provider, &uri).unwrap_err();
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
    let error = load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap_err();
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
    let error = load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap_err();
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
        let result = load_blueprint(&mut provider, &uri);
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
    roots.insert_library("@library/ui").unwrap();
    let primary = catalog(
        PackageRoots::new(),
        &[(
            "@app/ui/override.fret",
            "@fret(1)\nexport style layer overrides (.x) { opacity: 0.5; }\n",
        )],
    );
    let fallback = catalog(
        roots,
        &[(
            "@library/ui/index.fret",
            "@fret(1)\nexport import \"@app/ui/override.fret\"\n",
        )],
    );
    let mut provider = CompositeAssetProvider::new(primary, fallback).unwrap();
    let error = load_blueprint(
        &mut provider,
        &AssetUri::new("@library/ui/index.fret").unwrap(),
    )
    .unwrap_err();
    assert!(error.message.contains("`overrides`"));
    assert_eq!(
        error.diagnostics[0].uri.as_deref(),
        Some("@app/ui/override.fret")
    );
}
