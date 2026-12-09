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
import "barrel.fret" as kit
template Main { kit::Card; kit::detail::Card; }
"#,
    );
    provider.insert(
        "barrel.fret",
        r#"@fret(1)
export import "card.fret"
export import "card.fret" as detail
"#,
    );
    provider.insert(
        "card.fret",
        r#"@fret(1)
@tokens { message: "from card" }
export template Card { text($(message)); }
"#,
    );
    let blueprint =
        ready(load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap());
    let mut tree = fret_core::UiTree::new();
    let mut store = fret_data::DataStore::new();
    let mounted =
        fret_data::patch::mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let [first, second] = tree.children(mounted.root()) else {
        panic!("expected both re-exported instances");
    };
    for node in [*first, *second] {
        assert_eq!(
            tree.kind(node),
            Some(&fret_core::NodeKind::Text("from card".into()))
        );
    }
}

#[test]
fn unaliased_imports_keep_private_state_and_computed_paths_separate() {
    let mut provider = Provider::default();
    provider.insert(
        "root.fret",
        "@fret(1)\nimport \"first.fret\"\nimport \"second.fret\"\ntemplate Main { First; Second; }",
    );
    provider.insert(
        "first.fret",
        r#"@fret(1)
state count: Int = 0
computed label: String = f"{count}"
export template First { button { key: "first"; value: label; on click => set count = count + 1; } }
"#,
    );
    provider.insert(
        "second.fret",
        r#"@fret(1)
state count: Int = 0
computed label: String = f"{count}"
export template Second { button { key: "second"; value: label; on click => set count = count + 2; } }
"#,
    );
    let uri = AssetUri::new("root.fret").unwrap();
    let blueprint = ready(load_blueprint(&mut provider, &uri).unwrap());
    let mut tree = fret_core::UiTree::new();
    let mut store = fret_data::DataStore::new();
    let mut mounted =
        fret_data::patch::mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let first = tree.find_by_key(mounted.root(), "first").unwrap();
    let second = tree.find_by_key(mounted.root(), "second").unwrap();
    for (clicked, expected) in [(first, ["1", "0"]), (second, ["1", "2"])] {
        assert!(tree.trigger(
            clicked,
            &fret_core::EventKind::Click,
            fret_core::ChangeSource::Programmatic
        ));
        assert!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        mounted.flush(&mut tree, &mut store).unwrap();
        for (node, label) in [first, second].into_iter().zip(expected) {
            assert_eq!(
                mounted.active_prop(&store, node, "value"),
                Some(label.into())
            );
        }
    }
}

#[test]
fn imported_endpoint_does_not_grant_visibility_to_other_selector_arms() {
    let mut provider = Provider::default();
    provider.insert(
        "root.fret",
        r#"@fret(1)
import "leaf.fret" as ui
style (ui::Leaf::part(title), box.leaf) { opacity: 0.25; }
style (ui::Leaf::part(title)) { opacity: 0.5; }
template Main { ui::Leaf; }
"#,
    );
    provider.insert(
        "leaf.fret",
        r#"@fret(1)
export template Leaf {
    box @part(private) export @part(title) { key: "title"; class: "leaf"; }
}
"#,
    );
    let blueprint =
        ready(load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap());
    let mut tree = fret_core::UiTree::new();
    let mut store = fret_data::DataStore::new();
    let mounted =
        fret_data::patch::mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let endpoint = tree.find_by_key(mounted.root(), "title").unwrap();
    assert_eq!(
        mounted.active_prop(&store, endpoint, "opacity"),
        Some(0.5.into())
    );
}

