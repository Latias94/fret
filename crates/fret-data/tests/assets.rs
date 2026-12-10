#![cfg(feature = "source")]

use std::sync::Arc;

use fret_data::asset::{
    AssetBytes, AssetLoader, AssetProvider, AssetStatus, AssetUri, LoadOutcome,
    MemoryAssetProvider, PackageRootError, PackageRoots, load_blueprint,
    load_blueprint_with_policy, load_blueprint_with_sources,
};
use fret_data::patch::CustomTagSpec;
use fret_data::{SandboxPolicy, SourceStore, UiBlueprint};
use fret_syntax::ParseLimits;

#[derive(Default)]
struct Provider {
    catalog: MemoryAssetProvider,
    fetched: Vec<String>,
    pending: Option<&'static str>,
}

impl Provider {
    fn insert(&mut self, uri: &str, source: &'static str) -> u64 {
        self.catalog
            .insert(uri, AssetBytes::Static(source.as_bytes()))
            .unwrap()
    }
}

impl AssetProvider for Provider {
    fn package_roots(&self) -> &PackageRoots {
        self.catalog.package_roots()
    }

    fn supports_scheme(&self, scheme: &str) -> bool {
        scheme == "asset"
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        self.fetched.push(uri.into());
        if self.pending == Some(uri) {
            AssetStatus::Pending
        } else {
            self.catalog.fetch(uri)
        }
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.catalog.revision(uri)
    }
}

fn ready(outcome: LoadOutcome) -> UiBlueprint {
    let LoadOutcome::Ready(blueprint) = outcome else {
        panic!("expected ready blueprint: {outcome:?}");
    };
    blueprint
}

#[test]
fn exported_imports_preserve_both_alias_forms() {
    let mut provider = Provider::default();
    provider.insert(
        "root.fret",
        r#"@fret(1)
import "./barrel.fret" as kit
export component Main() { kit::Card(); kit::detail::Card() }
"#,
    );
    provider.insert(
        "barrel.fret",
        r#"@fret(1)
export import { Card } from "./card.fret"
export import "./card.fret" as detail
"#,
    );
    provider.insert(
        "card.fret",
        r#"@fret(1)
const message: String = "from card"
export component Card() { text(message) }
"#,
    );
    let blueprint =
        ready(load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap());
    let mut tree = fret_core::UiTree::new();
    let mut store = fret_data::DataStore::new();
    let mounted =
        fret_data::patch::mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let [first, second]: [_; 2] = tree.children(mounted.root()).try_into().unwrap();
    for node in [first, second] {
        assert_eq!(tree.text_content(node).unwrap().as_str(), "from card");
    }
}

#[test]
fn named_imports_keep_private_state_and_computed_values_separate() {
    let mut provider = Provider::default();
    provider.insert(
        "root.fret",
        r#"@fret(1)
import { First } from "./first.fret"
import { Second } from "./second.fret"
export component Main() { First(); Second() }
"#,
    );
    provider.insert(
        "first.fret",
        r#"@fret(1)
state count: Int = 0
computed label: String = f"{count}"
export component First() { button { on click => set count = count + 1; text(label) } }
"#,
    );
    provider.insert(
        "second.fret",
        r#"@fret(1)
state count: Int = 0
computed label: String = f"{count}"
export component Second() { button { on click => set count = count + 2; text(label) } }
"#,
    );
    let uri = AssetUri::new("root.fret").unwrap();
    let blueprint = ready(load_blueprint(&mut provider, &uri).unwrap());
    let mut tree = fret_core::UiTree::new();
    let mut store = fret_data::DataStore::new();
    let mut mounted =
        fret_data::patch::mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let [first, second]: [_; 2] = tree.children(mounted.root()).try_into().unwrap();
    for (clicked, expected) in [(first, ["1", "0"]), (second, ["1", "2"])] {
        assert!(tree.trigger(
            clicked,
            &fret_core::EventKind::Click,
            fret_core::ChangeSource::Programmatic
        ));
        assert!(
            store
                .publish_frame(&mut tree, [&mut mounted])
                .unwrap()
                .actions
                .is_empty()
        );
        for (node, label) in [first, second].into_iter().zip(expected) {
            let text = tree.children(node)[0];
            assert_eq!(tree.text_content(text).unwrap().as_str(), label);
        }
    }
}

