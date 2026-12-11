use std::{collections::BTreeSet, fmt::Write, fs, path::Path, sync::Arc};

use fret_core::{
    NodeId, NodeKind, UiTree,
    layout::{Length, ViewportMetrics},
    paint::PaintCache,
    text::TextLayoutCache,
};
use fret_data::{
    BlueprintError, DataStore, UiBlueprint, UiValue,
    asset::{
        AssetBytes, AssetProvider, AssetStatus, CompositeAssetProvider, LoadOutcome,
        MemoryAssetProvider, load_blueprint,
    },
    frame::{SurfaceFrame, SurfaceFrameInput},
    patch::{CustomTagSpec, MountOptions},
};
use fret_grid::DATA_GRID_TAG;
use fret_render::{
    Color, DrawCmd, DrawList, GlyphRunSource, IconStyle, Rect, StrokeLineCap, StrokeLineJoin,
};
use fret_table::DATA_TABLE_TAG;
use fret_ui_assets::{AssetKind, BuiltinAssetProvider, PackageManifest};

#[path = "../build/classification.rs"]
mod classification;
#[path = "../build/sha256.rs"]
mod sha256;

#[path = "fixtures/app_live.rs"]
mod app_live;

const ICONS: &str = "@fret-ui/icons/index.fret";

fn tags() -> Vec<CustomTagSpec> {
    [
        "fret-base",
        "fret-datetime",
        "fret-table",
        "fret-grid",
        "fret-inspector",
        "fret-devtools",
        "fret-game",
        "fret-graph",
        "fret-timeline",
    ]
    .into_iter()
    .flat_map(kit_tags)
    .copied()
    .collect()
}

fn kit_tags(kit: &str) -> &'static [CustomTagSpec] {
    static INSPECTOR_TAGS: [CustomTagSpec; 3] = [
        fret_inspector::ModelInspectorParts::TAG_SPEC,
        fret_inspector::color::ColorPickerParts::tag("hdr_color_picker"),
        fret_inspector::asset::ASSET_PICKER_TAG,
    ];
    match kit {
        "fret-base" => fret_base::CONTROL_TAGS,
        "fret-datetime" => fret_datetime::mount::DATETIME_TAGS,
        "fret-table" => &[DATA_TABLE_TAG],
        "fret-grid" => &[DATA_GRID_TAG],
        "fret-inspector" => &INSPECTOR_TAGS,
        "fret-devtools" => fret_devtools::DevToolsParts::TAGS,
        "fret-game" => fret_game::mount::GAME_TAGS,
        "fret-graph" => &[fret_graph::GRAPH_CANVAS_TAG],
        "fret-timeline" => fret_timeline::TIMELINE_TAGS,
        _ => panic!("unknown kit {kit} in builtin asset manifest"),
    }
}

fn manifest_tags(assets: &BuiltinAssetProvider, package_id: &str) -> Vec<CustomTagSpec> {
    let package = assets
        .manifest()
        .packages
        .iter()
        .find(|package| package.package_id == package_id)
        .unwrap_or_else(|| panic!("missing package {package_id} in builtin asset manifest"));
    package
        .required_kits
        .iter()
        .flat_map(|kit| kit_tags(kit))
        .copied()
        .collect()
}

fn load(assets: &mut dyn AssetProvider, name: &str) -> Result<UiBlueprint, BlueprintError> {
    let uri = assets.package_roots().resolve(name).unwrap();
    match load_blueprint(assets, &uri)? {
        LoadOutcome::Ready(source) => Ok(source),
        LoadOutcome::Pending { uris, .. } => panic!("{name} unexpectedly pending: {uris:?}"),
    }
}

fn embedded(assets: &mut BuiltinAssetProvider, uri: &str) -> (&'static [u8], u64) {
    match assets.fetch(uri) {
        AssetStatus::Ready {
            bytes: AssetBytes::Static(bytes),
            rev,
        } => (bytes, rev),
        _ => panic!("expected static asset {uri}"),
    }
}

fn story_store() -> DataStore {
    let mut store = DataStore::new();
    let tabs = store.path("gallery.dock_tabs");
    let scene = UiValue::Object(Arc::new(
        [
            ("id".into(), "scene".into()),
            ("label".into(), "Scene".into()),
        ]
        .into(),
    ));
    assert!(store.set(tabs, UiValue::List([scene].into())));
    store
}

fn compare_tree(assets: &mut BuiltinAssetProvider, package: &PackageManifest, root: &Path) {
    fn walk(root: &Path, dir: &Path, uris: &mut BTreeSet<String>, package_id: &str) {
        for entry in fs::read_dir(dir).unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
        {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                walk(root, &path, uris, package_id);
            } else {
                assert!(kind.is_file(), "{} must be a regular file", path.display());
                let relative = path.strip_prefix(root).unwrap().to_str().unwrap();
                uris.insert(format!("{package_id}/{}", relative.replace('\\', "/")));
            }
        }
    }

    let mut expected = BTreeSet::new();
    walk(root, root, &mut expected, &package.package_id);
    assert!(
        package.assets.iter().map(|asset| &asset.uri).eq(&expected),
        "asset paths differ for {} in {}. Expected {expected:?}",
        package.package_id,
        root.display(),
    );
    for uri in expected {
        let relative = assets.package_roots().resolve(&uri).unwrap();
        let file = root.join(relative.rel_path());
        let bytes = fs::read(&file).unwrap();
        assert!(
            embedded(assets, &uri).0 == bytes,
            "{uri} differs from {}",
            file.display(),
        );
    }
}

