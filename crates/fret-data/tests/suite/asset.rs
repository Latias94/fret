use fret_core::{NodeKind, UiTree, layout::Length};
use fret_data::asset::{
    AssetBytes, AssetProvider, AssetRef, AssetStatus, AssetUri, LoadOutcome, load_blueprint,
    load_blueprint_with_sources,
};
use fret_data::patch::{mount_blueprint, patch_blueprint};
use fret_data::{
    BlueprintDraft, DataStore, MountId, PatchOp, PathOrigin, PropExpr, SandboxPolicy, SourceStore,
    UiBlueprint, UiValue,
};
use fret_render::Color;
use std::{fmt::Write, sync::Arc};

struct Provider<'source> {
    sources: Vec<(&'source str, Option<&'source str>)>,
    fetched: Vec<String>,
}

impl<'source> Provider<'source> {
    fn new(sources: impl Into<Vec<(&'source str, Option<&'source str>)>>) -> Self {
        Self {
            sources: sources.into(),
            fetched: Vec::new(),
        }
    }

    fn from_sources(sources: &'source [(String, String)]) -> Self {
        Self::new(
            sources
                .iter()
                .map(|(uri, source)| (uri.as_str(), Some(source.as_str())))
                .collect::<Vec<_>>(),
        )
    }
}

impl AssetProvider for Provider<'_> {
    fn fetch(&mut self, uri: &str) -> AssetStatus {
        self.fetched.push(uri.into());
        let Some((index, (_, source))) = self
            .sources
            .iter()
            .enumerate()
            .find(|(_, (name, _))| *name == uri)
        else {
            return AssetStatus::NotFound;
        };
        match source {
            Some(source) => AssetStatus::Ready {
                bytes: AssetBytes::Shared(Arc::from(source.as_bytes())),
                rev: index as u64 + 1,
            },
            None => AssetStatus::Pending,
        }
    }

    fn revision(&self, _: &str) -> Option<u64> {
        None
    }
}

fn ready(provider: &mut Provider<'_>, uri: &AssetUri) -> UiBlueprint {
    let outcome = load_blueprint(provider, uri).unwrap();
    let LoadOutcome::Ready(blueprint) = outcome else {
        panic!("expected {uri} to be ready: {outcome:?}");
    };
    blueprint
}

#[test]
fn nested_import_layers_follow_explicit_order_and_reload_in_place() {
    let root_source = r#"
        @fret(1)

        import "bridge.fret" as kit
        template Main {
            box {
                class: "target"
            }
        }
    "#;
    let mut provider = Provider::new([
        ("root.fret", Some(root_source)),
        (
            "bridge.fret",
            Some(
                r#"
            @fret(1)

            export import "leaf.fret"
            layer base {
                export style (.target.target) {
                    width: 12px
                }
            }
            layer overrides {
                export style (box) {
                    min-width: 14px
                }
            }
        "#,
            ),
        ),
        (
            "leaf.fret",
            Some(
                r#"
            @fret(1)

            layer overrides {
                export style (box) {
                    width: 24px
                    min-width: 10px
                }
                style (.target) {
                    height: 99px
                }
            }
        "#,
            ),
        ),
    ]);
    let root = AssetUri::new("root.fret").unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        ready(&mut provider, &root),
        "Main",
        None,
    )
    .unwrap();
    let id = tree.children(mount.root())[0];
    let style = tree.style(id).unwrap();
    assert_eq!(style.width, Length::Px(24.0));
    assert_eq!(style.min_width, Length::Px(14.0));
    assert_eq!(style.height, Length::Auto);

    let reordered = provider.sources[1]
        .1
        .unwrap()
        .replace("layer base {", "layer overrides {");
    provider.sources[1].1 = Some(&reordered);
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        ready(&mut provider, &root),
    )
    .unwrap();
    assert_eq!(tree.children(mount.root()), [id]);
    assert_eq!(tree.style(id).unwrap().width, Length::Px(12.0));
    assert_eq!(tree.style(id).unwrap().min_width, Length::Px(14.0));
}

#[test]
fn lexical_tokens_isolate_registry_density_but_share_fallback_and_environment() {
    let mut provider = Provider::new([
        (
            "root.fret",
            Some(
                r#"
            @fret(1)

            import "app.fret" as app
            import "studio.fret" as studio
            @tokens {
                width: 80
            }
            template Main {
                app::Field()
                studio::Field()
            }
        "#,
            ),
        ),
        (
            "app.fret",
            Some(
                r##"
            @fret(1)

            @tokens {
                density: 36
            }
            export template Field {
                box {
                    width: $(width)
                    height: $(density)
                    bg: $(env.color-scheme) == "dark" ? "#111111" : "#ffffff"
                }
            }
        "##,
            ),
        ),
        (
            "studio.fret",
            Some(
                r##"
            @fret(1)

            @tokens {
                density: 27
            }
            export template Field {
                box {
                    width: $(width)
                    height: $(density)
                    bg: $(env.color-scheme) == "dark" ? "#111111" : "#ffffff"
                }
            }
        "##,
            ),
        ),
    ]);
    let root = AssetUri::new("root.fret").unwrap();
    let source = ready(&mut provider, &root);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let scheme = store
        .surface_environment_path(tree.id(), mount.root(), "$env.color-scheme")
        .unwrap();
    let [app, studio]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    let check = |tree: &UiTree, background| {
        for (node, height) in [(app, 36.0), (studio, 27.0)] {
            let style = tree.style(node).unwrap();
            assert_eq!(style.height, Length::Px(height));
            assert_eq!(style.width, Length::Px(80.0));
            assert_eq!(style.background, background);
        }
    };
    check(&tree, Color::WHITE);
    assert!(store.set(scheme, "dark".into()));
    let stats = mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!((stats.bindings_evaluated, stats.bindings_patched), (2, 2));
    check(&tree, Color::from_srgb8(17, 17, 17, 255));
}