#[test]
fn diamond_deduplicates_physical_bytes_and_preserves_distinct_projections() {
    let mut provider = Provider::default();
    let root_source = "@fret(1)\n// 雪\nimport \"./left.fret\"\nimport \"right.fret\"\nimport \"leaf.fret\" as ui\nimport \"./leaf.fret\" as ui\n";
    provider.insert("root.fret", root_source);
    provider.insert("left.fret", "@fret(1)\nimport \"leaf.fret\"\n");
    provider.insert("right.fret", "@fret(1)\nimport \"./leaf.fret\"\n");
    let leaf = "@fret(1)\nexport style (.leaf) { width: 12px; }\n";
    let rev = provider.insert("leaf.fret", leaf);
    let mut sources = SourceStore::default();
    let uri = AssetUri::new("root.fret").unwrap();
    let blueprint = ready(load_blueprint_with_sources(&mut provider, &uri, &mut sources).unwrap());

    assert_eq!(
        provider.fetched,
        ["root.fret", "left.fret", "leaf.fret", "right.fret"]
    );
    let deps = &blueprint.dependencies;
    assert_eq!(deps.len(), 5);
    assert_eq!(deps[2].rev, rev);
    assert_eq!(deps[4].rev, rev);
    assert_eq!(deps[4].namespace, "ui");
    assert!(Arc::ptr_eq(
        &blueprint.source_snapshots[2],
        &blueprint.source_snapshots[4]
    ));
    let edges = &deps[0].projection.imports;
    assert_eq!(
        edges.iter().map(|edge| edge.target).collect::<Vec<_>>(),
        [1, 3, 4, 4]
    );
    assert_eq!(
        edges[0].directive.start,
        root_source.find("import").unwrap()
    );
    assert_eq!(edges[2].alias.as_deref(), Some("ui"));
    assert_eq!(deps[1].projection.imports[0].target, 2);
    assert_eq!(deps[3].projection.imports[0].target, 2);
    let rules: Vec<_> = blueprint.declarations("style").collect();
    assert_eq!(
        rules
            .iter()
            .map(|rule| rule.span.file_id)
            .collect::<Vec<_>>(),
        [2, 4]
    );
    assert!(rules.iter().all(|rule| rule.exported));
    assert_eq!(
        rules[0].children[0].span.start,
        rules[1].children[0].span.start
    );
    assert_eq!(rules[1].children[0].span.file_id, 4);

    let retry = ready(load_blueprint_with_sources(&mut provider, &uri, &mut sources).unwrap());
    assert!(Arc::ptr_eq(
        &retry.source_snapshots[2],
        &blueprint.source_snapshots[2]
    ));
}

#[test]
fn pending_siblings_are_polled_and_do_not_reorder_the_ready_graph() {
    let mut provider = Provider {
        pending: Some("early.fret"),
        ..Provider::default()
    };
    provider.insert("root.fret", "@fret(1)\nimport \"early.fret\" as first\nimport \"early.fret\" as second\nimport \"late.fret\"\n");
    provider.insert("early.fret", "@fret(1)\nexport template Early {}\n");
    provider.insert("late.fret", "@fret(1)\nexport template Late {}\n");
    let root = AssetUri::new("root.fret").unwrap();
    let LoadOutcome::Pending { uris, dependencies } = load_blueprint(&mut provider, &root).unwrap()
    else {
        panic!("expected pending source");
    };
    assert_eq!(uris, [AssetUri::new("early.fret").unwrap()]);
    assert_eq!(provider.fetched, ["root.fret", "early.fret", "late.fret"]);
    assert_eq!(dependencies[1].uri.as_str(), "late.fret");
    assert_eq!(dependencies[0].projection.imports[0].target, 1);

    provider.pending = None;
    let blueprint = ready(load_blueprint(&mut provider, &root).unwrap());
    assert_eq!(blueprint.dependencies[1].namespace, "first");
    assert_eq!(blueprint.dependencies[2].namespace, "second");
    assert_eq!(blueprint.dependencies[3].uri.as_str(), "late.fret");
}