#[test]
fn bundled_files_are_exact_copies() {
    let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo_root = crate_root.join("../..");
    let source = repo_root.join("registries");
    let mut assets = BuiltinAssetProvider::new();
    for package in &assets.manifest().packages {
        let name = package.package_id[1..].replace('/', "-");
        compare_tree(&mut assets, package, &crate_root.join("assets").join(&name));
        if source.is_dir() {
            let relative = match package.package_id.as_str() {
                "@fret-ui/stories" => "stories",
                "@fret-ui/hud" => "recipes/hud",
                _ => &name,
            };
            compare_tree(&mut assets, package, &source.join(relative));
        }
    }
    if source.is_dir() {
        for license in ["LICENSE-APACHE", "LICENSE-MIT"] {
            assert_eq!(
                fs::read(crate_root.join(license)).unwrap(),
                fs::read(repo_root.join(license)).unwrap(),
                "{license}",
            );
        }
    }
}

#[test]
fn typed_select_options_project_to_choice_items_within_the_app_package() {
    let builtin = BuiltinAssetProvider::new();
    let mut fixture = MemoryAssetProvider::new(builtin.package_roots().clone());
    for (uri, source) in [
        (
            "@fret-ui/app/typed_choices.fret",
            r#"@fret(1)
import { ChoiceItem, SelectOption, choice_item } from "components/select.fret"
export const option: SelectOption<Int> = { id: "balanced", label: "Balanced", value: 2 }
export const choice: ChoiceItem = choice_item(option)
"#,
        ),
        (
            "fixture.fret",
            r#"@fret(1)
import { Select, SelectOption } from "@fret-ui/app/index.fret"
import "@fret-ui/app/typed_choices.fret" as choices
import "@fret-ui/app/themes/dark.fret"
const option: SelectOption<Int> = choices::option
template Main {
    state quality: RowKey? = option.id
    Select(value <=> quality, options: [choices::choice])
    text(f"{option.value}:{option.disabled ? "disabled" : "enabled"}") { key: "option_value" }
}
"#,
        ),
        (
            "external.fret",
            r#"@fret(1)
import { choice_item } from "@fret-ui/app/components/select.fret"
template Main { box }
"#,
        ),
    ] {
        fixture
            .insert(uri, AssetBytes::Static(source.as_bytes()))
            .unwrap();
    }
    let mut assets = CompositeAssetProvider::new(fixture, builtin).unwrap();
    let source = load(&mut assets, "fixture.fret").unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = source
        .compile(&tags())
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let node = tree.find_by_key(mount.root(), "option_value").unwrap();
    assert_eq!(tree.kind(node), Some(&NodeKind::Text("2:enabled".into())));
    let error = load(&mut assets, "external.fret").unwrap_err();
    assert!(error.message.contains("package"), "{error}");
}

#[test]
fn sha256_matches_known_vectors() {
    let vectors: &[(&[u8], &str)] = &[
        (
            b"",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            b"abc",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        ),
        (
            b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmno\
              ijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu",
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
        ),
    ];
    for &(bytes, expected) in vectors {
        assert_eq!(sha256::hex(sha256::digest(bytes)), expected);
    }
}

#[test]
fn manifest_describes_the_static_bytes_and_revisions() {
    let mut assets = BuiltinAssetProvider::new();
    let manifest = assets.manifest();
    assert_eq!(manifest.schema_version, 1);
    assert_eq!(manifest.bundle_id, "fret-ui-assets");
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));

    let packages = [
        (
            "@fret-ui/app",
            &["fret-base", "fret-datetime", "fret-grid", "fret-table"][..],
        ),
        ("@fret-ui/game", &[][..]),
        ("@fret-ui/hud", &["fret-base", "fret-game"][..]),
        ("@fret-ui/icons", &[][..]),
        (
            "@fret-ui/stories",
            &[
                "fret-base",
                "fret-datetime",
                "fret-devtools",
                "fret-game",
                "fret-graph",
                "fret-grid",
                "fret-inspector",
                "fret-table",
                "fret-timeline",
            ][..],
        ),
        (
            "@fret-ui/studio",
            &[
                "fret-base",
                "fret-graph",
                "fret-grid",
                "fret-inspector",
                "fret-table",
                "fret-timeline",
            ][..],
        ),
    ];
    assert_eq!(
        assets.package_roots().iter().collect::<Vec<_>>(),
        packages.iter().map(|&(id, _)| id).collect::<Vec<_>>()
    );
    assert_eq!(manifest.packages.len(), packages.len());
    for (package, (id, required_kits)) in manifest.packages.iter().zip(packages) {
        assert_eq!(package.package_id, id);
        assert_eq!(package.required_kits, required_kits);
        assert!(
            package
                .assets
                .windows(2)
                .all(|pair| pair[0].uri < pair[1].uri)
        );
        for entry in &package.assets {
            let uri = assets.package_roots().resolve(&entry.uri).unwrap();
            assert_eq!(uri.package_id(), Some(id));
            assert_eq!(uri.as_str(), entry.uri);
            let (bytes, revision) = embedded(&mut assets, &entry.uri);
            assert_eq!(bytes.len(), entry.byte_len, "{uri}");
            let digest = sha256::digest(bytes);
            assert_eq!(entry.content_hash, sha256::hex(digest), "{uri}");
            assert_eq!(entry.revision, sha256::revision(digest), "{uri}");
            assert_eq!(assets.revision(&entry.uri), Some(revision), "{uri}");
            assert_eq!(revision, entry.revision, "{uri}");
            if entry.uri.ends_with(".fret") {
                assert_eq!(entry.kind, AssetKind::Blueprint);
            }
        }
    }

    let (bytes, revision) = embedded(&mut assets, ICONS);
    let uri = assets.package_roots().resolve(ICONS).unwrap();
    assets.release(&uri);
    let (same, same_revision) = embedded(&mut assets, "@fret-ui//icons/./index.fret");
    assert!(std::ptr::eq(bytes, same));
    assert_eq!(revision, same_revision);
    assert_eq!(assets.revision(ICONS), Some(revision));
    let missing = "@fret-ui/icons/missing.fret";
    assert!(matches!(assets.fetch(missing), AssetStatus::NotFound));
    assert_eq!(assets.revision(missing), None);
    let outside = "@fret-ui/icons/../app/index.fret";
    assert!(matches!(assets.fetch(outside), AssetStatus::Error(_)));
    assert_eq!(assets.revision(outside), None);
}