#[test]
fn imported_public_part_does_not_grant_access_to_a_private_part() {
    let mut provider = Provider::default();
    provider.insert(
        "leaf.fret",
        r#"@fret(1)
export component Leaf() {
    col {
        row as part private_panel
        row as export part title: Skin<Paint>
    }
}
"#,
    );
    provider.insert(
        "root.fret",
        r#"@fret(1)
import "./leaf.fret" as ui
export component Main() { ui::Leaf() { override part title { opacity: 0.5 } } }
"#,
    );
    let uri = AssetUri::new("root.fret").unwrap();
    let blueprint = ready(load_blueprint(&mut provider, &uri).unwrap());
    let mut tree = fret_core::UiTree::new();
    let mut store = fret_data::DataStore::new();
    let mounted =
        fret_data::patch::mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let [private, public] = tree.children(tree.children(mounted.root())[0]) else {
        panic!("expected the two leaf parts");
    };
    assert_eq!(tree.style(*private).unwrap().opacity, 1.0);
    assert_eq!(tree.style(*public).unwrap().opacity, 0.5);

    provider.insert(
        "root.fret",
        r#"@fret(1)
import "./leaf.fret" as ui
export component Main() { ui::Leaf() { override part private_panel { opacity: 0.25 } } }
"#,
    );
    let error = load_blueprint(&mut provider, &uri).unwrap_err();
    assert!(error.message.starts_with("E412:"), "{error}");
}

#[test]
fn diamond_deduplicates_and_reuses_physical_source_snapshots() {
    const LEAF: &str = "@fret(1)\n// 雪\nexport component Leaf() { row(w: 12px) }\n";
    let mut provider = Provider::default();
    provider.insert(
        "root.fret",
        r#"@fret(1)
import "./left.fret"
import "./right.fret"
import "./leaf.fret" as ui
import "././leaf.fret" as ui
export component Main() { ui::Leaf() }
"#,
    );
    provider.insert("left.fret", "@fret(1)\nimport \"./leaf.fret\" as leaf\n");
    provider.insert("right.fret", "@fret(1)\nimport \"./leaf.fret\" as leaf\n");
    let rev = provider.insert("leaf.fret", LEAF);
    let mut sources = SourceStore::default();
    let uri = AssetUri::new("root.fret").unwrap();
    let blueprint = ready(load_blueprint_with_sources(&mut provider, &uri, &mut sources).unwrap());

    let order = ["root.fret", "left.fret", "right.fret", "leaf.fret"];
    assert_eq!(provider.fetched, order);
    let deps = &blueprint.dependencies;
    assert_eq!(
        deps.iter().map(|dep| dep.uri.as_str()).collect::<Vec<_>>(),
        order
    );
    let leaf = &deps[3];
    assert_eq!(leaf.rev, rev);
    let snapshot = blueprint.source_snapshot(leaf.file_id).unwrap();
    assert_eq!(snapshot.uri(), Some(&leaf.uri));
    let [declaration]: [_; 1] = blueprint
        .declarations("component")
        .filter(|node| node.span.file_id == leaf.file_id)
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert!(declaration.exported);
    let span = declaration.arg(0).unwrap().span;
    assert_eq!(&LEAF[span.start..span.start + span.len], "Leaf");

    let retry = ready(load_blueprint_with_sources(&mut provider, &uri, &mut sources).unwrap());
    assert!(std::ptr::eq(
        retry.source_snapshot(leaf.file_id).unwrap(),
        snapshot
    ));
}