#[test]
fn polls_imports_tracks_revisions_and_detects_cycles() {
    let mut provider = Provider::new([
        (
            "ui/root.fret",
            Some(
                r#"@fret(1)
import "lib.fret" as lib"#,
            ),
        ),
        (
            "ui/lib.fret",
            Some(
                r#"@fret(1)
import "card.fret" as sub"#,
            ),
        ),
        ("ui/card.fret", None),
    ]);
    let root = AssetUri::new("ui/./root.fret").unwrap();
    assert!(matches!(
        load_blueprint(&mut provider, &root).unwrap(),
        LoadOutcome::Pending { uris, dependencies }
            if uris.len() == 1 && uris[0].as_str() == "ui/card.fret" && dependencies.len() == 2
    ));
    provider.sources[2].1 = Some(
        r#"@fret(1)
style (.card:hover) { color: $(accent); }
@tokens { accent: #abcdef; }
export template Card { box { class: "card"; } }
"#,
    );
    let ui = ready(&mut provider, &root);
    let revisions: Vec<_> = ui.dependencies.iter().map(|dep| dep.rev).collect();
    assert_eq!(revisions, [1, 2, 3]);
    let template = ui.declarations("template").next().unwrap();
    assert_eq!(template.arg(0).unwrap().as_str(), Some("Card"));
    assert_eq!(
        ui.canonical_name(template.span.file_id, "Card"),
        "lib::sub::Card"
    );
    assert_eq!(
        ui.declarations("tokens").next().unwrap().children[0].tag,
        "$accent"
    );
    let style = ui.declarations("style").next().unwrap();
    assert_eq!(style.arg(0).unwrap().as_str(), Some(".card:hover"));
    let import = ui
        .declarations("import")
        .find(|node| node.span.file_id == 0)
        .unwrap();
    assert!(
        matches!(&import.arg(0).unwrap().value, PropExpr::Asset(uri) if uri.as_str() == "lib.fret")
    );
    assert_eq!(import.prop("as").unwrap().as_str(), Some("lib"));
    let token = ui.canonical_token(style.span.file_id, "$accent");
    assert_eq!(token, "$lib::sub::accent");
    provider.sources[2].1 = Some(
        r#"@fret(1)
import "sub/../root.fret" as cycle"#,
    );
    let error = load_blueprint(&mut provider, &root).unwrap_err();
    assert_eq!(error.span.file_id, 2);
    assert_eq!(
        error.message,
        "import cycle: ui/root.fret -> ui/lib.fret -> ui/card.fret -> ui/root.fret"
    );
}

#[test]
fn validates_package_prefixes_and_normalizes_asset_paths() {
    let drive = 'C';
    let drive_qualified = format!("{drive}:/card.fret");
    for invalid in [
        "",
        " ",
        "\u{2003}",
        "./ /",
        &drive_qualified,
        "a\\b.fret",
        "/ui/card.fret",
        "@/card.fret",
        "@../card.fret",
        "@ui/kit/../card.fret",
        "@ui/kit/./",
        "@ /card.fret",
        "./@ui/kit/card.fret",
        ".//@ui/kit/card.fret",
        "ui/name.",
        "ui/name ",
        "ui/name /card.fret",
        "ui/card.fret?rev=1",
        "ui/card.fret#Card",
        "ui/%2e%2e/card.fret",
        "ui/coN.fret",
        "ui/PRN/card.fret",
        "ui/AUX.txt",
        "ui/nul.fret",
        "ui/COM1 .fret",
        "ui/Lpt9.fret",
        "ui/COM¹.fret",
        "ui/CONOUT$",
    ] {
        assert!(AssetUri::new(invalid).is_err(), "accepted {invalid:?}");
        assert!(AssetRef::new(invalid).is_err(), "accepted {invalid:?}");
    }
    assert!(AssetUri::new("a/../b.fret").is_err());
    let root = AssetUri::new("ui/root.fret").unwrap();
    let package_ref = AssetRef::new("@ui/kit/./card.fret").unwrap();
    let packaged = AssetUri::new("@ui/kit/card.fret").unwrap();
    assert_eq!(root.resolve(&package_ref).unwrap(), packaged);
    let relative = AssetRef::new("./fonts//UI Sans.otf").unwrap();
    assert_eq!(
        root.resolve(&relative).unwrap().as_str(),
        "ui/fonts/UI Sans.otf"
    );
    assert_eq!(
        packaged.resolve(&relative).unwrap().as_str(),
        "@ui/kit/fonts/UI Sans.otf"
    );
    let parent = AssetRef::new("../shared/./card.fret").unwrap();
    assert_eq!(parent.as_str(), "../shared/card.fret");
    assert_eq!(root.resolve(&parent).unwrap().as_str(), "shared/card.fret");
    assert!(packaged.resolve(&parent).is_err());
    let nested = AssetUri::new("@ui/kit/nested/root.fret").unwrap();
    assert_eq!(
        nested.resolve(&parent).unwrap().as_str(),
        "@ui/kit/shared/card.fret"
    );
    for escape in ["../../outside.fret", "../@other/card.fret"] {
        assert!(root.resolve(&AssetRef::new(escape).unwrap()).is_err());
    }
    assert!(packaged < root);
}

#[cfg(feature = "atlas")]
#[test]
fn serde_deserialization_validates_canonical_asset_uris() {
    for (path, json) in [
        (
            "@ui/kit/./cards//card.fret",
            r#"["@ui/kit","cards/card.fret"]"#,
        ),
        ("ui/card.fret", r#"[null,"ui/card.fret"]"#),
        ("asset://ui/./card.fret", r#"[null,"asset://ui/card.fret"]"#),
    ] {
        let uri = AssetUri::new(path).unwrap();
        assert_eq!(serde_json::to_string(&uri).unwrap(), json);
        assert_eq!(serde_json::from_str::<AssetUri>(json).unwrap(), uri);
    }
    for invalid in [
        r#"["@ui","../outside.fret"]"#,
        r#"["@ui/kit/theme","/outside.fret"]"#,
        r#"["@ui/kit/theme",""]"#,
        r#"["@ui/kit/theme/parts","outside.fret"]"#,
        r#"[null,"@ui/kit/inside.fret"]"#,
        r#"[null,"ui/AUX.png"]"#,
        r#"[null,"ui/%2e%2e/outside.fret"]"#,
        r#"[null,"asset://ui/./card.fret"]"#,
    ] {
        assert!(serde_json::from_str::<AssetUri>(invalid).is_err());
    }
}

#[test]
fn aliased_diamond_fetches_one_canonical_snapshot_and_projects_entry_spans() {
    let shared_value = "Shared card text retained by both aliased templates";
    let shared_entry = format!("{shared_value:?}");
    let shared = format!("@fret(1)\nexport template Card {{ text({shared_entry}); }}");
    let mut provider = Provider::new([
        (
            "@ui/kit/root.fret",
            Some(
                r#"
@fret(1)

import "parts/left.fret" as left
import "right.fret" as right
import "right.fret" as right
"#,
            ),
        ),
        (
            "@ui/kit/parts/left.fret",
            Some(
                r#"@fret(1)
import "../shared.fret" as common"#,
            ),
        ),
        (
            "@ui/kit/right.fret",
            Some(
                r#"@fret(1)
import "shared.fret" as common"#,
            ),
        ),
        ("@ui/kit/shared.fret", Some(shared.as_str())),
    ]);
    let root = AssetUri::new("@ui/kit/root.fret").unwrap();
    let blueprint = ready(&mut provider, &root);
    assert_eq!(
        provider.fetched,
        [
            "@ui/kit/root.fret",
            "@ui/kit/parts/left.fret",
            "@ui/kit/shared.fret",
            "@ui/kit/right.fret",
        ]
    );
    assert_eq!(blueprint.dependencies.len(), 5);
    let templates = blueprint.declarations("template").collect::<Vec<_>>();
    assert_eq!(templates.len(), 2);
    assert!(std::ptr::eq(
        blueprint
            .source_snapshot(templates[0].span.file_id)
            .unwrap(),
        blueprint
            .source_snapshot(templates[1].span.file_id)
            .unwrap(),
    ));
    let mut original_value = None;
    for (template, name) in templates.into_iter().zip(["left::common", "right::common"]) {
        let file_id = template.span.file_id;
        let source = &blueprint.dependencies[file_id as usize];
        assert_eq!(source.file_id, file_id);
        assert_eq!(source.namespace.as_str(), name);
        assert_eq!(source.uri.as_str(), "@ui/kit/shared.fret");
        assert_eq!(source.rev, 4);
        let text = &template.children[0];
        let entry = text.prop("value").unwrap();
        assert_eq!(template.arg(0).unwrap().span.file_id, file_id);
        assert_eq!(text.span.file_id, file_id);
        assert_eq!(entry.span.file_id, file_id);
        assert_eq!(&shared[entry.span.start..][..entry.span.len], shared_entry);
        let value = entry.as_str().unwrap();
        assert_eq!(value, shared_value);
        if let Some(original_value) = original_value {
            assert!(std::ptr::eq(original_value, value));
        } else {
            original_value = Some(value);
        }
    }
}

fn import_chain(files: usize) -> Vec<(String, String)> {
    (0..files)
        .map(|index| {
            let uri = format!("file{index}.fret");
            let body = if index + 1 < files {
                format!("@fret(1)\nimport \"file{}.fret\"\n", index + 1)
            } else {
                "@fret(1)\n".to_owned()
            };
            (uri, body)
        })
        .collect()
}

#[test]
fn import_depth_is_bounded_even_through_previously_visited_subtrees() {
    let root = AssetUri::new("file0.fret").unwrap();
    let sources = import_chain(32);
    let mut provider = Provider::from_sources(&sources);
    assert_eq!(ready(&mut provider, &root).dependencies.len(), 32);

    let mut sources = import_chain(33);
    let mut provider = Provider::from_sources(&sources);
    let error = load_blueprint(&mut provider, &root).unwrap_err();
    assert!(error.message.contains("import depth"));
    assert_eq!(provider.fetched.len(), 32);

    sources[0]
        .1
        .insert_str("@fret(1)\n".len(), "import \"file30.fret\"\n");
    let mut provider = Provider::from_sources(&sources);
    let error = load_blueprint(&mut provider, &root).unwrap_err();
    assert!(error.message.contains("import depth"));
    assert_eq!(
        provider.fetched[1..4],
        ["file30.fret", "file31.fret", "file32.fret"]
    );
    assert_eq!(provider.fetched.len(), 33);
}

#[test]
fn distinct_import_file_limit_rejects_before_the_next_fetch() {
    let root = AssetUri::new("root.fret").unwrap();
    let mut sources = vec![(root.as_str().into(), "@fret(1)\n".to_owned())];
    for index in 1..256 {
        let uri = format!("file{index}.fret");
        writeln!(sources[0].1, r#"import "{uri}""#).unwrap();
        sources.push((uri, "@fret(1)\n".to_owned()));
    }
    let mut provider = Provider::from_sources(&sources);
    let loaded = ready(&mut provider, &root);
    assert_eq!(loaded.dependencies.len(), 256);
    assert_eq!(provider.fetched.len(), 256);

    sources[0].1.push_str(r#"import "excess.fret""#);
    let mut provider = Provider::from_sources(&sources);
    let error = load_blueprint(&mut provider, &root).unwrap_err();
    assert!(error.message.contains("import file"));
    assert_eq!(provider.fetched.len(), 256);
}

#[test]
fn import_namespace_limit_stops_an_exponentially_aliased_graph() {
    let root = AssetUri::new("file0.fret").unwrap();
    let mut sources = import_chain(9);
    for (index, (_, source)) in sources.iter_mut().take(8).enumerate() {
        let next = index + 1;
        *source = format!(
            "@fret(1)\nimport \"file{next}.fret\" as left\nimport \"./file{next}.fret\" as right\n"
        );
    }
    sources[8].1 = "@fret(1)\nexport template Leaf {}".into();
    sources[0].1.push_str("import \"extra.fret\" as extra\n");
    sources.push(("extra.fret".into(), "@fret(1)".into()));
    let mut provider = Provider::from_sources(&sources);
    let loaded = ready(&mut provider, &root);
    assert_eq!(loaded.dependencies.len(), 512);
    assert_eq!(loaded.declarations("template").count(), 256);
    assert_eq!(provider.fetched.len(), 10);

    sources[0].1.push_str(r#"import "extra.fret" as excess"#);
    let mut provider = Provider::from_sources(&sources);
    let error = load_blueprint(&mut provider, &root).unwrap_err();
    assert!(error.message.contains("import projection"));
    assert_eq!(provider.fetched.len(), 10);
}

#[test]
fn relative_import_escape_is_rejected_before_fetch() {
    for uri in ["root.fret", "@ui/kit/root.fret"] {
        let root = AssetUri::new(uri).unwrap();
        for source in [
            r#"@fret(1)
import "../outside.fret""#,
            r#"@fret(1)
theme dark { import "../outside.fret" }"#,
        ] {
            let mut provider = Provider::new([(uri, Some(source))]);
            let error = load_blueprint(&mut provider, &root).unwrap_err();
            assert!(error.message.contains("within its root"));
            assert_eq!(error.span.file_id, 0);
            assert_eq!(provider.fetched, [uri]);
        }
    }
}

#[test]
fn malformed_imported_document_keeps_canonical_uri_diagnostics() {
    let mut provider = Provider::new([
        (
            "@ui/kit/views/root.fret",
            Some(
                r#"@fret(1)
import "../lib/broken.fret" as lib"#,
            ),
        ),
        ("@ui/kit/lib/broken.fret", Some("@fret(1)\ntemplat Card {}")),
    ]);
    let root = AssetUri::new("@ui/kit/views/root.fret").unwrap();
    let error = load_blueprint(&mut provider, &root).unwrap_err();
    let diagnostic = &error.diagnostics[0];
    assert_eq!(diagnostic.uri.as_deref(), Some("@ui/kit/lib/broken.fret"));
    assert_eq!(diagnostic.span.file_id, 1);
    assert_eq!(diagnostic.line, 2);
    assert_eq!(diagnostic.snippet.as_str(), "templat Card {}");
}

#[test]
fn asset_loads_reuse_a_pinned_source_and_its_unicode_line_index() {
    let source = "@fret(1)\r\n// 中文\r\nstate config: String = \"配置\"\n";
    let mut provider = Provider::new([("app.fret", Some(source))]);
    let uri = AssetUri::new("./app.fret").unwrap();
    let mut sources = SourceStore::default();
    let LoadOutcome::Ready(first) =
        load_blueprint_with_sources(&mut provider, &uri, &mut sources).unwrap()
    else {
        panic!("expected ready source");
    };
    let snapshot = first.source_snapshot(0).unwrap();
    assert_eq!(snapshot.uri(), Some(&uri));
    assert_eq!(snapshot.revision(), Some(1));
    assert_eq!(snapshot.bytes(), source.as_bytes());
    assert_eq!(
        snapshot.line_offsets(),
        [
            0,
            "@fret(1)\r\n".len(),
            source.find("state").unwrap(),
            source.len()
        ]
    );
    let LoadOutcome::Ready(second) =
        load_blueprint_with_sources(&mut provider, &uri, &mut sources).unwrap()
    else {
        panic!("expected ready source");
    };
    let reused = second.source_snapshot(0).unwrap();
    assert!(std::ptr::eq(snapshot, reused));
    assert!(std::ptr::eq(snapshot.line_offsets(), reused.line_offsets()));
    drop((first, second));
    assert!(sources.get(&uri, 1).is_none());
}

#[test]
fn invalid_utf8_diagnostic_pins_the_original_bytes() {
    struct InvalidUtf8;
    const BYTES: &[u8] = "@fret(1)\r\n// 中文 ".as_bytes();
    impl AssetProvider for InvalidUtf8 {
        fn fetch(&mut self, _: &str) -> AssetStatus {
            let mut bytes = BYTES.to_vec();
            bytes.extend([0xff, b'\n']);
            AssetStatus::Ready {
                bytes: AssetBytes::Shared(bytes.into()),
                rev: 5,
            }
        }

        fn revision(&self, _: &str) -> Option<u64> {
            Some(5)
        }
    }

    let uri = AssetUri::new("app.fret").unwrap();
    let error = load_blueprint(&mut InvalidUtf8, &uri).unwrap_err();
    let diagnostic = &error.diagnostics[0];
    assert_eq!(diagnostic.location().to_string(), "app.fret:2:7");
    assert_eq!(diagnostic.snippet, "// 中文 �");
    assert_eq!(diagnostic.source().revision(), Some(5));
    assert_eq!(&diagnostic.source().bytes()[..BYTES.len()], BYTES);
    assert_eq!(&diagnostic.source().bytes()[BYTES.len()..], &[0xff, b'\n']);
}

#[test]
fn polls_all_reachable_siblings_in_one_pass_when_imports_are_pending() {
    let mut provider = Provider::new([
        (
            "root.fret",
            Some(
                r#"
@fret(1)

import "first.fret"
import "sub/shared.fret" as a
import "sub/shared.fret" as b
import "last.fret"
"#,
            ),
        ),
        ("first.fret", None),
        (
            "sub/shared.fret",
            Some(
                r#"@fret(1)
import "nested.fret""#,
            ),
        ),
        ("sub/nested.fret", None),
        ("last.fret", None),
    ]);
    let root = AssetUri::new("root.fret").unwrap();
    let LoadOutcome::Pending { uris, dependencies } = load_blueprint(&mut provider, &root).unwrap()
    else {
        panic!("expected pending imports");
    };
    assert_eq!(
        uris.iter().map(AssetUri::as_str).collect::<Vec<_>>(),
        ["first.fret", "sub/nested.fret", "last.fret"]
    );
    assert_eq!(
        dependencies
            .iter()
            .map(|dep| (
                dep.uri.as_str(),
                dep.namespace.as_str(),
                dep.file_id,
                dep.rev
            ))
            .collect::<Vec<_>>(),
        [
            ("root.fret", "", 0, 1),
            ("sub/shared.fret", "a", 1, 3),
            ("sub/shared.fret", "b", 2, 3),
        ]
    );
    assert_eq!(
        provider.fetched,
        [
            "root.fret",
            "first.fret",
            "sub/shared.fret",
            "sub/nested.fret",
            "last.fret"
        ]
    );

    provider.sources[1].1 = Some("@fret(1)");
    provider.sources[3].1 = Some("@fret(1)\nexport template Nested {}");
    provider.sources[4].1 = Some("@fret(1)");
    let loaded = ready(&mut provider, &root);
    assert_eq!(loaded.dependencies.len(), 7);
    let templates: Vec<_> = loaded
        .declarations("template")
        .map(|template| {
            loaded.canonical_name(
                template.span.file_id,
                template.arg(0).unwrap().as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(templates, ["a::Nested", "b::Nested"]);
}

#[test]
fn retry_discovers_imports_after_a_pending_root_becomes_ready() {
    let mut provider = Provider::new([("root.fret", None), ("parts/leaf.fret", None)]);
    let root = AssetUri::new("root.fret").unwrap();
    assert!(matches!(
        load_blueprint(&mut provider, &root).unwrap(),
        LoadOutcome::Pending { uris, dependencies }
            if uris == std::slice::from_ref(&root) && dependencies.is_empty()
    ));

    provider.sources[0].1 = Some(
        r#"@fret(1)
import "parts/leaf.fret""#,
    );
    assert!(matches!(
        load_blueprint(&mut provider, &root).unwrap(),
        LoadOutcome::Pending { uris, dependencies }
            if uris.len() == 1 && uris[0].as_str() == "parts/leaf.fret"
                && dependencies.len() == 1 && dependencies[0].uri == root
    ));

    provider.sources[1].1 = Some(
        r#"@fret(1)
template Main { }"#,
    );
    let loaded = ready(&mut provider, &root);
    assert_eq!(loaded.dependencies.len(), 2);
    assert!(loaded.declarations("template").next().is_some());
}

#[test]
fn theme_imports_follow_the_active_stack_without_leaking_into_base() {
    let mut provider = Provider::new([
        (
            "@ui/kit/views/root.fret",
            Some(
                r#"
                @fret(1)

                import "../kit.fret" as app
                import "../kit.fret" as studio
                theme contrast {
                    import "../themes/palette.fret" as app
                    import "../themes/palette.fret" as app
                }
                template Main {
                    app::Panel &app()
                    studio::Panel &studio()
                }
                "#,
            ),
        ),
        (
            "@ui/kit/kit.fret",
            Some(
                r#"
                @fret(1)

                @tokens {
                    export tone: Color = #00ff00
                }
                style (.panel) {
                    background: $(tone)
                }
                export template Panel {
                    box {
                        class: "panel"
                    }
                }
                export theme dark {
                    import "themes/palette.fret"
                }
                "#,
            ),
        ),
        (
            "@ui/kit/themes/palette.fret",
            Some(
                r#"
                @fret(1)

                export import "colors.fret"
                export style (.panel) {
                    opacity: $(fade)
                }
                template Unused {
                }
                "#,
            ),
        ),
        ("@ui/kit/themes/colors.fret", None),
    ]);
    let root = AssetUri::new("@ui/kit/views/root.fret").unwrap();
    assert!(matches!(
        load_blueprint(&mut provider, &root).unwrap(),
        LoadOutcome::Pending { uris, dependencies }
            if uris.len() == 1 && uris[0].as_str() == "@ui/kit/themes/colors.fret"
                && dependencies.iter().any(|dep| dep.uri.as_str() == "@ui/kit/themes/palette.fret")
    ));
    let fetched = [
        "@ui/kit/views/root.fret",
        "@ui/kit/kit.fret",
        "@ui/kit/themes/palette.fret",
        "@ui/kit/themes/colors.fret",
    ];
    assert_eq!(provider.fetched, fetched);
    provider.fetched.clear();
    provider.sources[3].1 = Some(
        r#"@fret(1)
@tokens { export tone: Color = #0000ff; export fade: Number = 0.5 }"#,
    );
    let source = ready(&mut provider, &root);
    assert_eq!(provider.fetched, fetched);
    assert_eq!(source.declarations("template").count(), 3);
    assert_eq!(source.declarations("style").count(), 2);
    assert_eq!(source.declarations("tokens").count(), 2);
    let contrast = source
        .declarations("theme")
        .find(|node| node.arg(0).unwrap().as_str() == Some("contrast"))
        .unwrap();
    let mut styles = contrast.children.iter().filter(|node| node.tag == "style");
    let style = styles.next().unwrap();
    assert!(styles.next().is_none());
    let span = style.children[0].arg(0).unwrap().span;
    assert_eq!(style.span.file_id, span.file_id);
    let dependency = &source.dependencies[span.file_id as usize];
    assert_eq!(dependency.uri.as_str(), "@ui/kit/themes/palette.fret");
    assert_eq!(dependency.namespace, "app");
    let manifest = source.extract_manifest().unwrap();
    assert!(manifest.assets.iter().any(|entry| {
        entry.name == "@ui/kit/themes/colors.fret" && entry.span.file_id == span.file_id
    }));

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [app, studio] = tree.children(mount.root()).try_into().unwrap();
    let appearance = |tree: &UiTree, node| {
        let style = tree.style(node).unwrap();
        (style.background, style.opacity)
    };
    let green = Color::from_srgb8(0, 255, 0, 255);
    let blue = Color::from_srgb8(0, 0, 255, 255);
    let cases: &[(&[&str], Color, f32)] = &[
        (&[], green, 1.0),
        (&["app::dark"], blue, 0.5),
        (&["contrast"], blue, 0.5),
        (&["contrast", "app::dark"], blue, 0.5),
        (&[], green, 1.0),
    ];
    for &(themes, color, opacity) in cases {
        mount
            .set_themes(
                &mut tree,
                &mut store,
                themes.iter().copied().map(Into::into),
            )
            .unwrap();
        assert_eq!(appearance(&tree, app), (color, opacity), "{themes:?}");
        assert_eq!(appearance(&tree, studio), (green, 1.0), "{themes:?}");
    }
}

#[test]
fn theme_imports_detect_cycles_by_canonical_uri_across_scopes() {
    let mut provider = Provider::new([
        (
            "@ui/kit/root.fret",
            Some(
                r#"@fret(1)
import "views/panel.fret" as ui"#,
            ),
        ),
        (
            "@ui/kit/views/panel.fret",
            Some(
                r#"@fret(1)
theme dark { import "../root.fret" as outer }"#,
            ),
        ),
    ]);
    let root = AssetUri::new("@ui/kit/root.fret").unwrap();
    let error = load_blueprint(&mut provider, &root).unwrap_err();
    assert_eq!(
        error.message,
        "import cycle: @ui/kit/root.fret -> @ui/kit/views/panel.fret -> @ui/kit/root.fret"
    );
    assert_eq!(error.span.file_id, 1);
    assert_eq!(
        provider.fetched,
        ["@ui/kit/root.fret", "@ui/kit/views/panel.fret"]
    );
}

#[test]
fn distinct_theme_projections_share_the_import_limit() {
    let root = AssetUri::new("root.fret").unwrap();
    let mut source = String::from("@fret(1)\nimport \"palette.fret\"\n");
    for index in 1..511 {
        writeln!(source, "theme theme{index} {{ import \"palette.fret\"; }}").unwrap();
    }
    let mut provider = Provider::new([
        ("root.fret", Some(source.as_str())),
        (
            "palette.fret",
            Some(
                r#"@fret(1)
@tokens { size: 8 }"#,
            ),
        ),
    ]);
    let loaded = ready(&mut provider, &root);
    assert_eq!(loaded.declarations("tokens").count(), 1);
    assert_eq!(loaded.declarations("theme").count(), 510);
    assert!(
        loaded
            .declarations("theme")
            .all(|theme| theme.children.iter().any(|node| node.tag == "tokens"))
    );
    assert_eq!(provider.fetched, ["root.fret", "palette.fret"]);

    source.push_str(r#"theme extra { import "palette.fret" }"#);
    let mut provider = Provider::new([
        ("root.fret", Some(source.as_str())),
        (
            "palette.fret",
            Some(
                r#"@fret(1)
@tokens { size: 8 }"#,
            ),
        ),
    ]);
    let error = load_blueprint(&mut provider, &root).unwrap_err();
    assert!(error.message.contains("import projection"));
    assert_eq!(provider.fetched, ["root.fret", "palette.fret"]);
}

#[test]
fn aliased_compounds_share_their_context_and_appear_in_the_manifest() {
    let mut provider = Provider::new([
        (
            "app.fret",
            Some(
                r#"
                @fret(1)

                import "dialog.fret" as app
                template Main {
                    app::DialogRoot() {
                        app::DialogTrigger()
                    }
                }
                "#,
            ),
        ),
        (
            "dialog.fret",
            Some(
                r#"
                @fret(1)

                context dialog_width: Int = 0
                export template DialogRoot {
                    state width: Int = 64
                    provide dialog_width: width
                    slot default
                }
                export template DialogTrigger {
                    consume dialog_width as width
                    button {
                        value: "Open"
                        width: width
                    }
                }
                "#,
            ),
        ),
    ]);
    let blueprint = ready(&mut provider, &AssetUri::new("app.fret").unwrap());
    let manifest = blueprint.extract_manifest().unwrap();
    for name in ["app::DialogRoot", "app::DialogTrigger"] {
        assert!(
            manifest
                .templates
                .iter()
                .any(|template| template.name == name)
        );
    }
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let [trigger]: [_; 1] = tree.children(mount.root()).try_into().unwrap();
    assert_eq!(tree.style(trigger).unwrap().width, Length::Px(64.0));
}

#[test]
fn manifest_resolves_aliased_local_reads_and_named_assets_in_source_context() {
    let panel = r#"
@fret(1)

extern player_hp: Int = "player.hp"
state counter: Int = 1
computed total: Value = counter + player_hp
@tokens {
    color-500: #ff0000
}
style (text) {
    @cue(hover, "sounds/hover.ogg")
}
export template Card {
    text {
        value: f" {total} {$(color-500)} {$(env.vw)} {t("hud.title")} "
        @cue(click, "sounds/click.ogg")
    }
    text_input {
        value <=> counter
    }
    box {
        bg: $(color-500)
    }
    sprite {
        atlas: "icons/hp.png"
        fallback-texture: "@core/icons/gold.png"
    }
}
"#;
    let mut provider = Provider::new([
        (
            "ui/root.fret",
            Some(
                r#"@fret(1)
import "panels/panel.fret" as widgets"#,
            ),
        ),
        ("ui/panels/panel.fret", Some(panel)),
    ]);
    let ui = ready(&mut provider, &AssetUri::new("ui/root.fret").unwrap());
    let manifest = ui.extract_manifest().unwrap();
    assert_eq!(manifest.templates[0].name, "widgets::Card");
    assert_eq!(manifest.templates[0].span.file_id, 1);
    let read_names: Vec<_> = manifest
        .read_paths
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    let counter = r#"@local:"ui/panels/panel.fret":"widgets":None::counter"#;
    let total = r#"@local:"ui/panels/panel.fret":"widgets":None::total"#;
    assert_eq!(
        read_names,
        [
            "player.hp",
            counter,
            "player.hp",
            total,
            "$widgets::color-500",
            "$env.vw",
            "$locale.rev",
            counter,
            "$widgets::color-500"
        ]
    );
    let read = &manifest.read_paths[1];
    assert_eq!(read.span.file_id, 1);
    assert_eq!(
        panel[read.span.start..read.span.start + read.span.len].trim(),
        "counter + player_hp"
    );
    let writes: Vec<_> = manifest
        .write_paths
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(writes, [counter, total, counter]);
    let assets: Vec<_> = manifest
        .assets
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(
        assets,
        [
            "ui/panels/panel.fret",
            "ui/panels/sounds/hover.ogg",
            "ui/panels/sounds/click.ogg",
            "ui/panels/icons/hp.png",
            "@core/icons/gold.png"
        ]
    );
    let mut store = DataStore::new();
    let hp = store.key::<i32>("player.hp");
    let _ = store.set_typed(hp, 7);
    let mut tree = UiTree::new();
    let namespace = MountId("mod.hud".into());
    let mount =
        mount_blueprint(&mut tree, &mut store, ui, "widgets::Card", Some(namespace)).unwrap();
    let [title, input, panel, _sprite] = tree.children(mount.root()).try_into().unwrap();
    let total = store.find_path(&mount.namespace().qualify(total)).unwrap();
    assert_eq!(store.get(total), Some(&UiValue::I64(8)));
    assert_eq!(store.origin(total), Some(PathOrigin::Local));
    assert_eq!(tree.kind(input), Some(&NodeKind::Text("1".into())));
    assert_eq!(
        tree.style(panel).unwrap().background,
        Color::from_srgb8(255, 0, 0, 255)
    );
    let cue = mount.style_declarations(title, "cue-click").next().unwrap();
    assert_eq!(cue[0].as_str(), Some("ui/panels/sounds/click.ogg"));
    let hover = mount.style_declarations(title, "cue-hover").next().unwrap();
    assert_eq!(hover[0].as_str(), Some("ui/panels/sounds/hover.ogg"));
}

#[test]
fn draft_updates_root_definitions_and_style_in_an_aliased_file() {
    let mut provider = Provider::new([
        (
            "root.fret",
            Some(
                r#"
            @fret(1)

            import "panel.fret" as menu
            state amount: Int = 3
            computed total: Int = amount
            style (text) {
                width: 15px
            }
            template Main {
                text {
                    value: total
                }
                menu::Panel()
            }
            "#,
            ),
        ),
        (
            "panel.fret",
            Some(
                r#"
            @fret(1)

            state amount: Int = 1
            computed total: Value = amount
            style (text) {
                width: 10px
            }
            export template Panel {
                text {
                    value: total
                }
            }
            "#,
            ),
        ),
    ]);
    let source = ready(&mut provider, &AssetUri::new("root.fret").unwrap());
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let policy = SandboxPolicy::trusted();
    let mut draft = BlueprintDraft::new(source);
    let mut mounted = draft
        .mount(&mut tree, &mut store, "Main", None, &policy)
        .unwrap();
    let style = fret_data::blueprint::parse_blueprint_with_file_id(
        r#"@fret(1)
style (text) { width: 22px }"#,
        1,
    )
    .unwrap()
    .declarations
    .remove(0);
    draft
        .apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &policy,
            [
                PatchOp::SetLocalState {
                    path: "amount".into(),
                    value: UiValue::I64(7),
                },
                PatchOp::SetComputed {
                    path: "total".into(),
                    expression: "amount * 2".into(),
                },
                PatchOp::UpsertStyle { style },
            ],
        )
        .unwrap();
    let [root_text, panel_text] = tree.children(mounted.root()).try_into().unwrap();
    assert_eq!(tree.kind(root_text), Some(&NodeKind::Text("14".into())));
    assert_eq!(tree.kind(panel_text), Some(&NodeKind::Text("1".into())));
    assert_eq!(tree.style(root_text).unwrap().width, Length::Px(15.0));
    assert_eq!(tree.style(panel_text).unwrap().width, Length::Px(22.0));
    assert_eq!(draft.source().declarations("state").count(), 2);
    assert_eq!(draft.source().declarations("computed").count(), 2);
    assert_eq!(draft.source().declarations("style").count(), 2);
}

#[test]
fn imported_externs_cannot_widen_or_retype_root_contracts() {
    for peer in [
        r#"@fret(1)
extern score: Int = "score""#,
        r#"@fret(1)
extern readonly score: Bool = "score""#,
    ] {
        let mut provider = Provider::new([
            (
                "root.fret",
                Some(
                    r#"
@fret(1)

import "peer.fret" as peer
extern readonly score: Int = "score"
template Main {
    text {
        value: score
    }
}
"#,
                ),
            ),
            ("peer.fret", Some(peer)),
        ]);
        let blueprint = ready(&mut provider, &AssetUri::new("root.fret").unwrap());
        let mut store = DataStore::new();
        let mut tree = UiTree::new();
        let error = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap_err();
        assert!(error.message.contains("conflicting extern"));
        assert!(tree.is_empty());
        assert!(store.find_path("score").is_none());
    }
}