#[test]
fn studio_publications_mount_with_manifest_required_kits() {
    const STUDIO_FIXTURE: &str = "studio-public.fret";
    let mut assets = overlay();
    assets
        .primary_mut()
        .insert(
            STUDIO_FIXTURE,
            AssetBytes::Static(
                br#"@fret(1)
import "@fret-ui/studio/index.fret" as studio
theme dark { import "@fret-ui/studio/themes/dark.fret" as studio }

template Main {
    state color_open: Bool = true
    col {
        studio::AssetGrid
        studio::ColorPickerPopover(open <=> color_open)
    }
}
"#,
            ),
        )
        .unwrap();

    for (package, source, template) in [
        ("@fret-ui/studio", STUDIO_FIXTURE, "Main"),
        (
            "@fret-ui/stories",
            "@fret-ui/stories/studio/tools.fret",
            "Story",
        ),
    ] {
        let tags = manifest_tags(assets.fallback_mut(), package);
        load(&mut assets, source)
            .and_then(|blueprint| blueprint.compile(&tags))
            .and_then(|module| {
                module.mount(
                    &mut UiTree::new(),
                    &mut DataStore::new(),
                    template,
                    MountOptions::default(),
                )
            })
            .unwrap_or_else(|error| panic!("{source}: {error}"));
    }
}

#[test]
fn app_core_mounts_with_base_controls() {
    #[cfg(not(feature = "app-core"))]
    use fret_base::{BaseRuntime, CONTROL_TAGS, builtin_descriptor_catalog as descriptor_catalog};
    #[cfg(feature = "app-core")]
    use fret_ui_assets::app_core::{BaseRuntime, CONTROL_TAGS, ENTRY, descriptor_catalog};

    #[cfg(not(feature = "app-core"))]
    const ENTRY: &str = "@fret-ui/app/core.fret";
    const FIXTURE: &str = "app-core.fret";
    let source = format!(
        r#"@fret(1)
import "{ENTRY}" as app
theme light {{ import "@fret-ui/app/themes/light.fret" as app }}

template Main {{ app::Button(label: "Apply") }}
"#,
    );
    let mut assets = overlay();
    assets
        .primary_mut()
        .insert(FIXTURE, AssetBytes::Shared(Arc::from(source.into_bytes())))
        .unwrap();

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = load(&mut assets, FIXTURE)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..MountOptions::default()
            },
        )
        .unwrap();
    let mut controls = BaseRuntime::default();
    controls.attach(&mut tree, &mut store, &mounted).unwrap();
    let button = mounted
        .live_nodes()
        .find(|&node| mounted.tag(node) == Some("base_button"))
        .unwrap();
    assert!(controls.control(button).is_some());

    let button_tag = CONTROL_TAGS
        .iter()
        .find(|tag| tag.tag == "base_button")
        .unwrap();
    descriptor_catalog()
        .unwrap()
        .validate_runtime(button_tag, "fret-base")
        .unwrap();
}

#[test]
fn story_sources_are_executable_embedded_documents() {
    let mut assets = BuiltinAssetProvider::new();
    let sources = assets.story_sources().collect::<Vec<_>>();
    assert_eq!(
        sources
            .iter()
            .map(|(uri, _)| uri.as_str())
            .collect::<Vec<_>>(),
        [
            "@fret-ui/stories/app/collections.fret",
            "@fret-ui/stories/app/controls.fret",
            "@fret-ui/stories/app/craft.fret",
            "@fret-ui/stories/app/datetime.fret",
            "@fret-ui/stories/app/overlays.fret",
            "@fret-ui/stories/app/pin_input.fret",
            "@fret-ui/stories/app/surfaces.fret",
            "@fret-ui/stories/app/tag_input.fret",
            "@fret-ui/stories/app/virtual_collections.fret",
            "@fret-ui/stories/app/workspace.fret",
            "@fret-ui/stories/coexistence.fret",
            "@fret-ui/stories/game/combat_and_rpg.fret",
            "@fret-ui/stories/game/hud_kit_suite.fret",
            "@fret-ui/stories/game/pause_menu.fret",
            "@fret-ui/stories/game/tactical_hud.fret",
            "@fret-ui/stories/game/transition_curtain.fret",
            "@fret-ui/stories/hud/mission.fret",
            "@fret-ui/stories/studio/canvas_workspace.fret",
            "@fret-ui/stories/studio/editors.fret",
            "@fret-ui/stories/studio/inspector_scale.fret",
            "@fret-ui/stories/studio/tools.fret",
            "@fret-ui/stories/studio/vector_scrub.fret",
            "@fret-ui/stories/studio/workspace.fret",
        ]
    );
    let tags = fret_tooling::standard_tags();
    for (uri, source) in sources {
        assert!(std::ptr::eq(
            source.as_bytes(),
            embedded(&mut assets, uri.as_str()).0
        ));
        let program = load(&mut assets, uri.as_str())
            .unwrap()
            .compile(&tags)
            .unwrap();
        assert!(program.is_entry_template("Story"), "{uri}");
        program
            .mount(
                &mut UiTree::new(),
                &mut story_store(),
                "Story",
                MountOptions::default(),
            )
            .unwrap_or_else(|error| panic!("{uri}: {error}"));
    }
}

