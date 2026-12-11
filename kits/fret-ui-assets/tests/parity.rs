use std::{collections::BTreeSet, fs, path::Path, time::Duration};

use fret_core::{UiTree, layout::ViewportMetrics, text::TextContent};
use fret_data::{
    DataStore, SurfaceEnvironment,
    asset::{AssetBytes, AssetProvider, AssetStatus},
    patch::{CustomTagSpec, MountOptions},
};
use fret_test::{FretTester, matrix::MemoryFixtureAssets};
use fret_tooling::project::read_manifest;
use fret_ui_assets::{AssetKind, BuiltinAssetProvider, PackageManifest};

#[path = "../build/classification.rs"]
mod classification;
#[path = "fixtures/packages.rs"]
mod package_fixtures;
#[path = "../build/sha256.rs"]
mod sha256;

use package_fixtures::{APP_MANIFEST, blueprint, fixture as app, packages, project};

const ICONS: &str = "@fret_ui/icons/src/index.fret";
const MIRRORS: [(&str, &str, &str); 6] = [
    ("@fret_ui/app", "fret-ui-app", "fret-ui-app"),
    ("@fret_ui/game", "fret-ui-game", "fret-ui-game"),
    ("@fret_ui/hud_recipes", "fret-ui-hud", "recipes/hud"),
    ("@fret_ui/icons", "fret-ui-icons", "fret-ui-icons"),
    ("@fret_ui/stories", "fret-ui-stories", "stories"),
    ("@fret_ui/studio", "fret-ui-studio", "fret-ui-studio"),
];