#[test]
fn pending_siblings_are_polled_and_do_not_reorder_the_ready_graph() {
    let mut provider = Provider {
        pending: Some("early.fret"),
        ..Provider::default()
    };
    provider.insert(
        "root.fret",
        r#"@fret(1)
import "./early.fret" as first
import "./early.fret" as second
import { Late } from "./late.fret"
export component Main() { first::Early(); second::Early(); Late() }
"#,
    );
    let early = provider.insert("early.fret", "@fret(1)\nexport component Early() { row }\n");
    let late = provider.insert("late.fret", "@fret(1)\nexport component Late() { row }\n");
    let root = AssetUri::new("root.fret").unwrap();
    let LoadOutcome::Pending { uris, dependencies } = load_blueprint(&mut provider, &root).unwrap()
    else {
        panic!("expected pending source");
    };
    assert_eq!(uris, [AssetUri::new("early.fret").unwrap()]);
    assert_eq!(provider.fetched, ["root.fret", "early.fret", "late.fret"]);
    assert_eq!(dependencies[1].uri.as_str(), "late.fret");
    assert_eq!(dependencies[1].rev, late);

    provider.pending = None;
    let blueprint = ready(load_blueprint(&mut provider, &root).unwrap());
    assert_eq!(blueprint.dependencies.len(), 3);
    for (dep, name, rev) in [
        (&blueprint.dependencies[1], "early.fret", early),
        (&blueprint.dependencies[2], "late.fret", late),
    ] {
        assert_eq!(dep.uri.as_str(), name);
        assert_eq!(dep.rev, rev);
    }
}

#[test]
fn canonical_cycle_survives_alias_and_reexport_boundaries() {
    let mut provider = Provider::default();
    provider.insert(
        "root.fret",
        "@fret(1)\nimport \"./sub/library.fret\" as kit\n",
    );
    provider.insert(
        "sub/library.fret",
        "@fret(1)\nexport import \".././root.fret\" as other\n",
    );
    let error = load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap_err();
    assert!(
        error.message.starts_with("E602:") && error.message.contains("root.fret"),
        "{error}"
    );
    assert_eq!(
        error.diagnostics[0].uri.as_deref(),
        Some("sub/library.fret")
    );
    assert_eq!(provider.fetched, ["root.fret", "sub/library.fret"]);
}

#[test]
fn traversal_stops_before_fetch_at_package_and_scheme_boundaries() {
    let mut roots = PackageRoots::new();
    roots.insert("@org/kit").unwrap();
    assert!(matches!(
        roots.insert("@org"),
        Err(PackageRootError::Invalid { .. })
    ));
    let mut provider = Provider {
        catalog: MemoryAssetProvider::new(roots),
        ..Provider::default()
    };
    let source = "@fret(1)\nimport \"../outside.fret\"\n";
    for uri in ["@org/kit/page.fret", "asset://kit/page.fret"] {
        provider.insert(uri, source);
        provider.fetched.clear();
        let error = load_blueprint(&mut provider, &AssetUri::new(uri).unwrap()).unwrap_err();
        assert_eq!(provider.fetched, [uri], "{error}");
        assert!(error.message.starts_with("E604:"), "{error}");
        assert_eq!(error.diagnostics[0].uri.as_deref(), Some(uri));
    }
}