#[test]
fn story_palettes_follow_the_host_environment_without_remounting() {
    use std::time::Duration;

    use fret_data::{ColorScheme, SurfaceEnvironment};
    use fret_test::FretTester;

    let mut assets = overlay();
    let tags = tags();
    for (package, story, page) in [
        ("app", "collections", "collections_page"),
        ("app", "craft", "craft_page"),
        ("app", "workspace", "workspace_page"),
        ("studio", "workspace", "studio_gallery"),
    ] {
        let uri = format!("@fret-ui/stories/{package}/{story}.fret");
        let shell = format!(
            r#"
            @fret(1)

            import "{uri}"
            theme shell_light @theme(palette: "light") {{
                import "@fret-ui/{package}/themes/light.fret"
            }}
            theme shell_dark @theme(palette: "dark") {{
                import "@fret-ui/{package}/themes/dark.fret"
            }}
            theme shell_high_contrast @theme(contrast: true) {{
                import "@fret-ui/{package}/themes/high_contrast.fret"
            }}
            template Shell {{
                box &shell {{
                    Story()
                }}
            }}
            "#,
        );
        assets
            .primary_mut()
            .insert(
                "shell.fret",
                AssetBytes::Shared(Arc::from(shell.into_bytes())),
            )
            .unwrap();
        let mut ui = FretTester::mount_with_options(
            load(&mut assets, "shell.fret").unwrap(),
            "Shell",
            (1220., 860.),
            &tags,
            story_store(),
            MountOptions::default(),
        )
        .unwrap_or_else(|error| panic!("{uri}: {error}"));
        let surface = ui.root();
        let mut samples = Vec::new();
        for (scheme, contrast) in [
            (ColorScheme::Light, false),
            (ColorScheme::Dark, false),
            (ColorScheme::Dark, true),
        ] {
            let mut environment =
                SurfaceEnvironment::new(ViewportMetrics::new([1220., 860.]), 1., 1.);
            environment.color_scheme = Some(scheme);
            environment.high_contrast = contrast;
            ui.store
                .set_surface_environment(&ui.tree, surface, environment);
            ui.pump(Duration::ZERO)
                .unwrap_or_else(|error| panic!("{uri}: {error}"));
            let layout = ui.tree.find_by_key(surface, page).unwrap();
            let title = if page == "studio_gallery" {
                ui.tree.find_by_key(layout, "gallery_title").unwrap()
            } else {
                let heading = ui.tree.children(layout)[0];
                ui.tree.children(heading)[0]
            };
            samples.push((layout, ui.tree.style(title).unwrap().text_color));
        }
        assert_eq!(samples[0].0, samples[1].0, "{uri}");
        assert_eq!(samples[1].0, samples[2].0, "{uri}");
        assert_ne!(samples[0].1, samples[1].1, "{uri}");
        assert_ne!(samples[1].1, samples[2].1, "{uri}");
    }
}

#[test]
fn app_gallery_keeps_its_palette_and_flat_workspace_state() {
    // Debug builds mount the full gallery through deeply nested template expansion.
    if let Err(panic) = std::thread::Builder::new()
        .name("app gallery".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(check_app_gallery_palette_and_state)
        .unwrap()
        .join()
    {
        std::panic::resume_unwind(panic);
    }
}

fn check_app_gallery_palette_and_state() {
    use std::time::Duration;

    use fret_data::{ColorScheme, SurfaceEnvironment};
    use fret_test::FretTester;

    let mut assets = overlay();
    assets
        .primary_mut()
        .insert(
            "legacy.fret",
            AssetBytes::Static(
                br#"@fret(1)
import "@fret-ui/app/gallery.fret" as app
theme dark @theme(palette: "dark") {
    import "@fret-ui/app/themes/dark.fret" as app
}
template Shell { box &shell { app::Gallery(show_palette: false); } }
"#,
            ),
        )
        .unwrap();
    let mut store = DataStore::new();
    let sections = store.path("gallery.sections");
    assert!(
        store.set(
            sections,
            UiValue::List(
                ["workspace", "craft", "data"]
                    .map(|name| {
                        UiValue::Object(Arc::new(
                            [("id".into(), name.into()), ("label".into(), name.into())].into(),
                        ))
                    })
                    .into(),
            ),
        )
    );
    let mut ui = FretTester::mount_with_options(
        load(&mut assets, "legacy.fret").unwrap(),
        "Shell",
        (1220., 860.),
        &tags(),
        store,
        MountOptions::default(),
    )
    .unwrap();
    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new([1220., 860.]), 1., 1.);
    environment.color_scheme = Some(ColorScheme::Dark);
    ui.store
        .set_surface_environment(&ui.tree, ui.root(), environment);
    let namespace = ui.mounted().unwrap().namespace();
    let manifest = ui.mounted().unwrap().module().manifest("Shell").unwrap();
    let local_path = |name: &str| {
        let suffix = format!("::{name}");
        manifest
            .read_paths
            .iter()
            .chain(&manifest.write_paths)
            .filter(|entry| entry.name.starts_with("@local:") && entry.name.ends_with(&suffix))
            .find_map(|entry| ui.store.find_path(&namespace.qualify(&entry.name)))
    };
    let export_open = local_path("export_open");
    assert_eq!(
        export_open.and_then(|key| ui.store.get(key)),
        Some(&UiValue::Bool(false))
    );
    let tab = local_path("gallery_tab").unwrap();
    for (section, page) in [
        ("workspace", "workspace_page"),
        ("craft", "craft_page"),
        ("data", "collections_page"),
    ] {
        if section != "workspace" {
            assert!(ui.store.set(tab, section.into()));
        }
        ui.pump(Duration::ZERO).unwrap();
        let page = ui.tree.find_by_key(ui.root(), page).unwrap();
        let heading = ui.tree.children(page)[0];
        let title = ui.tree.children(heading)[0];
        assert_eq!(
            ui.tree.style(title).unwrap().text_color,
            Color::from_srgb8(245, 245, 245, 255),
            "{section}"
        );
    }
}

#[cfg(feature = "manifest-json")]
#[test]
fn manifest_json_is_stable_and_round_trips() {
    let manifest = BuiltinAssetProvider::new().manifest();
    let json = manifest.to_json().unwrap();
    assert_eq!(
        json,
        BuiltinAssetProvider::default()
            .manifest()
            .to_json()
            .unwrap()
    );
    assert_eq!(
        serde_json::from_str::<fret_ui_assets::AssetBundleManifest>(&json).unwrap(),
        *manifest
    );
}