#[test]
fn canonical_cycle_survives_alias_and_theme_boundaries() {
    let mut provider = Provider::default();
    provider.insert(
        "root.fret",
        "@fret(1)\ntheme night { import \"sub/library.fret\" as kit; }\n",
    );
    provider.insert(
        "sub/library.fret",
        "@fret(1)\ntheme dark { import \".././root.fret\" as other; }\n",
    );
    let error = load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap_err();
    assert_eq!(
        error.message,
        "import cycle: root.fret -> sub/library.fret -> root.fret"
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
        assert!(error.message.contains("stays within its root"));
        assert_eq!(error.diagnostics[0].uri.as_deref(), Some(uri));
        assert_eq!(provider.fetched, [uri]);
    }
}

#[test]
fn themes_keep_distinct_activations_and_declaration_namespaces() {
    let mut provider = Provider::default();
    provider.insert("root.fret", "@fret(1)\nimport \"palette.fret\" as app\ntheme dark { import \"palette.fret\" as app; import \"./palette.fret\" as app; }\ntheme light { import \"palette.fret\" as app; }\n");
    provider.insert("palette.fret", "@fret(1)\nimport \"colors.fret\"\nexport template Palette {}\n@tokens { paint: #ffffff; }\nexport style (.paint) { color: $(paint); }\n");
    provider.insert("colors.fret", "@fret(1)\n@tokens { accent: #000000; }\n");
    let blueprint =
        ready(load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap());
    assert_eq!(
        provider.fetched,
        ["root.fret", "palette.fret", "colors.fret"]
    );
    assert_eq!(blueprint.declarations("template").count(), 1);
    assert_eq!(blueprint.declarations("style").count(), 1);
    let dependencies = &blueprint.dependencies;
    assert_eq!(dependencies.len(), 7);
    let root_edges = &dependencies[0].projection.imports;
    assert_eq!(
        root_edges
            .iter()
            .map(|edge| edge.target)
            .collect::<Vec<_>>(),
        [1, 3, 3, 5]
    );
    for (theme, palette_id) in blueprint.declarations("theme").zip([3, 5]) {
        let palette = &dependencies[palette_id];
        let projection = &palette.projection;
        assert_eq!(projection.activation, Some(theme.span));
        assert_eq!(palette.namespace, "app");
        assert_eq!(projection.imports[0].target as usize, palette_id + 1);
        assert_eq!(
            dependencies[palette_id + 1].projection.activation,
            Some(theme.span)
        );
        let mut rules = theme.children.iter().filter(|child| child.tag == "style");
        let rule = rules.next().unwrap();
        assert_eq!(rule.span.file_id as usize, palette_id);
        assert!(rule.exported);
        assert!(rules.next().is_none());
        assert!(theme.children.iter().any(|child| child.tag == "tokens"));
        assert!(!theme.children.iter().any(|child| child.tag == "template"));
    }
}

#[test]
fn ambiguous_exports_report_both_physical_declarations() {
    let mut provider = Provider::default();
    provider.insert(
        "root.fret",
        "@fret(1)\nimport \"left.fret\" as ui\nimport \"right.fret\" as ui\n",
    );
    provider.insert("left.fret", "@fret(1)\nexport template Card {}\n");
    provider.insert("right.fret", "@fret(1)\n// 雪\nexport template Card {}\n");
    let error = load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap_err();
    assert_eq!(error.message, "ambiguous imported template `ui::Card`");
    assert_eq!(error.diagnostics[0].uri.as_deref(), Some("right.fret"));
    assert_eq!(error.diagnostics[0].line, 3);
    assert_eq!(error.diagnostics[1].uri.as_deref(), Some("left.fret"));
}

#[test]
fn private_symbols_in_other_files_do_not_collide_with_exports() {
    let mut provider = Provider::default();
    provider.insert(
        "root.fret",
        "@fret(1)\nimport \"left.fret\"\nimport \"right.fret\"\n",
    );
    provider.insert("left.fret", "@fret(1)\ntemplate Card {}\n@tokens { paint: #ffffff; }\nstyle (.private) { width: 12px; }\n");
    provider.insert("right.fret", "@fret(1)\nexport template Card {}\n@tokens { paint: #000000; }\nexport style (.public) { width: 12px; }\n");
    let blueprint =
        ready(load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap());
    let templates: Vec<_> = blueprint.declarations("template").collect();
    assert_eq!(templates.len(), 2);
    assert!(!templates[0].exported);
    assert!(templates[1].exported);
    assert_eq!(
        blueprint
            .declarations("style")
            .filter(|rule| rule.exported)
            .count(),
        1
    );
    assert_eq!(blueprint.declarations("tokens").count(), 2);
}

