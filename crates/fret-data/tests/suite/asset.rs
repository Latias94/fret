use fret_core::{
    UiTree,
    layout::{LayoutPass, Length, ViewportMetrics},
};
use fret_data::asset::{
    AssetBytes, AssetProvider, AssetRef, AssetStatus, AssetUri, LoadOutcome, load_blueprint,
    load_blueprint_with_sources,
};
use fret_data::patch::{mount_blueprint, patch_blueprint};
use fret_data::{DataStore, SourceStore, UiBlueprint, UiValue};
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
fn nested_imports_reload_in_place() {
    let root_source = r#"@fret(1)
import { Panel } from "./bridge.fret"
export component Main() { Panel() }
"#;
    let mut provider = Provider::new([
        ("root.fret", Some(root_source)),
        (
            "bridge.fret",
            Some("@fret(1)\nexport import { Panel } from \"./leaf.fret\"\n"),
        ),
        (
            "leaf.fret",
            Some(
                r#"@fret(1)
skin PanelSkin { w: clamp(14px, 24px, 64px) }
export component Panel() { row &target(skin: PanelSkin) }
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
    let root_node = mount.root();
    let id = tree.children(root_node)[0];
    let width = |tree: &mut UiTree| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 100.0])));
        tree.bounds(id).unwrap().width
    };
    assert_eq!(width(&mut tree), 24.0);
    assert_eq!(tree.style(id).unwrap().height, Length::Auto);

    let replacement = provider.sources[2].1.unwrap().replace("24px", "12px");
    provider.sources[2].1 = Some(&replacement);
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        ready(&mut provider, &root),
    )
    .unwrap();
    assert_eq!(mount.root(), root_node);
    assert_eq!(tree.children(mount.root()), [id]);
    assert_eq!(width(&mut tree), 14.0);
}

#[test]
fn imported_tokens_isolate_density_and_share_explicit_host_inputs() {
    let mut provider = Provider::new([
        (
            "root.fret",
            Some(
                r#"@fret(1)
import "./app.fret" as app
import "./studio.fret" as studio
extern readonly dark: Bool = "host.dark"
tokens Shared { width: Length = 80px }
export component Main() {
    col &content { app::Field(width: $Shared.width, dark: dark); studio::Field(width: $Shared.width, dark: dark) }
}
"#,
            ),
        ),
        (
            "app.fret",
            Some(
                r#"@fret(1)
tokens Local { density: Length = 36px }
export component Field(width: Length, dark: Bool) {
    row(w: width, h: $Local.density, bg: dark ? #111111 : #ffffff)
}
"#,
            ),
        ),
        (
            "studio.fret",
            Some(
                r#"@fret(1)
tokens Local { density: Length = 27px }
export component Field(width: Length, dark: Bool) {
    row(w: width, h: $Local.density, bg: dark ? #111111 : #ffffff)
}
"#,
            ),
        ),
    ]);
    let root = AssetUri::new("root.fret").unwrap();
    let source = ready(&mut provider, &root);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let dark = store.path("host.dark");
    assert!(store.set(dark, UiValue::Bool(false)));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let content = mount.named_node("content").unwrap();
    let [app, studio]: [_; 2] = tree.children(content).try_into().unwrap();
    let check = |tree: &mut UiTree, background| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 100.0])));
        for (node, height) in [(app, 36.0), (studio, 27.0)] {
            let bounds = tree.bounds(node).unwrap();
            assert_eq!(bounds.height, height);
            assert_eq!(bounds.width, 80.0);
            assert_eq!(tree.style(node).unwrap().background, background);
        }
    };
    check(&mut tree, Color::WHITE);
    assert!(store.set(dark, UiValue::Bool(true)));
    mount.flush(&mut tree, &mut store).unwrap();
    check(&mut tree, Color::from_srgb8(17, 17, 17, 255));
}