#[cfg(feature = "manifest-json")]
#[test]
fn manifest_revision_is_a_lossless_decimal_string() {
    let mut entry = BuiltinAssetProvider::new().manifest().packages[0].assets[0].clone();
    entry.revision = u64::MAX;
    let json = serde_json::to_value(&entry).unwrap();
    assert_eq!(json["revision"].as_str(), Some("18446744073709551615"));
    assert_eq!(
        serde_json::from_value::<fret_ui_assets::AssetEntry>(json.clone()).unwrap(),
        entry
    );
    for revision in [
        serde_json::json!(42),
        serde_json::json!("042"),
        serde_json::json!("+42"),
    ] {
        let mut invalid = json.clone();
        invalid["revision"] = revision;
        assert!(serde_json::from_value::<fret_ui_assets::AssetEntry>(invalid).is_err());
    }
}

#[test]
fn atlas_and_cue_assets_are_classified_by_name_and_reference() {
    let builtin = BuiltinAssetProvider::new();
    let roots = builtin.package_roots();
    let uri = roots
        .resolve("@fret-ui/app/components/feedback.fret")
        .unwrap();
    let mut cues = BTreeSet::new();
    classification::record_document_cues(
        br##"
        @fret(1)
        style (button) { @cue(click, "../sounds/click.bin"); }
        template Incomplete { text { width:; } }
        template Main {
            button @cue(click, "../sounds/\u{70}ress.bin")
            button { cue-confirm: ("../sounds/confirm.bin") }
            choreography mode ("ready") {
                from * -> Ready {
                    cue(r#"../sounds/ready.bin"#, haptic: "light") at 0ms
                }
            }
        }
        style (.motion) { @cue(focus, "@fret-ui/studio/media/bump.bin"); }
        "##,
        &uri,
        roots,
        &mut cues,
    )
    .unwrap();
    classification::record_document_cues(
        br#"@fret(23)
        template Future { button @cue(click, "../sounds/unknown.bin"); }
        "#,
        &uri,
        roots,
        &mut cues,
    )
    .unwrap();
    assert!(classification::record_document_cues(b"\xff", &uri, roots, &mut cues).is_err());
    assert_eq!(
        cues.iter().map(|uri| uri.as_str()).collect::<Vec<_>>(),
        [
            "@fret-ui/app/sounds/click.bin",
            "@fret-ui/app/sounds/confirm.bin",
            "@fret-ui/app/sounds/press.bin",
            "@fret-ui/app/sounds/ready.bin",
            "@fret-ui/studio/media/bump.bin",
        ]
    );
    for uri in cues {
        assert_eq!(classification::asset_kind(uri.rel_path(), true), "Cue");
    }
    for file in ["tiles_atlas.json", "tiles.atlas.json"] {
        assert_eq!(classification::asset_kind(file, false), "Atlas");
    }
    for file in [
        "click.ogg",
        "click.wav",
        "click.mp3",
        "click.flac",
        "rumble.cue",
    ] {
        assert_eq!(classification::asset_kind(file, false), "Cue");
    }
}

#[test]
fn every_embedded_blueprint_compiles() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn check(
        provider: &mut BuiltinAssetProvider,
        uri: &str,
        tags: &[CustomTagSpec],
    ) -> Result<(), BlueprintError> {
        let program = load(provider, uri)?.compile(tags)?;
        if let Some(warning) = program
            .analyze()
            .warnings
            .into_iter()
            .find(|warning| warning.message.starts_with("unused file-private style"))
        {
            return Err(warning);
        }
        if uri.ends_with("/gallery.fret") {
            program.manifest("Gallery")?;
        } else if uri == ICONS {
            program.manifest("Icon")?;
        }
        Ok(())
    }

    let tags = tags();
    let assets = BuiltinAssetProvider::new();
    let uris: Vec<String> = assets
        .manifest()
        .packages
        .iter()
        .flat_map(|package| package.assets.iter())
        .filter(|entry| entry.kind == AssetKind::Blueprint)
        .map(|entry| entry.uri.clone())
        .collect();
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(4, |count| count.get().min(8))
        .min(uris.len().max(1));
    let mut failures: Vec<(usize, String)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let uris = &uris;
                let tags = &tags;
                let next = &next;
                scope.spawn(move || {
                    let mut provider = BuiltinAssetProvider::new();
                    let mut local = Vec::new();
                    while let Some((idx, uri)) = {
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        uris.get(idx).map(|uri| (idx, uri))
                    } {
                        if let Err(error) = check(&mut provider, uri, tags) {
                            local.push((idx, format!("{uri}\n{error}")));
                        }
                    }
                    local
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect()
    });
    failures.sort_by_key(|(idx, _)| *idx);
    let failures: Vec<_> = failures.into_iter().map(|(_, msg)| msg).collect();
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn manifest_lists_declared_cues() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let assets = BuiltinAssetProvider::new();
    let tags = tags();
    let packages = &assets.manifest().packages;
    let mut cues_by_pkg: Vec<BTreeSet<String>> = vec![BTreeSet::new(); packages.len()];
    let mut work: Vec<(usize, String, String)> = Vec::new();
    for (pkg_idx, package) in packages.iter().enumerate() {
        let prefix = format!("{}/cues/", package.package_id);
        for entry in &package.assets {
            if entry.kind == AssetKind::Cue {
                cues_by_pkg[pkg_idx].insert(entry.uri.clone());
            } else if entry.kind == AssetKind::Blueprint {
                work.push((pkg_idx, prefix.clone(), entry.uri.clone()));
            }
        }
    }
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(4, |count| count.get().min(8))
        .min(work.len().max(1));
    let extracted: Vec<(usize, String)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let work = &work;
                let tags = &tags;
                let next = &next;
                scope.spawn(move || {
                    let mut provider = BuiltinAssetProvider::new();
                    let mut found = Vec::new();
                    while let Some((pkg_idx, prefix, uri)) = {
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        work.get(idx)
                    } {
                        for asset in load(&mut provider, uri)
                            .unwrap()
                            .extract_manifest_with_tags(tags)
                            .unwrap()
                            .assets
                        {
                            if asset.name.starts_with(prefix) {
                                found.push((*pkg_idx, asset.name.to_string()));
                            }
                        }
                    }
                    found
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect()
    });
    for (pkg_idx, cue) in extracted {
        cues_by_pkg[pkg_idx].insert(cue);
    }
    for (package, cues) in packages.iter().zip(cues_by_pkg) {
        assert_eq!(package.cue_uris, cues.into_iter().collect::<Vec<_>>());
    }
}