#[test]
fn a_template_cannot_claim_a_registered_tag_name() {
    let mut provider = Provider::default();
    provider.insert("root.fret", "@fret(1)\nimport \"lib.fret\" as library\n");
    provider.insert("lib.fret", "@fret(1)\nexport template Meter {}\n");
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
    provider.insert("root.fret", "@fret(1)\nimport \"imported.fret\"\n");
    let uri = AssetUri::new("root.fret").unwrap();
    for source in ["template Main { box; }", "@fret(2)\ntemplate Main {}\n"] {
        let revision = provider.insert("imported.fret", source);
        let error = load_blueprint(&mut provider, &uri).unwrap_err();
        assert_eq!(error.diagnostics[0].uri.as_deref(), Some("imported.fret"));
        assert_eq!(error.diagnostics[0].source().revision(), Some(revision));
        assert_eq!(error.diagnostics[0].source().bytes(), source.as_bytes());
    }
}

#[test]
fn denied_theme_import_never_reaches_the_provider() {
    let mut provider = Provider::default();
    provider.insert(
        "root.fret",
        "@fret(1)\ntheme dark { import \"palette.fret\"; }\n",
    );
    let mut policy = SandboxPolicy::default();
    policy.allow_asset("root.fret");
    let error =
        load_blueprint_with_policy(&mut provider, &AssetUri::new("root.fret").unwrap(), &policy)
            .unwrap_err();
    assert!(error.message.contains("palette.fret"));
    assert_eq!(error.diagnostics[0].uri.as_deref(), Some("root.fret"));
    assert_eq!(provider.fetched, ["root.fret"]);
}

