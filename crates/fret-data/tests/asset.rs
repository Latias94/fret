use fret_core::{NodeKind, UiTree};
use fret_data::asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri, load_blueprint};
use fret_data::patch::mount_blueprint;
use fret_data::{DataStore, MountId, PathOrigin, PropExpr, UiValue};
use fret_render::Color;

struct Provider {
    sources: Vec<(&'static str, Option<&'static str>)>,
    fetched: Vec<String>,
}

impl Provider {
    fn new(sources: impl Into<Vec<(&'static str, Option<&'static str>)>>) -> Self {
        Self {
            sources: sources.into(),
            fetched: Vec::new(),
        }
    }
}

impl AssetProvider for Provider {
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
                bytes: AssetBytes::Static(source.as_bytes()),
                rev: index as u64 + 1,
            },
            None => AssetStatus::Pending,
        }
    }

    fn revision(&self, _: &str) -> Option<u64> {
        None
    }
}

#[test]
fn polls_imports_tracks_revisions_and_detects_cycles() {
    let mut provider = Provider::new([
        ("ui/root.fret", Some(r#"import "./lib.fret" as=lib"#)),
        ("ui/lib.fret", Some(r#"import "card.fret" as=sub"#)),
        ("ui/card.fret", None),
    ]);
    let root = AssetUri::new("ui/./root.fret").unwrap();
    assert!(load_blueprint(&mut provider, &root).unwrap().is_none());
    provider.sources[2].1 = Some(concat!(
        "style \".card:hover\" { width $size; }\n",
        "tokens { size (pct)50; }\n",
        "template Card { box class=card; }",
    ));
    let ui = load_blueprint(&mut provider, &root).unwrap().unwrap();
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
        "size"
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
    let token = ui.canonical_token(style.span.file_id, "$size");
    assert_eq!(token, "$lib::sub::size");
    provider.sources[2].1 = Some(r#"import "root.fret""#);
    let error = load_blueprint(&mut provider, &root).unwrap_err();
    assert_eq!(error.span.file_id, 2);
    assert!(error.message.contains("import cycle"));
}

#[test]
fn validates_package_prefixes_and_normalizes_asset_paths() {
    for uri in [
        " ",
        "\u{2003}",
        "./ /",
        "a/../b.fret",
        "C:/card.fret",
        "a\\b.fret",
        "/ui/card.fret",
        "@/card.fret",
        "@../card.fret",
        "@ui/./",
        "@ /card.fret",
        "./@ui/card.fret",
        ".//@ui/card.fret",
    ] {
        assert!(AssetUri::new(uri).is_err(), "accepted {uri:?}");
    }
    let root = AssetUri::new("ui/root.fret").unwrap();
    let packaged = AssetUri::new("@ui/./card.fret").unwrap();
    assert_eq!(root.resolve(&packaged).as_str(), "@ui/card.fret");
    let relative = AssetUri::new("./fonts//UI Sans.otf").unwrap();
    assert_eq!(root.resolve(&relative).as_str(), "ui/fonts/UI Sans.otf");
    assert_eq!(
        packaged.resolve(&relative).as_str(),
        "@ui/fonts/UI Sans.otf"
    );
}

#[test]
fn polls_all_reachable_siblings_in_one_pass_when_imports_are_pending() {
    let mut provider = Provider::new([
        (
            "root.fret",
            Some(
                r#"import "first.fret"
import "sub/shared.fret" as=a
import "sub/shared.fret" as=b
import "last.fret""#,
            ),
        ),
        ("first.fret", None),
        ("sub/shared.fret", Some(r#"import "nested.fret""#)),
        ("sub/nested.fret", None),
        ("last.fret", None),
    ]);
    let root = AssetUri::new("root.fret").unwrap();
    assert!(load_blueprint(&mut provider, &root).unwrap().is_none());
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

    provider.sources[1].1 = Some("");
    provider.sources[3].1 = Some("template Nested {}");
    provider.sources[4].1 = Some("");
    let loaded = load_blueprint(&mut provider, &root).unwrap().unwrap();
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
fn manifest_resolves_aliased_local_reads_and_named_assets_in_source_context() {
    let panel = r##"
extern "player.hp" int
state counter 1
computed total "{counter + player.hp}"
tokens { color-500 "#ff0000"; }
style label { font "type.otf"; }
template Card {
    text value=" {total} {$color-500} {$env.vw} {t('hud.title')} " font="fonts/ui.otf" image="icons/hp.png" src="@core/icons/gold.png" cue-click="sounds/click.ogg"
    text_input bind:value="{counter}"
    box bg=$color-500
}
"##;
    let mut provider = Provider::new([
        (
            "ui/root.fret",
            Some(r#"import "panels/panel.fret" as=widgets"#),
        ),
        ("ui/panels/panel.fret", Some(panel)),
    ]);
    let ui = load_blueprint(&mut provider, &AssetUri::new("ui/root.fret").unwrap())
        .unwrap()
        .unwrap();
    let manifest = ui.extract_manifest().unwrap();
    assert_eq!(manifest.templates[0].name, "widgets::Card");
    assert_eq!(manifest.templates[0].span.file_id, 1);
    let read_names: Vec<_> = manifest
        .read_paths
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(
        read_names,
        [
            "player.hp",
            "widgets::counter",
            "player.hp",
            "widgets::total",
            "$widgets::color-500",
            "$env.vw",
            "$locale.rev",
            "widgets::counter",
            "$widgets::color-500"
        ]
    );
    let read = &manifest.read_paths[1];
    assert_eq!(read.span.file_id, 1);
    assert_eq!(
        panel[read.span.start..read.span.start + read.span.len].trim(),
        r#""{counter + player.hp}""#
    );
    let writes: Vec<_> = manifest
        .write_paths
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(
        writes,
        ["widgets::counter", "widgets::total", "widgets::counter"]
    );
    let assets: Vec<_> = manifest
        .assets
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(
        assets,
        [
            "ui/panels/panel.fret",
            "ui/panels/type.otf",
            "ui/panels/fonts/ui.otf",
            "ui/panels/icons/hp.png",
            "@core/icons/gold.png",
            "ui/panels/sounds/click.ogg"
        ]
    );
    let mut store = DataStore::new();
    let hp = store.key::<i32>("player.hp");
    store.set_typed(hp, 7);
    let mut tree = UiTree::new();
    let namespace = MountId("mod.hud".into());
    let mount =
        mount_blueprint(&mut tree, &mut store, ui, "widgets::Card", Some(namespace)).unwrap();
    let [title, input, panel] = tree.children(mount.root()).try_into().unwrap();
    let total = store.find_path("mod.hud.widgets::total").unwrap();
    assert_eq!(store.get(total), Some(&UiValue::I64(8)));
    assert_eq!(store.origin(total), Some(PathOrigin::Local));
    assert_eq!(tree.kind(input), Some(&NodeKind::Text("1".into())));
    assert_eq!(
        tree.style(panel).unwrap().background,
        Color::from_srgb8(255, 0, 0, 255)
    );
    let cue = mount.style_declarations(title, "cue-click").next().unwrap();
    assert_eq!(cue[0].as_str(), Some("ui/panels/sounds/click.ogg"));
}