#[test]
fn registries_coexist_in_one_blueprint() {
    const MAIN: &str = "coexistence.fret";
    let mut provider = overlay();
    provider
        .primary_mut()
        .insert(
            MAIN,
            AssetBytes::Static(
                br#"@fret(1)
import "@fret-ui/app/gallery.fret" as app
import "@fret-ui/studio/gallery.fret" as studio
import "@fret-ui/icons/index.fret" as icons

theme dark @theme(palette: "dark") {
    import "@fret-ui/app/themes/dark.fret" as app
    import "@fret-ui/studio/themes/dark.fret" as studio
}
theme light @theme(palette: "light") {
    import "@fret-ui/app/themes/light.fret" as app
    import "@fret-ui/studio/themes/light.fret" as studio
}

template Fixture {
    app::Gallery
    studio::Gallery
    icons::Icon(path: $(icons::icon.settings), color: $(app::text.primary))
}
"#,
            ),
        )
        .unwrap();
    let program = load(&mut provider, MAIN).unwrap().compile(&tags()).unwrap();
    let manifest = program.manifest("Fixture").unwrap();
    for template in ["app::Gallery", "studio::Gallery", "icons::Icon"] {
        assert!(
            manifest
                .templates
                .iter()
                .any(|entry| entry.name == template)
        );
    }
}

#[test]
fn memory_overlay_replaces_a_transitive_component() {
    const MAIN: &str = "main.fret";
    const BUTTON: &str = "@fret-ui/app/components/button.fret";
    let mut provider = overlay();
    let (original, _) = embedded(provider.fallback_mut(), BUTTON);
    let replacement = std::str::from_utf8(original)
        .unwrap()
        .replacen(
            "@fret(1)",
            "@fret(1)\naction overlay_click() = \"overlay.click\"",
            1,
        )
        .replacen(
            "if (hold_ms == null) { emit self::activate() }",
            "if (hold_ms == null) { emit overlay_click(); emit self::activate() }",
            1,
        )
        .into_bytes();
    let memory = provider.primary_mut();
    memory
        .insert(
            MAIN,
            AssetBytes::Static(
                br#"@fret(1)
import "@fret-ui/app/themes/light.fret"
import "@fret-ui/app/index.fret"
template Main { Button; }
"#,
            ),
        )
        .unwrap();
    memory
        .insert(
            BUTTON,
            AssetBytes::Shared(Arc::from(replacement.as_slice())),
        )
        .unwrap();
    let source = load(&mut provider, MAIN).unwrap();
    let button = source
        .dependencies
        .iter()
        .find(|dep| dep.uri.as_str() == BUTTON)
        .unwrap();
    assert_eq!(
        source.source_snapshot(button.file_id).unwrap().bytes(),
        replacement
    );
    assert_eq!(provider.revision(BUTTON), Some(button.rev));
    assert!(
        source
            .dependencies
            .iter()
            .any(|dep| dep.uri.as_str() == "@fret-ui/app/components/field.fret")
    );
    let manifest = source.compile(&tags()).unwrap().manifest("Main").unwrap();
    assert!(
        manifest
            .actions
            .iter()
            .any(|entry| entry.name == "overlay.click")
    );
    assert_ne!(embedded(provider.fallback_mut(), BUTTON).0, replacement);
}

fn overlay() -> CompositeAssetProvider<MemoryAssetProvider, BuiltinAssetProvider> {
    let builtin = BuiltinAssetProvider::new();
    let memory = MemoryAssetProvider::new(builtin.package_roots().clone());
    CompositeAssetProvider::new(memory, builtin).unwrap()
}

#[test]
fn named_icons_share_geometry_and_use_scoped_color() {
    let mut assets = overlay();
    let catalog = load(&mut assets, ICONS).unwrap();
    let mut paths = Vec::new();
    let mut distinct = BTreeSet::new();
    let mut source =
        String::from("@fret(1)\nimport \"@fret-ui/icons/index.fret\" as icons\ntemplate Main {\n");
    for token in catalog
        .declarations("tokens")
        .flat_map(|block| &block.children)
    {
        let Some(name) = token.tag.strip_prefix("$icon.") else {
            continue;
        };
        if name == "default-color" {
            continue;
        }
        let data = token.arg(0).and_then(|entry| entry.as_str()).unwrap();
        assert!(distinct.insert(data), "duplicate path for {name}");
        paths.push(data);
        writeln!(source, "    icons::Icon(path: $(icons::icon.{name}))").unwrap();
    }
    assert!(paths.len() >= 58);
    source.push_str(
        r#"    box {
        @tokens { icon.default-color: #2563eb; }
        icons::Icon(path: $(icons::icon.plus), size: 24.0, stroke_width: 2.0, color: $(icon.default-color))
    }
    icons::Icon(path: $(icons::icon.minus), color: #df491f)
}
"#,
    );
    assets
        .primary_mut()
        .insert(
            "icons.fret",
            AssetBytes::Shared(Arc::from(source.into_bytes())),
        )
        .unwrap();
    let program = load(&mut assets, "icons.fret")
        .unwrap()
        .compile(&tags())
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();

    let children = tree.children(mounted.root());
    assert_eq!(children.len(), paths.len() + 2);
    for (&node, &data) in children.iter().zip(&paths) {
        assert_icon(
            &tree,
            node,
            data,
            16.0,
            2.25,
            Color::from_srgb8(117, 117, 117, 255),
        );
    }
    let scoped = tree.children(children[paths.len()])[0];
    assert_icon(
        &tree,
        scoped,
        "M12 5v14 M5 12h14",
        24.0,
        2.0,
        Color::from_srgb8(37, 99, 235, 255),
    );
    let explicit = children[paths.len() + 1];
    assert_icon(
        &tree,
        explicit,
        "M5 12h14",
        16.0,
        2.25,
        Color::from_srgb8(223, 73, 31, 255),
    );
}