fn kit_tags(kit: &str) -> &'static [CustomTagSpec] {
    static INSPECTOR_TAGS: [CustomTagSpec; 3] = [
        fret_inspector::ModelInspectorParts::TAG_SPEC,
        fret_inspector::color::ColorPickerParts::tag("hdr_color_picker"),
        fret_inspector::asset::ASSET_PICKER_TAG,
    ];
    match kit {
        "fret-base" => fret_base::CONTROL_TAGS,
        "fret-datetime" => fret_datetime::mount::DATETIME_TAGS,
        "fret-table" => &[fret_table::DATA_TABLE_TAG],
        "fret-grid" => &[fret_grid::DATA_GRID_TAG],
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

fn embedded(assets: &mut BuiltinAssetProvider, uri: &str) -> (&'static [u8], u64) {
    match assets.fetch(uri) {
        AssetStatus::Ready {
            bytes: AssetBytes::Static(bytes),
            rev,
        } => (bytes, rev),
        _ => panic!("expected static asset {uri}"),
    }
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
    let registries = repo_root.join("registries");
    let mut assets = BuiltinAssetProvider::new();
    assert_eq!(assets.manifest().packages.len(), MIRRORS.len());
    for ((id, directory, canonical), package) in
        MIRRORS.into_iter().zip(&assets.manifest().packages)
    {
        assert_eq!(package.package_id, id);
        compare_tree(
            &mut assets,
            package,
            &crate_root.join("assets").join(directory),
        );
        if registries.is_dir() {
            compare_tree(&mut assets, package, &registries.join(canonical));
        }
    }
    if registries.is_dir() {
        for license in ["LICENSE-APACHE", "LICENSE-MIT"] {
            assert_eq!(
                fs::read(crate_root.join(license)).unwrap(),
                fs::read(repo_root.join(license)).unwrap()
            );
        }
    }
}

#[test]
fn typed_select_options_project_to_choice_items_within_the_app_package() {
    let source = r#"@fret(1)
import { ChoiceItem, SelectOption, choice_item } from "./components/select.fret"
const option: SelectOption<Int> = { id: 1u64, label: "Balanced", value: 2 }
const choice: ChoiceItem = choice_item(option)
export component Main() {
    text(
        choice.id == option.id && option.value == 2 && !choice.disabled
            ? choice.label : "Invalid choice projection",
        key: "option_value",
    )
}
"#;
    let compilation = project("@fret_ui/app/src/core.fret", |uri| {
        (uri.rel_path() == "src/core.fret").then(|| source.as_bytes().to_vec())
    });
    let mut ui = FretTester::mount(blueprint(&compilation), "Main", (160.0, 80.0), &[]).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let node = ui.tree.find_by_key(ui.root(), "option_value").unwrap();
    assert_eq!(
        ui.tree.text_content(node).map(TextContent::as_str),
        Some("Balanced")
    );

    let external = r#"@fret(1)
import { choice_item } from "@fret_ui/app/components/select.fret"
export component Main() { frame() }
"#;
    let error =
        MemoryFixtureAssets::new(&[("fret.toml", APP_MANIFEST), ("src/main.fret", external)])
            .with_packages(packages())
            .load("src/main.fret")
            .unwrap_err();
    assert!(error.to_string().contains("choice_item"), "{error}");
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
            "@fret_ui/app",
            &["fret-base", "fret-datetime", "fret-grid", "fret-table"][..],
        ),
        ("@fret_ui/game", &[][..]),
        ("@fret_ui/hud_recipes", &["fret-base", "fret-game"][..]),
        ("@fret_ui/icons", &[][..]),
        (
            "@fret_ui/stories",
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
            "@fret_ui/studio",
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
        let manifest_uri = format!("{id}/fret.toml");
        let (manifest_bytes, _) = embedded(&mut assets, &manifest_uri);
        let descriptor = read_manifest(std::str::from_utf8(manifest_bytes).unwrap()).unwrap();
        assert_eq!(descriptor.name, id);
        for target in descriptor.exports.values() {
            embedded(&mut assets, &format!("{id}/{target}"));
        }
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
    let (same, same_revision) = embedded(&mut assets, "@fret_ui//icons/./src/index.fret");
    assert!(std::ptr::eq(bytes, same));
    assert_eq!(revision, same_revision);
    assert_eq!(assets.revision(ICONS), Some(revision));
    let missing = "@fret_ui/icons/src/missing.fret";
    assert!(matches!(assets.fetch(missing), AssetStatus::NotFound));
    assert_eq!(assets.revision(missing), None);
    let outside = "@fret_ui/icons/../app/index.fret";
    assert!(matches!(assets.fetch(outside), AssetStatus::Error(_)));
    assert_eq!(assets.revision(outside), None);
}

#[test]
fn studio_publications_mount_with_manifest_required_kits() {
    let provider = BuiltinAssetProvider::new();
    let source = r#"@fret(1)
import { AssetGrid, ColorPickerPopover, studio_dark } from "@fret_ui/studio"
export component Main() {
    state color_open: Bool = true
    col() @theme(apply: studio_dark) {
        AssetGrid()
        ColorPickerPopover(open <=> color_open)
    }
}
"#;
    for (package, entry, source) in [
        ("@fret_ui/studio", "Main", app(source)),
        (
            "@fret_ui/stories",
            "Story",
            blueprint(&project("@fret_ui/stories/src/studio/tools.fret", |_| None)),
        ),
    ] {
        source
            .compile(&manifest_tags(&provider, package))
            .unwrap()
            .mount(
                &mut UiTree::new(),
                &mut DataStore::new(),
                entry,
                MountOptions::default(),
            )
            .unwrap();
    }
}

#[test]
fn app_core_mounts_with_base_controls() {
    #[cfg(not(feature = "app-core"))]
    use fret_base::{BaseRuntime, CONTROL_TAGS, builtin_descriptor_catalog as descriptor_catalog};
    #[cfg(feature = "app-core")]
    use fret_ui_assets::app_core::{BaseRuntime, CONTROL_TAGS, ENTRY, descriptor_catalog};
    #[cfg(not(feature = "app-core"))]
    const ENTRY: &str = "@fret_ui/app/src/core.fret";

    embedded(&mut BuiltinAssetProvider::new(), ENTRY);
    let source = r#"@fret(1)
import { Button, dark } from "@fret_ui/app/core.fret"
export component Main() {
    col() @theme(apply: dark) { Button(label: "Apply") }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = app(source)
        .compile(CONTROL_TAGS)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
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
    let expected = fret_tooling::stories::embedded_story_sources(
        &mut assets,
        BuiltinAssetProvider::new()
            .manifest()
            .packages
            .iter()
            .flat_map(|package| &package.assets)
            .map(|entry| entry.uri.as_str()),
    );
    assert_eq!(sources, expected);
    assert_eq!(sources.len(), 23);
    for (uri, source) in sources {
        assert!(std::ptr::eq(
            source.as_bytes(),
            embedded(&mut assets, uri.as_str()).0
        ));
        let compilation = project(uri.as_str(), |_| None);
        assert_eq!(compilation.entry_source().unwrap().text(), source, "{uri}");
        let program = blueprint(&compilation)
            .compile(&fret_tooling::standard_tags())
            .unwrap();
        assert!(program.is_entry_template("Story"), "{uri}");
    }
}

#[test]
fn story_palettes_follow_the_host_environment_without_remounting() {
    let source = r#"@fret(1)
import { Story } from "@fret_ui/stories/app/surfaces.fret"
import { light, dark, high_contrast } from "@fret_ui/app/core.fret"
extern readonly night: Bool = "night"
export component Main() {
    col(key: "story_scope")
        @theme(apply: $env.prefers_high_contrast ? high_contrast : (night ? dark : light)) {
        Story()
    }
}
"#;
    let mut store = DataStore::new();
    let night = store.key::<bool>("night");
    assert!(store.set_typed(night, false));
    let mut ui = FretTester::mount_with_store(
        app(source),
        "Main",
        (800., 640.),
        &fret_tooling::standard_tags(),
        store,
    )
    .unwrap();
    let mut samples = Vec::new();
    for (dark, high_contrast) in [(false, false), (true, false), (true, true)] {
        let _ = ui.store.set_typed(night, dark);
        let mut environment = SurfaceEnvironment::new(ViewportMetrics::new([800., 640.]), 1., 1.);
        environment.high_contrast = high_contrast;
        ui.store
            .set_surface_environment(&ui.tree, ui.root(), environment);
        ui.pump(Duration::ZERO).unwrap();
        let scope = ui.tree.find_by_key(ui.root(), "story_scope").unwrap();
        let [sample] = ui.tree.children(scope) else {
            panic!("expected the story's root surface");
        };
        samples.push((*sample, ui.tree.style(*sample).unwrap().background));
    }
    assert_eq!(samples[0].0, samples[1].0);
    assert_eq!(samples[1].0, samples[2].0);
    assert_ne!(samples[0].1, samples[1].1);
    assert_ne!(samples[1].1, samples[2].1);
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
        .resolve("@fret_ui/app/src/components/feedback.fret")
        .unwrap();
    let source = br##"@fret(1)
export enum Phase { Idle, Ready }
skin FeedbackCue {
    cue_asset: ("@fret_ui/studio/media/bump.bin")
}
export component Feedback() {
    state phase: Phase = .Idle
    choreography feedback(phase) {
        from .Idle -> .Ready {
            cue(r#"../../sounds/ready.bin"#) at 0ms
        }
    }
    col &plate() {
        button(cue_asset: "../../sounds/\u{70}ress.bin")
        button(skin: FeedbackCue)
    }
}
"##;
    assert!(
        fret_syntax::parse_bytes(source)
            .unwrap()
            .diagnostics()
            .is_empty()
    );
    let mut cues = BTreeSet::new();
    classification::record_document_cues(source, &uri, roots, &mut cues).unwrap();
    assert!(classification::record_document_cues(b"\xff", &uri, roots, &mut cues).is_err());
    assert_eq!(
        cues.iter().map(|uri| uri.as_str()).collect::<Vec<_>>(),
        [
            "@fret_ui/app/sounds/press.bin",
            "@fret_ui/app/sounds/ready.bin",
            "@fret_ui/studio/media/bump.bin",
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

    let mut assets = BuiltinAssetProvider::new();
    let entries: Vec<(String, &'static [u8])> = assets
        .manifest()
        .packages
        .iter()
        .flat_map(|package| package.assets.iter())
        .filter(|entry| entry.kind == AssetKind::Blueprint)
        .map(|entry| entry.uri.clone())
        .collect::<Vec<_>>()
        .into_iter()
        .map(|uri| {
            let (bytes, _) = embedded(&mut assets, &uri);
            (uri, bytes)
        })
        .collect();
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(4, |count| count.get().min(8))
        .min(entries.len().max(1));
    let mut failures: Vec<(usize, String)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let entries = &entries;
                let next = &next;
                scope.spawn(move || {
                    let mut local = Vec::new();
                    while let Some((idx, (uri, bytes))) = {
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        entries.get(idx).map(|entry| (idx, entry))
                    } {
                        let parsed = fret_syntax::parse_bytes(bytes).unwrap();
                        if !parsed.diagnostics().is_empty() {
                            local.push((idx, format!("{uri}: {:?}", parsed.diagnostics())));
                            continue;
                        }
                        let compilation = project(uri, |_| None);
                        if compilation.bundle.is_none() {
                            local.push((idx, format!("{uri}: {:?}", compilation.diagnostics)));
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
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn manifest_lists_declared_cues() {
    let mut assets = BuiltinAssetProvider::new();
    let roots = assets.package_roots().clone();
    let mut declared = BTreeSet::new();
    for package in &assets.manifest().packages {
        for entry in &package.assets {
            if entry.kind == AssetKind::Blueprint {
                let uri = roots.resolve(&entry.uri).unwrap();
                let (bytes, _) = embedded(&mut assets, &entry.uri);
                classification::record_document_cues(bytes, &uri, &roots, &mut declared).unwrap();
            }
        }
    }
    for package in &assets.manifest().packages {
        let expected: BTreeSet<_> = package
            .assets
            .iter()
            .filter(|asset| asset.kind == AssetKind::Cue)
            .map(|asset| asset.uri.as_str())
            .chain(
                declared
                    .iter()
                    .filter(|uri| uri.package_id() == Some(&package.package_id))
                    .map(|uri| uri.as_str()),
            )
            .collect();
        assert!(package.cue_uris.iter().map(String::as_str).eq(expected));
    }
}

#[test]
fn registries_coexist_in_one_blueprint() {
    let compilation = project("@fret_ui/stories/src/coexistence.fret", |_| None);
    let program = blueprint(&compilation)
        .compile(&fret_tooling::standard_tags())
        .unwrap();
    assert!(program.is_entry_template("Story"));
    let sources = compilation
        .sources
        .values()
        .map(|source| source.uri())
        .collect::<Vec<_>>();
    for uri in [
        "@fret_ui/app/src/index.fret",
        "@fret_ui/studio/src/index.fret",
        ICONS,
    ] {
        assert!(sources.contains(&uri), "missing {uri}");
    }
}

#[test]
fn memory_overlay_replaces_a_transitive_component() {
    const BUTTON: &str = "@fret_ui/app/src/components/button.fret";
    let mut assets = BuiltinAssetProvider::new();
    let (bytes, revision) = embedded(&mut assets, BUTTON);
    let replacement = std::str::from_utf8(bytes)
        .unwrap()
        .replacen(
            "@fret(1)",
            "@fret(1)\naction overlay_click() = \"overlay.click\"",
            1,
        )
        .replacen(
            "on press => emit self::activate()",
            "on press => { emit overlay_click(); emit self::activate() }",
            1,
        );
    const MAIN: &str = r#"@fret(1)
import { Button } from "./core.fret"
export component Main() { Button() }
"#;
    const GALLERY: &str = "@fret_ui/app/src/gallery.fret";
    let compilation = project(GALLERY, |uri| match uri.as_str() {
        BUTTON => Some(replacement.as_bytes().to_vec()),
        GALLERY => Some(MAIN.as_bytes().to_vec()),
        _ => None,
    });
    assert!(
        compilation
            .sources
            .values()
            .any(|source| { source.uri() == BUTTON && source.text() == replacement })
    );
    let ui = blueprint(&compilation);
    let manifest = ui
        .compile(&fret_tooling::standard_tags())
        .unwrap()
        .manifest("Main")
        .unwrap();
    assert!(
        manifest
            .actions
            .iter()
            .any(|entry| entry.name == "overlay.click")
    );
    assert_eq!(embedded(&mut assets, BUTTON), (bytes, revision));
}

#[test]
fn named_icons_reference_distinct_embedded_geometry() {
    let mut assets = BuiltinAssetProvider::new();
    let (bytes, _) = embedded(&mut assets, ICONS);
    let source = std::str::from_utf8(bytes).unwrap();
    let mut distinct = BTreeSet::new();
    for line in source
        .lines()
        .filter_map(|line| line.split_once("AssetRef<Icon> = \""))
    {
        let uri = format!("@fret_ui/icons/{}", line.1.trim_end_matches('"'));
        let (bytes, _) = embedded(&mut assets, &uri);
        assert!(distinct.insert(bytes), "duplicate geometry in {uri}");
    }
    assert!(distinct.len() >= 58);
}

#[test]
fn stories_index_keeps_projection_headroom_below_limit() {
    let compilation = project("@fret_ui/stories/src/index.fret", |_| None);
    assert!(
        compilation.bundle.is_some(),
        "{:?}",
        compilation.diagnostics
    );
    let projections = compilation.sources.len();
    assert!(
        projections <= 380,
        "{projections}/512 import projections used by the stories index"
    );
}
