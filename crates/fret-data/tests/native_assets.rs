use std::sync::Arc;

use fret_data::asset::{
    AssetBytes, AssetLoader, AssetProvider, AssetStatus, AssetUri, LoadOutcome,
    MemoryAssetProvider, PackageRootError, PackageRoots, load_native_blueprint,
    load_native_blueprint_with_policy, load_native_blueprint_with_sources,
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
        panic!("expected ready Native blueprint: {outcome:?}");
    };
    assert!(blueprint.native);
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
        ready(load_native_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap());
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
    let blueprint = ready(load_native_blueprint(&mut provider, &uri).unwrap());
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
        assert!(store.drain_actions(&mut tree).is_empty());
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
        ready(load_native_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap());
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
    let blueprint =
        ready(load_native_blueprint_with_sources(&mut provider, &uri, &mut sources).unwrap());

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
    let edges = &deps[0].native.as_ref().unwrap().imports;
    assert_eq!(
        edges.iter().map(|edge| edge.target).collect::<Vec<_>>(),
        [1, 3, 4, 4]
    );
    assert_eq!(
        edges[0].directive.start,
        root_source.find("import").unwrap()
    );
    assert_eq!(edges[2].alias.as_deref(), Some("ui"));
    assert_eq!(deps[1].native.as_ref().unwrap().imports[0].target, 2);
    assert_eq!(deps[3].native.as_ref().unwrap().imports[0].target, 2);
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

    let retry =
        ready(load_native_blueprint_with_sources(&mut provider, &uri, &mut sources).unwrap());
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
    let LoadOutcome::Pending { uris, dependencies } =
        load_native_blueprint(&mut provider, &root).unwrap()
    else {
        panic!("expected pending source");
    };
    assert_eq!(uris, [AssetUri::new("early.fret").unwrap()]);
    assert_eq!(provider.fetched, ["root.fret", "early.fret", "late.fret"]);
    assert_eq!(dependencies[1].uri.as_str(), "late.fret");
    assert_eq!(
        dependencies[0].native.as_ref().unwrap().imports[0].target,
        1
    );

    provider.pending = None;
    let blueprint = ready(load_native_blueprint(&mut provider, &root).unwrap());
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
    let error =
        load_native_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap_err();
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
        Err(PackageRootError::Overlap { .. })
    ));
    let mut provider = Provider {
        catalog: MemoryAssetProvider::new(roots),
        ..Provider::default()
    };
    let source = "@fret(1)\nimport \"../outside.fret\"\n";
    for uri in ["@org/kit/page.fret", "asset://kit/page.fret"] {
        provider.insert(uri, source);
        provider.fetched.clear();
        let error = load_native_blueprint(&mut provider, &AssetUri::new(uri).unwrap()).unwrap_err();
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
        ready(load_native_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap());
    assert_eq!(
        provider.fetched,
        ["root.fret", "palette.fret", "colors.fret"]
    );
    assert_eq!(blueprint.declarations("template").count(), 1);
    assert_eq!(blueprint.declarations("style").count(), 1);
    let dependencies = &blueprint.dependencies;
    assert_eq!(dependencies.len(), 7);
    let root_edges = &dependencies[0].native.as_ref().unwrap().imports;
    assert_eq!(
        root_edges
            .iter()
            .map(|edge| edge.target)
            .collect::<Vec<_>>(),
        [1, 3, 3, 5]
    );
    for (theme, palette_id) in blueprint.declarations("theme").zip([3, 5]) {
        let palette = &dependencies[palette_id];
        let projection = palette.native.as_ref().unwrap();
        assert_eq!(projection.activation, Some(theme.span));
        assert_eq!(palette.namespace, "app");
        assert_eq!(projection.imports[0].target as usize, palette_id + 1);
        assert_eq!(
            dependencies[palette_id + 1]
                .native
                .as_ref()
                .unwrap()
                .activation,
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
    let error =
        load_native_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap_err();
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
        ready(load_native_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap());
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
        .load_native(&AssetUri::new("root.fret").unwrap())
        .unwrap_err();
    assert!(error.message.contains("collides with a registered tag"));
    assert_eq!(error.diagnostics[0].uri.as_deref(), Some("lib.fret"));
}

#[test]
fn native_loader_rejects_legacy_documents_and_unknown_versions() {
    let mut provider = Provider::default();
    provider.insert("root.fret", "@fret(1)\nimport \"imported.fret\"\n");
    let uri = AssetUri::new("root.fret").unwrap();
    for source in ["template Main { box; }", "@fret(2)\ntemplate Main {}\n"] {
        let revision = provider.insert("imported.fret", source);
        let error = load_native_blueprint(&mut provider, &uri).unwrap_err();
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
    let error = load_native_blueprint_with_policy(
        &mut provider,
        &AssetUri::new("root.fret").unwrap(),
        &policy,
    )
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
        .load_native(&AssetUri::new("root.fret").unwrap())
        .unwrap_err();
    assert!(error.message.contains("source byte limit exceeded"));
    assert_eq!(error.diagnostics[0].uri.as_deref(), Some("lib.fret"));
    assert_eq!(error.span.file_id, 1);
}