#[test]
fn integer_icon_sizes_keep_a_one_and_a_half_pixel_painted_stroke() {
    let mut assets = overlay();
    assets
        .primary_mut()
        .insert(
            "stroke.fret",
            AssetBytes::Static(
                br#"
        @fret(1)
        import "@fret-ui/icons/index.fret" as icons
        template Main {
            icons::Icon(path: $(icons::icon.minus), size: 16)
            icons::Icon(path: $(icons::icon.plus), size: 24)
        }
    "#,
            ),
        )
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = load(&mut assets, "stroke.fret")
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let mut text = TextLayoutCache::default();
    let mut paint = PaintCache::default();
    let mut draw = DrawList::default();
    let input = SurfaceFrameInput::new(mount.root(), ViewportMetrics::new([64., 48.]), 1., 0.);
    SurfaceFrame {
        tree: &mut tree,
        store: &mut store,
        text: &mut text,
        paint_cache: &mut paint,
        draw_list: &mut draw,
    }
    .step(input, [&mut mount], |_| {})
    .unwrap();
    let painted: Vec<_> = draw
        .commands()
        .iter()
        .filter_map(|command| match command {
            DrawCmd::GlyphRun {
                source: GlyphRunSource::Icon { index, bounds },
                ..
            } => Some((*index, *bounds)),
            _ => None,
        })
        .collect();
    assert_eq!(painted.len(), 2);
    for ((index, bounds), size) in painted.into_iter().zip([16., 24.]) {
        assert_eq!(bounds.width, size);
        let icon = &draw.icons()[index as usize];
        let painted_width = icon.paint_bounds(bounds, None).width - icon.fit_rect(bounds).width;
        assert!(
            (painted_width - 1.5).abs() < 0.001,
            "{size}px icon painted a {painted_width}px stroke"
        );
    }
}

fn assert_icon(
    tree: &UiTree,
    node: NodeId,
    data: &str,
    size: f32,
    stroke_width: f32,
    color: Color,
) {
    let Some(NodeKind::Icon(icon)) = tree.kind(node) else {
        panic!("expected icon with path {data}");
    };
    assert_eq!(icon.view_box(), Rect::new(0.0, 0.0, 24.0, 24.0));
    let [path] = icon.paths() else {
        panic!("expected one path for {data}");
    };
    assert_eq!(path.data, data);
    assert_eq!(
        path.style,
        IconStyle::Stroke {
            width: stroke_width
        }
    );
    assert_eq!(path.line_cap, StrokeLineCap::Round);
    assert_eq!(path.line_join, StrokeLineJoin::Round);
    let style = tree.style(node).unwrap();
    assert_eq!(style.width, Length::Px(size));
    assert_eq!(style.height, Length::Px(size));
    assert_eq!(style.text_color, color);
}

#[test]
fn embedded_app_controls_mount_and_update_live() {
    use std::time::Duration;

    use fret_core::{InputEvent, KeyCode, KeyStroke, NavDirection, semantics::SemanticsRole};
    use fret_data::UiValue;
    use fret_test::{Finder, FretTester};

    let mut assets = overlay();
    assets
        .primary_mut()
        .insert(
            "app-live.fret",
            AssetBytes::Static(include_bytes!("fixtures/app_live.fret")),
        )
        .unwrap();
    let mut ui = FretTester::mount_with_options(
        load(&mut assets, "app-live.fret").unwrap(),
        "Fixture",
        (720.0, 640.0),
        &tags(),
        app_live::store(),
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let node = |ui: &FretTester, key| {
        ui.tree
            .find_by_key(ui.root(), key)
            .unwrap_or_else(|| panic!("missing {key}"))
    };
    let path = |ui: &FretTester, name| {
        let mount = ui.mounted().unwrap();
        ui.store
            .find_path(&mount.namespace().qualify(name))
            .unwrap()
    };

    let lower = node(&ui, "slider_thumb");
    let upper = node(&ui, "slider_upper_thumb");
    assert_eq!(
        ui.tree.semantic_node(upper).unwrap().role,
        SemanticsRole::Slider
    );
    assert!(ui.tree.set_focus_in(ui.root(), lower));
    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Arrow(NavDirection::Right), Default::default()),
            repeat: false,
        })
        .consumed
    );
    ui.pump(Duration::ZERO).unwrap();
    let limits = ui
        .store
        .get(path(&ui, "range_limits"))
        .and_then(UiValue::as_list)
        .unwrap();
    assert_eq!(
        limits.iter().map(UiValue::as_f64).collect::<Vec<_>>(),
        [Some(25.0), Some(80.0)]
    );

    let [label] = Finder::Key("toggle_item_label")
        .and(Finder::Label("Final"))
        .find(&ui.snapshot())
        .try_into()
        .unwrap();
    let final_tool = ui.tree.parent(label).unwrap();
    assert_eq!(
        ui.tree.semantic_node(final_tool).unwrap().labelled_by,
        Some(label)
    );
    assert!(ui.tree.set_focus_in(ui.root(), final_tool));
    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Space, Default::default()),
            repeat: false,
        })
        .consumed
    );
    ui.dispatch(InputEvent::KeyUp {
        stroke: KeyStroke::logical(KeyCode::Space, Default::default()),
    });
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(
        ui.store
            .get(path(&ui, "selected_tool"))
            .and_then(UiValue::as_str),
        Some("final")
    );
    ui.click(&Finder::Key("checkbox_group_all"), true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let exports = ui
        .store
        .get(path(&ui, "selected_exports"))
        .and_then(UiValue::as_list)
        .unwrap();
    assert_eq!(exports, [UiValue::from("draft"), UiValue::from("final")]);
    ui.click(
        &Finder::Key("toggle_trigger").and(Finder::Label("Pin")),
        true,
    )
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(
        ui.store.get(path(&ui, "pinned")),
        Some(&UiValue::Bool(true))
    );

    let avatar = ui.tree.semantic_node(node(&ui, "avatar")).unwrap();
    assert_eq!(avatar.role, SemanticsRole::Image);
    assert_eq!(avatar.label.as_deref(), Some("Ada Lovelace"));
    assert!(
        matches!(ui.tree.kind(node(&ui, "avatar_initials")), Some(NodeKind::Text(value)) if value.as_str() == "AL")
    );
    let skeleton = node(&ui, "skeleton");
    assert_eq!(ui.tree.bounds(skeleton).unwrap().width, 120.0);
    let loading = path(&ui, "loading");
    assert!(ui.store.set(loading, false.into()));
    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.tree.kind(skeleton).is_none());
}