#[test]
fn polls_imports_tracks_revisions_and_detects_cycles() {
    let mut provider = Provider::new([
        (
            "ui/root.fret",
            Some(
                r#"@fret(1)
import "./lib.fret" as lib
export component Main() { lib::Card() }"#,
            ),
        ),
        (
            "ui/lib.fret",
            Some(
                r#"@fret(1)
export import { Card } from "./card.fret""#,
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
    const CARD: &str = r#"@fret(1)
tokens Palette { accent: Color = #abcdef }
export component Card() { row(bg: $Palette.accent) }
"#;
    provider.sources[2].1 = Some(CARD);
    let ui = ready(&mut provider, &root);
    let revisions: Vec<_> = ui.dependencies.iter().map(|dep| dep.rev).collect();
    assert_eq!(revisions, [1, 2, 3]);
    let card = ui
        .declarations("component")
        .find(|node| node.arg(0).unwrap().as_str() == Some("Card"))
        .unwrap();
    assert!(card.exported);
    assert_eq!(card.span.file_id, 2);
    let snapshot = ui.source_snapshot(card.span.file_id).unwrap();
    assert_eq!(snapshot.bytes(), CARD.as_bytes());
    assert_eq!(snapshot.revision(), Some(3));
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, ui, "Main", None).unwrap();
    assert_eq!(
        tree.style(tree.children(mount.root())[0])
            .unwrap()
            .background,
        Color::from_srgb8(171, 205, 239, 255)
    );
    provider.sources[2].1 = Some(
        r#"@fret(1)
import "./sub/../root.fret" as cycle
export component Card() { row }"#,
    );
    let error = load_blueprint(&mut provider, &root).unwrap_err();
    assert_eq!(error.span.file_id, 2);
    assert!(
        error.message.starts_with("E602:") && error.message.contains("ui/root.fret"),
        "{error}"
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
fn aliased_diamond_fetches_one_canonical_snapshot_with_physical_spans() {
    const SHARED: &str = "@fret(1)\nexport component Card() { text(\"Shared card\") }\n";
    let mut provider = Provider::new([
        (
            "@ui/kit/root.fret",
            Some(
                r#"@fret(1)
import "./parts/left.fret" as left
import "./right.fret" as right
import "./right.fret" as right
export component Main() { left::Card(); right::Card() }
"#,
            ),
        ),
        (
            "@ui/kit/parts/left.fret",
            Some("@fret(1)\nexport import { Card } from \"../shared.fret\""),
        ),
        (
            "@ui/kit/right.fret",
            Some("@fret(1)\nexport import { Card } from \"./shared.fret\""),
        ),
        ("@ui/kit/shared.fret", Some(SHARED)),
    ]);
    let root = AssetUri::new("@ui/kit/root.fret").unwrap();
    let blueprint = ready(&mut provider, &root);
    let fetched = [
        "@ui/kit/root.fret",
        "@ui/kit/parts/left.fret",
        "@ui/kit/right.fret",
        "@ui/kit/shared.fret",
    ];
    assert_eq!(provider.fetched, fetched);
    assert_eq!(blueprint.dependencies.len(), fetched.len());
    assert_eq!(blueprint.declarations("component").count(), 2);
    let card = blueprint
        .declarations("component")
        .find(|node| node.arg(0).unwrap().as_str() == Some("Card"))
        .unwrap();
    let name = card.arg(0).unwrap();
    let file = &blueprint.dependencies[card.span.file_id as usize];
    assert_eq!(file.file_id, name.span.file_id);
    assert_eq!(file.uri.as_str(), fetched[3]);
    assert_eq!(file.rev, 4);
    let snapshot = blueprint.source_snapshot(file.file_id).unwrap();
    assert_eq!(snapshot.uri(), Some(&file.uri));
    assert_eq!(snapshot.bytes(), SHARED.as_bytes());
    assert_eq!(
        &SHARED[name.span.start..name.span.start + name.span.len],
        "Card"
    );

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let [left, right]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    for id in [left, right] {
        assert_eq!(tree.text_content(id).unwrap().as_str(), "Shared card");
    }
}

fn import_chain(files: usize) -> Vec<(String, String)> {
    (0..files)
        .map(|index| {
            let uri = format!("file{index}.fret");
            let body = if index + 1 < files {
                format!("@fret(1)\nimport \"./file{}.fret\"\n", index + 1)
            } else {
                "@fret(1)\n".to_owned()
            };
            (uri, body)
        })
        .collect()
}

#[test]
fn deep_imports_visit_previously_loaded_subtrees_once() {
    let root = AssetUri::new("file0.fret").unwrap();
    let mut sources = import_chain(33);
    let mut provider = Provider::from_sources(&sources);
    assert_eq!(ready(&mut provider, &root).dependencies.len(), 33);
    assert_eq!(provider.fetched.len(), 33);

    sources[0]
        .1
        .insert_str("@fret(1)\n".len(), "import \"./file30.fret\" as shortcut\n");
    let mut provider = Provider::from_sources(&sources);
    let blueprint = ready(&mut provider, &root);
    assert_eq!(blueprint.dependencies.len(), 33);
    assert_eq!(provider.fetched[1..3], ["file30.fret", "file1.fret"]);
    assert_eq!(provider.fetched.len(), 33);
    assert_eq!(
        provider
            .fetched
            .iter()
            .filter(|uri| *uri == "file30.fret")
            .count(),
        1
    );
}

#[test]
fn distinct_import_file_limit_rejects_before_the_next_fetch() {
    let root = AssetUri::new("root.fret").unwrap();
    let mut sources = vec![(root.as_str().into(), "@fret(1)\n".to_owned())];
    for index in 1..256 {
        let uri = format!("file{index}.fret");
        writeln!(sources[0].1, r#"import "./{uri}""#).unwrap();
        sources.push((uri, "@fret(1)\n".to_owned()));
    }
    let mut provider = Provider::from_sources(&sources);
    let loaded = ready(&mut provider, &root);
    assert_eq!(loaded.dependencies.len(), 256);
    assert_eq!(provider.fetched.len(), 256);

    sources[0].1.push_str(r#"import "./excess.fret""#);
    let mut provider = Provider::from_sources(&sources);
    let error = load_blueprint(&mut provider, &root).unwrap_err();
    assert!(error.message.contains("source file limit"));
    assert_eq!(provider.fetched.len(), 256);
}

#[test]
fn aliased_graph_counts_physical_files_once_against_the_source_limit() {
    let root = AssetUri::new("file0.fret").unwrap();
    let mut sources = import_chain(9);
    for (index, (_, source)) in sources.iter_mut().take(8).enumerate() {
        let next = index + 1;
        *source = format!(
            "@fret(1)\nimport \"./file{next}.fret\" as left\nimport \"./file{next}.fret\" as right\n"
        );
    }
    sources[8].1 = "@fret(1)\nexport component Leaf() { row }".into();
    sources[0]
        .1
        .push_str("import \"./extra.fret\" as extra\nimport \"./extra.fret\" as also_extra\n");
    sources.push(("extra.fret".into(), "@fret(1)".into()));
    let mut provider = Provider::from_sources(&sources);
    let loaded = ready(&mut provider, &root);
    assert_eq!(loaded.dependencies.len(), 10);
    assert_eq!(loaded.declarations("component").count(), 1);
    assert_eq!(provider.fetched.len(), 10);
    assert_eq!(
        provider
            .fetched
            .iter()
            .filter(|uri| *uri == "extra.fret")
            .count(),
        1
    );
}

#[test]
fn relative_import_escape_is_rejected_before_fetch() {
    for uri in ["root.fret", "@ui/kit/root.fret"] {
        let root = AssetUri::new(uri).unwrap();
        for source in [
            r#"@fret(1)
import "../outside.fret""#,
            r#"@fret(1)
import "./views/../../outside.fret" as other"#,
        ] {
            let mut provider = Provider::new([(uri, Some(source))]);
            let error = load_blueprint(&mut provider, &root).unwrap_err();
            assert!(error.message.starts_with("E604:"), "{error}");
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
        (
            "@ui/kit/lib/broken.fret",
            Some("@fret(1)\ncomponet Card() {}"),
        ),
    ]);
    let root = AssetUri::new("@ui/kit/views/root.fret").unwrap();
    let error = load_blueprint(&mut provider, &root).unwrap_err();
    let diagnostic = &error.diagnostics[0];
    assert_eq!(diagnostic.uri.as_deref(), Some("@ui/kit/lib/broken.fret"));
    assert_eq!(diagnostic.span.file_id, 1);
    assert_eq!(diagnostic.line, 2);
    assert_eq!(diagnostic.snippet.as_str(), "componet Card() {}");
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
                r#"@fret(1)
import "./first.fret"
import "./sub/shared.fret" as a
import "./sub/shared.fret" as b
import "./last.fret"
export component Main() { a::Nested(); b::Nested() }
"#,
            ),
        ),
        ("first.fret", None),
        (
            "sub/shared.fret",
            Some("@fret(1)\nexport import { Nested } from \"./nested.fret\""),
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
        ["first.fret", "last.fret", "sub/nested.fret"]
    );
    assert_eq!(
        dependencies
            .iter()
            .map(|dep| (dep.uri.as_str(), dep.file_id, dep.rev))
            .collect::<Vec<_>>(),
        [("root.fret", 0, 1), ("sub/shared.fret", 1, 3)]
    );
    let fetched = [
        "root.fret",
        "first.fret",
        "sub/shared.fret",
        "last.fret",
        "sub/nested.fret",
    ];
    assert_eq!(provider.fetched, fetched);

    provider.sources[1].1 = Some("@fret(1)");
    provider.sources[3].1 = Some("@fret(1)\nexport component Nested() { text(\"nested\") }");
    provider.sources[4].1 = Some("@fret(1)");
    provider.fetched.clear();
    let loaded = ready(&mut provider, &root);
    assert_eq!(provider.fetched, fetched);
    assert_eq!(
        loaded
            .dependencies
            .iter()
            .map(|dep| dep.uri.as_str())
            .collect::<Vec<_>>(),
        fetched
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, loaded, "Main", None).unwrap();
    let [left, right]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    for node in [left, right] {
        assert_eq!(tree.text_content(node).unwrap().as_str(), "nested");
    }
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
import { Leaf } from "./parts/leaf.fret"
export component Main() { Leaf() }"#,
    );
    assert!(matches!(
        load_blueprint(&mut provider, &root).unwrap(),
        LoadOutcome::Pending { uris, dependencies }
            if uris.len() == 1 && uris[0].as_str() == "parts/leaf.fret"
                && dependencies.len() == 1 && dependencies[0].uri == root
    ));

    provider.sources[1].1 = Some(
        r#"@fret(1)
export component Leaf() { row }"#,
    );
    let loaded = ready(&mut provider, &root);
    assert_eq!(loaded.dependencies.len(), 2);
    assert_eq!(loaded.declarations("component").count(), 2);
}

#[test]
fn imported_themes_follow_the_active_stack_without_leaking_into_siblings() {
    let mut provider = Provider::new([
        (
            "@ui/kit/views/root.fret",
            Some(
                r#"@fret(1)
import { Palette, Panel, contrast, dark } from "../kit.fret"
extern readonly enabled: Bool = "theme.enabled"
export component Main() {
    col {
        row &app @theme(apply: enabled ? [contrast, dark] : [Palette]) { Panel() }
        row &studio { Panel() }
    }
}
"#,
            ),
        ),
        (
            "@ui/kit/kit.fret",
            Some(
                r#"@fret(1)
export import { Palette, contrast, dark } from "./themes/palette.fret"
import { Palette } from "./themes/palette.fret"
export component Panel() { row(bg: $Palette.tone, opacity: $Palette.fade) }
"#,
            ),
        ),
        (
            "@ui/kit/themes/palette.fret",
            Some(
                r#"@fret(1)
import { blue } from "./colors.fret"
export tokens Palette { tone: Color = #00ff00; fade: Number = 1.0 }
export theme contrast for Palette { tone = #ff0000; fade = 0.5 }
export theme dark for Palette { tone = blue }
"#,
            ),
        ),
        ("@ui/kit/themes/colors.fret", None),
    ]);
    let root = AssetUri::new("@ui/kit/views/root.fret").unwrap();
    let colors = "@ui/kit/themes/colors.fret";
    let fetched = [
        root.as_str(),
        "@ui/kit/kit.fret",
        "@ui/kit/themes/palette.fret",
        colors,
    ];
    assert!(matches!(
        load_blueprint(&mut provider, &root).unwrap(),
        LoadOutcome::Pending { uris, dependencies }
            if uris == [AssetUri::new(colors).unwrap()] && dependencies.len() == 3
    ));
    assert_eq!(provider.fetched, fetched);
    provider.fetched.clear();
    provider.sources[3].1 = Some("@fret(1)\nexport const blue: Color = #0000ff");
    let source = ready(&mut provider, &root);
    assert_eq!(provider.fetched, fetched);
    assert_eq!(source.declarations("component").count(), 2);
    assert_eq!(source.declarations("tokens").count(), 1);

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let enabled = store.path("theme.enabled");
    assert!(store.set(enabled, false.into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let app = tree.children(mount.named_node("app").unwrap())[0];
    let studio = tree.children(mount.named_node("studio").unwrap())[0];
    let green = Color::from_srgb8(0, 255, 0, 255);
    let blue = Color::from_srgb8(0, 0, 255, 255);
    for (active, color, opacity) in [(false, green, 1.0), (true, blue, 0.5), (false, green, 1.0)] {
        let _ = store.set(enabled, active.into());
        mount.flush(&mut tree, &mut store).unwrap();
        let style = tree.style(app).unwrap();
        assert_eq!((style.background, style.opacity), (color, opacity));
        let style = tree.style(studio).unwrap();
        assert_eq!((style.background, style.opacity), (green, 1.0));
    }
}

#[test]
fn imports_detect_cycles_by_canonical_uri_across_package_directories() {
    let mut provider = Provider::new([
        (
            "@ui/kit/root.fret",
            Some("@fret(1)\nimport \"./views/panel.fret\" as ui"),
        ),
        (
            "@ui/kit/views/panel.fret",
            Some("@fret(1)\nimport \".././root.fret\" as outer"),
        ),
    ]);
    let root = AssetUri::new("@ui/kit/root.fret").unwrap();
    let error = load_blueprint(&mut provider, &root).unwrap_err();
    assert!(
        error.message.starts_with("E602:") && error.message.contains("root.fret"),
        "{error}"
    );
    assert_eq!(error.span.file_id, 1);
    assert_eq!(
        error.diagnostics[0].uri.as_deref(),
        Some("@ui/kit/views/panel.fret")
    );
    assert_eq!(
        provider.fetched,
        ["@ui/kit/root.fret", "@ui/kit/views/panel.fret"]
    );
}

#[test]
fn many_aliases_share_one_physical_palette_dependency() {
    let root = AssetUri::new("root.fret").unwrap();
    let mut source = String::from("@fret(1)\n");
    for index in 0..512 {
        writeln!(source, "import \"./palette.fret\" as palette{index}").unwrap();
    }
    source.push_str("export component Main() { row(w: $palette511::Palette.size) }\n");
    let mut provider = Provider::new([
        ("root.fret", Some(source.as_str())),
        (
            "palette.fret",
            Some("@fret(1)\nexport tokens Palette { size: Length = 8px }"),
        ),
    ]);
    let loaded = ready(&mut provider, &root);
    assert_eq!(loaded.declarations("tokens").count(), 1);
    assert_eq!(loaded.dependencies.len(), 2);
    assert_eq!(provider.fetched, ["root.fret", "palette.fret"]);
}

#[test]
fn aliased_components_share_their_context_and_appear_in_the_manifest() {
    let mut provider = Provider::new([
        (
            "app.fret",
            Some(
                r#"@fret(1)
import "./dialog.fret" as app
export component Main() {
    app::DialogRoot() { fill body { app::DialogTrigger() } }
}
"#,
            ),
        ),
        (
            "dialog.fret",
            Some(
                r#"@fret(1)
context dialog_width: Length = 0px
export component DialogRoot() {
    state width: Length = 64px
    provide dialog_width: width
    row { slot body }
}
export component DialogTrigger() {
    consume dialog_width as width: Length = 0px
    text &trigger("Open", w: width)
}
"#,
            ),
        ),
    ]);
    let blueprint = ready(&mut provider, &AssetUri::new("app.fret").unwrap());
    let manifest = blueprint.extract_manifest().unwrap();
    for name in ["DialogRoot", "DialogTrigger"] {
        let entry = manifest
            .templates
            .iter()
            .find(|entry| entry.name == name)
            .unwrap();
        assert_eq!(entry.span.file_id, 1);
    }
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let dialog = tree.children(mount.root())[0];
    let [trigger] = tree.children(dialog) else {
        panic!("expected the caller's projected trigger");
    };
    let trigger = *trigger;
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 100.0])));
    assert_eq!(tree.bounds(trigger).unwrap().width, 64.0);
}

#[test]
fn imported_component_manifest_pins_host_reads_to_the_declaring_source() {
    const PANEL: &str = r#"@fret(1)
extern readonly player_hp: Int = "player.hp"
export component Card() {
    state counter: Int = 1
    computed total: Int = counter + player_hp
    text &title(f"{total}")
}
"#;
    let mut provider = Provider::new([
        (
            "ui/root.fret",
            Some(
                r#"@fret(1)
import "./panels/panel.fret" as widgets
export component Main() { widgets::Card() }
"#,
            ),
        ),
        ("ui/panels/panel.fret", Some(PANEL)),
    ]);
    let ui = ready(&mut provider, &AssetUri::new("ui/root.fret").unwrap());
    let manifest = ui.extract_manifest().unwrap();
    let card = manifest
        .templates
        .iter()
        .find(|entry| entry.name == "Card")
        .unwrap();
    assert_eq!(card.span.file_id, 1);
    let reads: Vec<_> = manifest
        .read_paths
        .iter()
        .filter(|entry| !entry.instance_local)
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(reads, ["player.hp"]);
    let read = &manifest.read_paths[0];
    assert_eq!(read.span.file_id, 1);
    assert!(PANEL[read.span.start..read.span.start + read.span.len].contains("\"player.hp\""));
    assert!(
        manifest
            .write_paths
            .iter()
            .all(|entry| entry.instance_local)
    );
    assert_eq!(ui.dependencies[1].uri.as_str(), "ui/panels/panel.fret");

    let mut store = DataStore::new();
    let hp = store.path("player.hp");
    assert!(store.set(hp, UiValue::I64(7)));
    let mut tree = UiTree::new();
    let mount = mount_blueprint(&mut tree, &mut store, ui, "Main", None).unwrap();
    let title = tree.children(mount.root())[0];
    assert_eq!(tree.text_content(title).unwrap().as_str(), "8");
}

#[test]
fn recompiling_root_and_aliased_module_updates_definitions_and_skin() {
    const ROOT: &str = r#"@fret(1)
import "./panel.fret" as menu
export component Main() {
    state amount: Int = 3
    computed total: Int = amount
    text &root_text(f"{total}", w: 15px)
    menu::Panel()
}
"#;
    const PANEL: &str = r#"@fret(1)
skin Caption { w: 10px }
export component Panel() {
    state amount: Int = 1
    computed total: Int = amount
    text &panel_text(f"{total}", skin: Caption)
}
"#;
    let root_edit = ROOT.replace("Int = amount\n", "Int = amount * 4 + 2\n");
    let panel_edit = PANEL.replace("10px", "22px");
    let uri = AssetUri::new("root.fret").unwrap();
    let mut provider = Provider::new([("root.fret", Some(ROOT)), ("panel.fret", Some(PANEL))]);
    let source = ready(&mut provider, &uri);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let root_text = mount.named_node("root_text").unwrap();
    let panel_text = tree.children(mount.root())[1];
    assert_eq!(tree.text_content(root_text).unwrap().as_str(), "3");
    assert_eq!(tree.text_content(panel_text).unwrap().as_str(), "1");
    provider.sources[0].1 = Some(&root_edit);
    provider.sources[1].1 = Some(&panel_edit);
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        ready(&mut provider, &uri),
    )
    .unwrap();
    assert_eq!(mount.named_node("root_text"), Some(root_text));
    assert_eq!(tree.children(mount.root()), [root_text, panel_text]);
    assert_eq!(tree.text_content(root_text).unwrap().as_str(), "14");
    assert_eq!(tree.text_content(panel_text).unwrap().as_str(), "1");
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 100.0])));
    assert_eq!(tree.bounds(root_text).unwrap().width, 15.0);
    assert_eq!(tree.bounds(panel_text).unwrap().width, 22.0);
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

import "./peer.fret" as peer
extern readonly score: Int = "score"
export component Main() { text(f"{score}") }
"#,
                ),
            ),
            ("peer.fret", Some(peer)),
        ]);
        let error =
            load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap_err();
        assert!(
            error.message.starts_with("E207:") && error.message.contains("host key `score`"),
            "{error}"
        );
        assert_eq!(provider.fetched, ["root.fret", "peer.fret"]);
    }
}