#[test]
fn parse_budget_applies_to_each_imported_physical_document() {
    let mut provider = Provider::default();
    provider.insert("root.fret", "@fret(1)\nimport \"lib.fret\"\n");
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
    use fret_core::{NodeId, NodeKind, NodeStyle, UiTree, layout::Direction};
    use fret_data::{
        BlueprintDraft, BlueprintError, DataStore, MountId,
        asset::AssetLoaderConfig,
        expr::{CatalogSignature, LocalizationProfile},
        hot_reload::{LiveBlueprint, ReloadError, ReloadOutcome},
        i18n::{L10nRequest, Localizer},
        patch::{MountedBlueprint, mount_blueprint},
    };

    const ENTRY: &str = "ui/main.fret";
    const PART: &str = "ui/part.fret";
    const MAIN: &str =
        "@fret(1)\nimport \"./part.fret\" as part\ntemplate Main { text(\"entry\"); part::Part }\n";
    const PART_SOURCE: &str = "@fret(1)\nexport template Part { text(\"part\") }\n";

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
        fn new(blueprint: UiBlueprint, policy: Option<&SandboxPolicy>) -> Self {
            let watcher = LiveBlueprint::new(AssetUri::new(ENTRY).unwrap(), &blueprint);
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            store.set_localizer(Some(Box::new(DomainLocalizer)));
            let mounted = match policy {
                Some(policy) => BlueprintDraft::new(blueprint)
                    .mount(
                        &mut tree,
                        &mut store,
                        "Main",
                        Some(reload_namespace()),
                        policy,
                    )
                    .unwrap(),
                None => mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap(),
            };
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
                .map(|&id| match self.tree.kind(id).unwrap() {
                    NodeKind::Text(text) => text.as_str(),
                    kind => panic!("expected text, got {kind:?}"),
                })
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
            provider.insert(uri, source);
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
        let mut live = ReloadMount::new(ready(load(&mut provider).unwrap()), None);
        assert_parse_limit_diagnostics(&mut live, &mut provider, load);
    }

    struct DomainLocalizer;

    impl Localizer for DomainLocalizer {
        fn revision(&self) -> u64 {
            1
        }
        fn locale(&self) -> &str {
            "en"
        }
        fn direction(&self) -> Direction {
            Direction::Ltr
        }
        fn format(&self, request: &L10nRequest<'_>, out: &mut String) -> bool {
            let Some(domain) = request.domain else {
                return false;
            };
            out.push_str(domain);
            true
        }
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
            .with_module_localization(
                AssetUri::new("ui/extra.fret").unwrap(),
                profile("extra-catalog"),
            )
            .with_strict_catalogs()
    }

    fn load_with_catalogs(provider: &mut Provider) -> UiBlueprint {
        ready(
            AssetLoader::new(provider, &mut SourceStore::default())
                .with_config(catalog_config())
                .load(&AssetUri::new(ENTRY).unwrap())
                .unwrap(),
        )
    }

    #[test]
    fn reload_matches_cold_localization_with_reordered_and_new_imports() {
        let mut provider = reload_provider();
        let mut inherited = ReloadMount::new(load_with_catalogs(&mut provider), None);
        let root = AssetUri::new(ENTRY).unwrap();
        let mut explicit =
            ReloadMount::new(ready(load_blueprint(&mut provider, &root).unwrap()), None);
        explicit.watcher = explicit.watcher.with_load_config(catalog_config());
        provider.insert(
            ENTRY,
            r#"@fret(1)
import "extra.fret" as extra
import "./part.fret" as part
import "part.fret" as other
template Main { text(t("label")); part::Part; extra::Extra; other::Part }
"#,
        );
        provider.insert(
            PART,
            "@fret(1)\nexport template Part { text(t(\"label\")) }\n",
        );
        provider.insert(
            "ui/extra.fret",
            "@fret(1)\nexport template Extra { text(t(\"label\")) }\n",
        );
        let expected = ReloadMount::new(load_with_catalogs(&mut provider), None);
        for live in [&mut inherited, &mut explicit] {
            assert_eq!(live.reload(&mut provider).unwrap(), ReloadOutcome::Applied);
            assert_eq!(live.texts(), expected.texts());
            assert_eq!(
                live.texts(),
                [
                    "entry-catalog",
                    "part-catalog",
                    "extra-catalog",
                    "part-catalog"
                ]
            );
            assert_eq!(
                live.mounted.module().documents(),
                expected.mounted.module().documents()
            );
        }
    }

    #[test]
    fn reload_matches_catalog_diagnostics_for_entry_and_import() {
        let mut provider = reload_provider();
        let mut live = ReloadMount::new(load_with_catalogs(&mut provider), None);
        for (uri, source, label) in [(ENTRY, MAIN, "\"entry\""), (PART, PART_SOURCE, "\"part\"")] {
            for (expression, message) in [
                (
                    r#"t("missing", fallback: "offline")"#,
                    "unknown localization key or attribute",
                ),
                (
                    r#"t("label", domain: "unpinned", fallback: "offline")"#,
                    "unverified localization catalog",
                ),
            ] {
                save_source(&mut provider, uri, &source.replace(label, expression));
                let expected = load_with_catalogs(&mut provider).compile(&[]).unwrap_err();
                assert!(expected.message.contains(message));
                assert_eq!(expected.diagnostics[0].uri.as_deref(), Some(uri));
                live.assert_rejected(&mut provider, &expected);
            }
            provider.insert(uri, source);
        }
    }

    #[test]
    fn reload_keeps_strict_catalog_checks_for_an_import_without_a_profile() {
        let mut provider = reload_provider();
        let mut live = ReloadMount::new(load_with_catalogs(&mut provider), None);
        provider.insert(
            ENTRY,
            r#"@fret(1)
import "uncatalogued.fret" as extra
template Main { extra::Extra }
"#,
        );
        provider.insert(
            "ui/uncatalogued.fret",
            r#"@fret(1)
export template Extra { text(t("label", fallback: "offline")) }
"#,
        );
        let expected = load_with_catalogs(&mut provider).compile(&[]).unwrap_err();
        assert!(expected.message.contains("unverified localization catalog"));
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

    fn reload_namespace() -> MountId {
        MountId("mod.reload".into())
    }

    fn reload_policy() -> SandboxPolicy {
        let mut policy = SandboxPolicy::for_mount(reload_namespace());
        policy.allow_asset(ENTRY).allow_asset(PART);
        policy
    }

    #[test]
    fn reload_requires_initial_and_mount_grants_before_fetching_sources() {
        let root = AssetUri::new(ENTRY).unwrap();
        let mut provider = reload_provider();
        let mut shared = reload_policy();
        shared
            .allow_asset("ui/initial-only.fret")
            .allow_asset("ui/mount-only.fret");
        let mut initial = shared.clone();
        initial.allow_asset("ui/initial_only.fret");
        let mut mount_policy = shared.clone();
        mount_policy.allow_asset("ui/mount_only.fret");
        let blueprint = ready(load_blueprint_with_policy(&mut provider, &root, &initial).unwrap());
        let mut entry_denied = SandboxPolicy::for_mount(reload_namespace());
        entry_denied.allow_asset(PART);
        let expected = load_blueprint_with_policy(&mut provider, &root, &entry_denied).unwrap_err();
        assert!(expected.message.contains(ENTRY));
        let mut denied = ReloadMount::new(blueprint.clone(), Some(&entry_denied));
        provider.fetched.clear();
        denied.assert_rejected(&mut provider, &expected);
        assert!(provider.fetched.is_empty());

        let mut live = ReloadMount::new(blueprint, Some(&mount_policy));
        live.watcher = live.watcher.with_load_config(AssetLoaderConfig::default());

        // Each file is available to the provider and has an otherwise valid document.
        for (existing, missing) in [
            ("mount_only.fret", "mount-only.fret"),
            ("initial_only.fret", "initial-only.fret"),
        ] {
            provider.insert(&format!("ui/{existing}"), "@fret(1)\n");
            for import in [existing, missing] {
                save_source(
                    &mut provider,
                    PART,
                    &format!(
                        "@fret(1)\nimport \"{import}\"\nexport template Part {{ text(\"part\") }}\n"
                    ),
                );
                provider.fetched.clear();
                let expected =
                    load_blueprint_with_policy(&mut provider, &root, &shared).unwrap_err();
                assert!(expected.message.contains(import));
                assert_eq!(expected.diagnostics[0].uri.as_deref(), Some(PART));
                assert!(expected.diagnostics[0].suggestion.is_none());
                let cold_fetches = std::mem::take(&mut provider.fetched);
                live.assert_rejected(&mut provider, &expected);
                assert_eq!(provider.fetched, cold_fetches);
                assert!(!provider.fetched.iter().any(|uri| uri.ends_with(existing)));
            }
        }
    }

    #[test]
    fn reload_intersects_initial_and_mount_parse_limits() {
        let root = AssetUri::new(ENTRY).unwrap();
        let policy = |max_bytes| reload_policy().with_parse_limits(source_limits(max_bytes));
        for (initial_limit, mount_limit) in [(128, Some(1024)), (1024, Some(128)), (128, None)] {
            let mut provider = reload_provider();
            let blueprint = ready(
                load_blueprint_with_policy(&mut provider, &root, &policy(initial_limit)).unwrap(),
            );
            let mut live = ReloadMount::new(blueprint, mount_limit.map(policy).as_ref());
            assert_parse_limit_diagnostics(&mut live, &mut provider, |provider| {
                load_blueprint_with_policy(provider, &root, &policy(128))
            });
        }
    }
}