#[test]
fn site_demos_mount_under_default_sandbox_limits() {
    use std::num::NonZeroU32;
    use std::path::Path;

    use fret_data::{
        BlueprintDraft, ColorScheme, GpuAdmissionLimits, GpuSurfaceBounds, MountId, SandboxLimits,
        SandboxPolicy, SandboxTags, SurfaceEnvironment,
        asset::{AssetUri, load_blueprint_with_policy},
        patch::EnvironmentScope,
    };

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let demos = [
        ("site/demos/playground/presets/dual-skin.fret", false),
        ("site/demos/playground/presets/game-hud.fret", false),
        ("site/demos/playground/presets/focus-draft.fret", false),
        ("site/demos/playground/presets/backdrop-blur.fret", false),
        ("site/demos/gallery/stories/app.fret", true),
        ("site/demos/gallery/stories/studio.fret", true),
    ];

    for (rel, trusted) in demos {
        let code = std::fs::read_to_string(repo_root.join(rel))
            .unwrap_or_else(|error| panic!("read {rel}: {error}"));
        let mut policy = SandboxPolicy::for_mount(MountId("mod.browser".into()));
        assert_eq!(policy.limits.max_nodes, SandboxLimits::default().max_nodes);
        assert_eq!(policy.limits.max_nodes, 4096);
        policy.allowed_tags = policy.allowed_tags | SandboxTags::VIEWPORT | SandboxTags::CUSTOM;
        policy.gpu_surface = Some(GpuSurfaceBounds {
            attachment_extent: [2048, 2048],
            max_scale: 2.0,
            max_samples_per_pixel: NonZeroU32::MIN,
        });
        policy.limits.gpu = GpuAdmissionLimits {
            max_backdrop_blurs: 4,
            max_nesting_depth: 8,
            ..GpuAdmissionLimits::default()
        };
        policy.allow_read("demo.shield_max");
        policy.allow_read("demo.private_gauge");
        policy.allow_read("demo.trace_top");
        policy.allow_asset("demo.fret");
        for prefix in [
            "@fret-ui/app/components",
            "@fret-ui/app/cues",
            "@fret-ui/app/themes",
            "@fret-ui/studio/components",
            "@fret-ui/studio/cues",
            "@fret-ui/studio/themes",
        ] {
            policy.allow_asset_prefix(prefix);
        }
        policy.allow_asset("@fret-ui/icons/index.fret");

        let mut assets = overlay();
        assets
            .primary_mut()
            .insert("demo.fret", AssetBytes::Shared(code.into_bytes().into()))
            .unwrap();
        let uri = AssetUri::new("demo.fret").unwrap();
        let blueprint = match load_blueprint_with_policy(&mut assets, &uri, &policy)
            .unwrap_or_else(|error| panic!("load {rel}: {error}"))
        {
            LoadOutcome::Ready(bp) => bp,
            _ => panic!("expected synchronous load for {rel}"),
        };

        let preflight = fret_tooling::sandbox::preflight(&blueprint, &tags(), &policy, rel);
        assert!(
            preflight.is_empty(),
            "{rel} failed static sandbox preflight under default 4096 limit: {preflight:#?}"
        );

        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let shield = store.path("demo.shield_max");
        let _ = store.set(shield, 100i64.into());
        let mut env = SurfaceEnvironment::new(ViewportMetrics::new([640.0, 480.0]), 1.0, 1.0);
        env.color_scheme = Some(ColorScheme::Dark);
        let mount_policy = if trusted {
            SandboxPolicy::trusted()
        } else {
            policy.clone()
        };
        let mounted = BlueprintDraft::new(blueprint)
            .mount_with_tags(
                &mut tree,
                &mut store,
                "Demo",
                MountOptions {
                    namespace: (!trusted).then(|| MountId("mod.browser".into())),
                    environment: EnvironmentScope::Initial(env),
                    ..Default::default()
                },
                &mount_policy,
                &tags(),
            )
            .unwrap_or_else(|issues| {
                panic!("{rel} failed sandbox mount under default 4096 limit: {issues:#?}")
            });
        assert!(tree.kind(mounted.root()).is_some(), "{rel} root missing");
    }
}

#[test]
fn stories_index_keeps_projection_headroom_below_limit() {
    let mut assets = BuiltinAssetProvider::new();
    let blueprint = load(&mut assets, "@fret-ui/stories/index.fret").unwrap();
    let projections = blueprint.source_snapshots.len();
    assert!(
        projections <= 380,
        "@fret-ui/stories/index.fret used {projections}/512 import projections; narrow barrel index.fret imports in stories to preserve catalog headroom"
    );
}