#[test]
fn imported_themes_share_a_dependency_and_keep_distinct_scopes() {
    let mut provider = Provider::default();
    provider.insert(
        "root.fret",
        r#"@fret(1)
import { Palette, dark, light } from "./palette.fret"
import "././palette.fret" as app
export component Main() {
    col {
        row &base(bg: $app::Palette.paint)
        row &night(bg: $Palette.paint) @theme(apply: dark)
        row &day(bg: $Palette.paint) @theme(apply: light)
    }
}
"#,
    );
    provider.insert(
        "palette.fret",
        r#"@fret(1)
import { accent } from "./colors.fret"
export tokens Palette { paint: Color = #ffffff }
export theme dark for Palette { paint = accent }
export theme light for Palette { paint = #ff0000 }
"#,
    );
    provider.insert(
        "colors.fret",
        "@fret(1)\nexport const accent: Color = #000000\n",
    );
    let blueprint =
        ready(load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap());
    assert_eq!(
        provider.fetched,
        ["root.fret", "palette.fret", "colors.fret"]
    );
    assert_eq!(blueprint.dependencies.len(), 3);
    assert_eq!(blueprint.declarations("tokens").count(), 1);
    let mut tree = fret_core::UiTree::new();
    let mut store = fret_data::DataStore::new();
    let mounted =
        fret_data::patch::mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    for (node, color) in [
        ("base", fret_render::Color::WHITE),
        ("night", fret_render::Color::BLACK),
        ("day", fret_render::Color::from_srgb8(255, 0, 0, 255)),
    ] {
        assert_eq!(
            tree.style(mounted.named_node(node).unwrap())
                .unwrap()
                .background,
            color
        );
    }
}

#[test]
fn ambiguous_imports_report_the_conflicting_binding() {
    let mut provider = Provider::default();
    provider.insert("root.fret", "@fret(1)\nimport { Card } from \"./left.fret\"\n// 雪\nimport { Card } from \"./right.fret\"\n");
    provider.insert("left.fret", "@fret(1)\nexport component Card() { row }\n");
    provider.insert("right.fret", "@fret(1)\nexport component Card() { col }\n");
    let error = load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap_err();
    assert_eq!(error.message, "E207: duplicate module binding `Card`");
    assert_eq!(error.diagnostics[0].uri.as_deref(), Some("root.fret"));
    assert_eq!(error.diagnostics[0].line, 4);
    assert!(error.diagnostics[0].snippet.contains("./right.fret"));
    assert_eq!(provider.fetched, ["root.fret", "left.fret", "right.fret"]);
}

#[test]
fn private_symbols_in_other_files_do_not_collide_with_exports() {
    let mut provider = Provider::default();
    provider.insert(
        "root.fret",
        r#"@fret(1)
import "./left.fret"
import { Card } from "./right.fret"
export component Main() { Card() }
"#,
    );
    provider.insert(
        "left.fret",
        r#"@fret(1)
tokens Palette { paint: Color = #ffffff }
component Card() { row(bg: $Palette.paint) }
"#,
    );
    provider.insert(
        "right.fret",
        r#"@fret(1)
tokens Palette { paint: Color = #000000 }
export component Card() { row(bg: $Palette.paint) }
"#,
    );
    let blueprint =
        ready(load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap());
    let cards: Vec<_> = blueprint
        .declarations("component")
        .filter(|component| component.arg(0).unwrap().as_str() == Some("Card"))
        .map(|item| item.exported)
        .collect();
    assert_eq!(cards, [false, true]);
    assert_eq!(blueprint.declarations("tokens").count(), 2);
    let mut tree = fret_core::UiTree::new();
    let mut store = fret_data::DataStore::new();
    let mounted =
        fret_data::patch::mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    assert_eq!(
        tree.style(tree.children(mounted.root())[0])
            .unwrap()
            .background,
        fret_render::Color::BLACK
    );
}

#[test]
fn a_component_cannot_claim_a_registered_tag_name() {
    let mut provider = Provider::default();
    provider.insert(
        "root.fret",
        "@fret(1)\nimport { Meter } from \"./lib.fret\"\nexport component Main() { Meter() }\n",
    );
    provider.insert("lib.fret", "@fret(1)\nexport component Meter() { row }\n");
    let tags = [CustomTagSpec::new("Meter", &[])];
    let error = AssetLoader::new(&mut provider, &mut SourceStore::default())
        .with_custom_tags(&tags)
        .load(&AssetUri::new("root.fret").unwrap())
        .unwrap_err();
    assert!(error.message.contains("collides with a registered tag"));
    assert_eq!(error.diagnostics[0].uri.as_deref(), Some("lib.fret"));
}

#[test]
fn loader_rejects_missing_and_unsupported_revisions() {
    let mut provider = Provider::default();
    provider.insert("root.fret", "@fret(1)\nimport \"./imported.fret\"\n");
    let uri = AssetUri::new("root.fret").unwrap();
    for source in [
        "export component Sub() { row }",
        "@fret(2)\nexport component Sub() { row }\n",
    ] {
        let revision = provider.insert("imported.fret", source);
        let error = load_blueprint(&mut provider, &uri).unwrap_err();
        assert_eq!(error.diagnostics[0].uri.as_deref(), Some("imported.fret"));
        assert_eq!(error.diagnostics[0].source().revision(), Some(revision));
        assert_eq!(error.diagnostics[0].source().bytes(), source.as_bytes());
    }
}

#[test]
fn denied_import_never_reaches_the_provider() {
    let mut provider = Provider::default();
    provider.insert("root.fret", "@fret(1)\nimport { Palette } from \"./palette.fret\"\nexport component Main() { row(bg: $Palette.paint) }\n");
    let mut policy = SandboxPolicy::default();
    policy.allow_asset("root.fret");
    let error =
        load_blueprint_with_policy(&mut provider, &AssetUri::new("root.fret").unwrap(), &policy)
            .unwrap_err();
    assert!(error.message.contains("palette.fret"));
    assert_eq!(provider.fetched, ["root.fret"]);
}

#[test]
fn parse_budget_applies_to_each_imported_physical_document() {
    let mut provider = Provider::default();
    provider.insert("root.fret", "@fret(1)\nimport \"./lib.fret\"\n");
    provider.insert(
        "lib.fret",
        "@fret(1)\n// Oversized even without a declaration beneath this comment.\n",
    );
    let mut sources = SourceStore::default();
    let error = AssetLoader::new(&mut provider, &mut sources)
        .with_parse_limits(ParseLimits {
            max_bytes: 32,
            ..ParseLimits::default()
        })
        .load(&AssetUri::new("root.fret").unwrap())
        .unwrap_err();
    assert!(error.message.contains("source byte limit exceeded"));
    assert_eq!(error.diagnostics[0].uri.as_deref(), Some("lib.fret"));
    assert_eq!(error.span.file_id, 1);
}

#[cfg(feature = "hot-reload")]
mod reload_config {
    use super::*;
    use fret_compiler::{CompileOptions, MemoryPackageFs};
    use fret_core::{NodeId, NodeKind, NodeStyle, UiTree};
    use fret_data::{
        BlueprintError, DataStore, MountProfile,
        asset::AssetLoaderConfig,
        expr::{CatalogSignature, LocalizationProfile},
        hot_reload::{LiveBlueprint, ReloadError, ReloadOutcome},
        patch::{MountedBlueprint, mount_blueprint},
        runtime::{BundleMountOptions, FretBundle},
    };

    const ENTRY: &str = "ui/main.fret";
    const PART: &str = "ui/part.fret";
    const MAIN: &str = "@fret(1)\nimport { Part } from \"./part.fret\"\nexport component Main() { text(\"entry\"); Part() }\n";
    const PART_SOURCE: &str = "@fret(1)\nexport component Part() { text(\"part\") }\n";

    fn reload_provider() -> Provider {
        let mut provider = Provider::default();
        provider.insert(ENTRY, MAIN);
        provider.insert(PART, PART_SOURCE);
        provider
    }

    struct ReloadMount {
        watcher: LiveBlueprint,
        tree: UiTree,
        surface: NodeId,
        store: DataStore,
        mounted: MountedBlueprint,
    }

    impl ReloadMount {
        fn new(blueprint: UiBlueprint) -> Self {
            let watcher = LiveBlueprint::new(AssetUri::new(ENTRY).unwrap(), &blueprint);
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
            let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
            tree.append_child(surface, mounted.root()).unwrap();
            Self {
                watcher,
                tree,
                surface,
                store,
                mounted,
            }
        }

        fn reload(&mut self, provider: &mut Provider) -> Result<ReloadOutcome, ReloadError> {
            self.watcher.reload(
                provider,
                &mut self.tree,
                self.surface,
                &mut self.store,
                &mut self.mounted,
            )
        }

        fn assert_rejected(&mut self, provider: &mut Provider, expected: &BlueprintError) {
            let previous = Arc::clone(self.mounted.module());
            let error = self.reload(provider).expect_err(&expected.to_string());
            let ReloadError::Blueprint(error) = error else {
                panic!("expected source diagnostic, got {error}");
            };
            assert_eq!(error.message, expected.message);
            assert_eq!(error.span, expected.span);
            assert_eq!(error.diagnostics, expected.diagnostics);
            assert_eq!(
                self.watcher.banner_diagnostic(),
                expected.diagnostics.first()
            );
            assert!(Arc::ptr_eq(self.mounted.module(), &previous));
        }

        fn texts(&self) -> Vec<&str> {
            self.tree
                .children(self.mounted.root())
                .iter()
                .map(|&id| self.tree.text_content(id).unwrap().as_str())
                .collect()
        }
    }

    fn save_source(provider: &mut Provider, uri: &str, source: &str) -> u64 {
        provider
            .catalog
            .insert(uri, AssetBytes::Shared(Arc::from(source.as_bytes())))
            .unwrap()
    }

    fn assert_parse_limit_diagnostics(
        live: &mut ReloadMount,
        provider: &mut Provider,
        load: impl Fn(&mut Provider) -> Result<LoadOutcome, BlueprintError>,
    ) {
        for (uri, source) in [(ENTRY, MAIN), (PART, PART_SOURCE)] {
            let revision = save_source(provider, uri, &format!("{source}// {}\n", "x".repeat(128)));
            let expected = load(provider).unwrap_err();
            assert!(expected.message.contains("source byte limit exceeded"));
            assert_eq!(expected.diagnostics[0].uri.as_deref(), Some(uri));
            assert_eq!(expected.diagnostics[0].source().revision(), Some(revision));
            live.assert_rejected(provider, &expected);
            assert_eq!(live.texts(), ["entry", "part"]);
            provider.insert(uri, source);
            assert_eq!(live.reload(provider).unwrap(), ReloadOutcome::Applied);
            assert!(live.watcher.banner_diagnostic().is_none());
        }
    }

    fn source_limits(max_bytes: u32) -> ParseLimits {
        ParseLimits {
            max_bytes,
            ..ParseLimits::default()
        }
    }

    #[test]
    fn reload_matches_loader_parse_limit_diagnostics_for_entry_and_import() {
        let root = AssetUri::new(ENTRY).unwrap();
        let mut provider = reload_provider();
        let load = |provider: &mut Provider| {
            AssetLoader::new(provider, &mut SourceStore::default())
                .with_parse_limits(source_limits(128))
                .load(&root)
        };
        let mut live = ReloadMount::new(ready(load(&mut provider).unwrap()));
        assert_parse_limit_diagnostics(&mut live, &mut provider, load);
    }

    fn profile(domain: &str) -> LocalizationProfile {
        LocalizationProfile {
            default_domain: Some(domain.into()),
            catalogs: Some(Arc::from([CatalogSignature {
                domain: Some(domain.into()),
                key: "label".into(),
                attr: None,
                has_base_message: true,
                arguments: Arc::default(),
            }])),
            strict: false,
        }
    }

    fn catalog_config() -> AssetLoaderConfig {
        AssetLoaderConfig::default()
            .with_module_localization(AssetUri::new(ENTRY).unwrap(), profile("entry-catalog"))
            .with_module_localization(AssetUri::new(PART).unwrap(), profile("part-catalog"))
            .with_strict_catalogs()
    }

    fn load_with_catalogs(provider: &mut Provider) -> Result<LoadOutcome, BlueprintError> {
        AssetLoader::new(provider, &mut SourceStore::default())
            .with_config(catalog_config())
            .load(&AssetUri::new(ENTRY).unwrap())
    }

    fn localized_package(entry: &str) -> FretBundle {
        let mut fs = MemoryPackageFs::new();
        fs.insert_text(
            "fret.toml",
            r#"
[package]
name = "localized"
version = "1.0.0"
role = "app"
entry = "src/main.fret"
[i18n]
canonical = "locales/en.ftl"
"#,
        );
        fs.insert_text(
            "locales/en.ftl",
            "entry = entry-catalog\npart = part-catalog\nextra = extra-catalog\n",
        );
        fs.insert_text("src/main.fret", entry);
        fs.insert_text(
            "src/part.fret",
            r#"@fret(1)
export component Part() { text(t("part")) }
"#,
        );
        fs.insert_text(
            "src/extra.fret",
            r#"@fret(1)
export component Extra() { text(t("extra")) }
"#,
        );
        FretBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap()
    }

    #[test]
    fn reload_matches_cold_localization_with_reordered_and_new_imports() {
        let initial = localized_package(
            r#"@fret(1)
import { Part } from "./part.fret"
export component Main() { text &entry(t("entry")); Part() }
"#,
        );
        let revised = localized_package(
            r#"@fret(1)
import { Extra as ExtraCaption } from "./extra.fret"
import "./part.fret" as captions
import "././part.fret" as second
export component Main() { text &entry(t("entry")); captions::Part(); ExtraCaption(); second::Part() }
"#,
        );
        let (mut tree, mut store) = (UiTree::new(), DataStore::new());
        let options = BundleMountOptions::default();
        let mut mount = initial
            .mount("Main", &mut tree, &mut store, options)
            .unwrap();
        let root = mount.root();
        let entry = mount.named_node("entry").unwrap();
        mount
            .reload(&revised, "Main", &mut tree, &mut store, options)
            .unwrap();
        assert_eq!(mount.root(), root);
        assert_eq!(mount.named_node("entry"), Some(entry));
        let texts = |tree: &UiTree, root| {
            tree.children(root)
                .iter()
                .map(|&node| tree.text_content(node).unwrap().as_str().to_owned())
                .collect::<Vec<_>>()
        };
        let (mut cold_tree, mut cold_store) = (UiTree::new(), DataStore::new());
        let cold = revised
            .mount("Main", &mut cold_tree, &mut cold_store, options)
            .unwrap();
        assert_eq!(texts(&tree, root), texts(&cold_tree, cold.root()));
        assert_eq!(
            texts(&tree, root),
            [
                "entry-catalog",
                "part-catalog",
                "extra-catalog",
                "part-catalog"
            ]
        );
    }

    #[test]
    fn reload_matches_catalog_diagnostics_for_entry_and_import() {
        let mut provider = reload_provider();
        let mut live = ReloadMount::new(ready(load_with_catalogs(&mut provider).unwrap()));
        for (uri, source, label) in [(ENTRY, MAIN, "\"entry\""), (PART, PART_SOURCE, "\"part\"")] {
            let revision = save_source(
                &mut provider,
                uri,
                &source.replace(label, r#"t("missing")"#),
            );
            let expected = load_with_catalogs(&mut provider).unwrap_err();
            assert!(
                expected
                    .message
                    .contains("E607: localization key `missing` is missing"),
                "{expected}"
            );
            assert_eq!(expected.diagnostics[0].uri.as_deref(), Some(uri));
            assert_eq!(expected.diagnostics[0].source().revision(), Some(revision));
            live.assert_rejected(&mut provider, &expected);
            provider.insert(uri, source);
        }
    }

    #[test]
    fn reload_keeps_catalog_checks_for_a_new_import() {
        let mut provider = reload_provider();
        let root = AssetUri::new(ENTRY).unwrap();
        let mut live = ReloadMount::new(ready(load_blueprint(&mut provider, &root).unwrap()));
        live.watcher = live.watcher.with_load_config(catalog_config());
        provider.insert(
            ENTRY,
            r#"@fret(1)
import { Extra } from "./uncatalogued.fret"
export component Main() { Extra() }
"#,
        );
        provider.insert(
            "ui/uncatalogued.fret",
            r#"@fret(1)
export component Extra() { text(t("label")) }
"#,
        );
        let expected = load_with_catalogs(&mut provider).unwrap_err();
        assert!(
            expected
                .message
                .contains("E607: localization key `label` is missing"),
            "{expected}"
        );
        assert_eq!(
            expected.diagnostics[0].uri.as_deref(),
            Some("ui/uncatalogued.fret")
        );
        live.assert_rejected(&mut provider, &expected);
        assert!(
            live.watcher
                .watches(&AssetUri::new("ui/uncatalogued.fret").unwrap())
        );
    }

    fn reload_policy() -> SandboxPolicy {
        let mut policy = SandboxPolicy::default();
        policy.allow_asset(ENTRY).allow_asset(PART);
        policy
    }

    #[test]
    fn reload_inherits_tightened_source_grants_even_with_explicit_loader_config() {
        let root = AssetUri::new(ENTRY).unwrap();
        let mut provider = reload_provider();
        let mut initial = reload_policy();
        initial.allow_asset("ui/initial_only.fret");
        let mut next = reload_policy();
        next.allow_asset("ui/next_only.fret");
        let policy = MountProfile::sandboxed(initial)
            .tightened(&MountProfile::sandboxed(next))
            .to_sandbox_policy();
        let blueprint = ready(load_blueprint_with_policy(&mut provider, &root, &policy).unwrap());
        let mut live = ReloadMount::new(blueprint);
        live.watcher = live.watcher.with_load_config(AssetLoaderConfig::default());

        for denied in ["initial_only.fret", "next_only.fret"] {
            let path = format!("ui/{denied}");
            provider.insert(&path, "@fret(1)\n");
            save_source(
                &mut provider,
                PART,
                &format!(
                    "@fret(1)\nimport \"./{denied}\"\nexport component Part() {{ text(\"part\") }}\n"
                ),
            );
            provider.fetched.clear();
            let expected = load_blueprint_with_policy(&mut provider, &root, &policy).unwrap_err();
            assert!(expected.message.contains(&path));
            assert_eq!(std::mem::take(&mut provider.fetched), [ENTRY, PART]);
            live.assert_rejected(&mut provider, &expected);
            assert_eq!(provider.fetched, [ENTRY, PART]);
            assert_eq!(live.texts(), ["entry", "part"]);
        }
    }

    #[test]
    fn reload_intersects_source_policy_and_loader_parse_limits() {
        let root = AssetUri::new(ENTRY).unwrap();
        for (policy_limit, config_limit) in [(128, 1024), (1024, 128), (128, 128)] {
            let mut provider = reload_provider();
            let policy = reload_policy().with_parse_limits(source_limits(policy_limit));
            let load = |provider: &mut Provider| {
                AssetLoader::new(provider, &mut SourceStore::default())
                    .with_policy(&policy)
                    .with_parse_limits(source_limits(config_limit))
                    .load(&root)
            };
            let mut live = ReloadMount::new(ready(load(&mut provider).unwrap()));
            assert_parse_limit_diagnostics(&mut live, &mut provider, load);
        }
    }

    #[test]
    fn reload_keeps_the_active_mount_until_the_pending_import_is_ready() {
        let root = AssetUri::new(ENTRY).unwrap();
        let mut provider = reload_provider();
        let mut live = ReloadMount::new(ready(load_blueprint(&mut provider, &root).unwrap()));
        let mount = live.mounted.root();
        let first = live.tree.children(mount)[0];
        provider.insert(
            ENTRY,
            r#"@fret(1)
import { Extra } from "./extra.fret"
export component Main() { text("entry"); Extra() }
"#,
        );
        provider.insert(
            "ui/extra.fret",
            "@fret(1)\nexport component Extra() { text(\"extra\") }\n",
        );
        provider.pending = Some("ui/extra.fret");
        assert_eq!(live.reload(&mut provider).unwrap(), ReloadOutcome::Pending);
        assert_eq!(live.texts(), ["entry", "part"]);
        for watched in [PART, "ui/extra.fret"] {
            assert!(live.watcher.watches(&AssetUri::new(watched).unwrap()));
        }
        provider.pending = None;
        assert_eq!(live.reload(&mut provider).unwrap(), ReloadOutcome::Applied);
        assert_eq!(live.mounted.root(), mount);
        assert_eq!(live.tree.children(mount)[0], first);
        assert_eq!(live.texts(), ["entry", "extra"]);
        assert!(!live.watcher.watches(&AssetUri::new(PART).unwrap()));
    }
}
