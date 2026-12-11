use fret_data::asset::{
    AssetBytes, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint,
};
use fret_tooling::ProjectSchema;
use serde_json::{Value, json};

fn provider(sources: &[(&str, &'static str)]) -> MemoryAssetProvider {
    let mut roots = PackageRoots::new();
    roots.insert("@example/widgets").unwrap();
    let mut provider = MemoryAssetProvider::new(roots);
    for (uri, source) in sources {
        provider
            .insert(uri, AssetBytes::Static(source.as_bytes()))
            .unwrap();
    }
    provider
}

fn schema_for_root(provider: &mut MemoryAssetProvider, root: &str) -> Value {
    let uri = PackageRoots::new().resolve(root).unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(provider, &uri).unwrap() else {
        panic!("all sources are in memory");
    };
    let compiled = blueprint.clone().compile(&[]).unwrap();
    let mut schema = ProjectSchema::new(&[]);
    schema.add(&blueprint, &compiled.manifest_all().unwrap());
    serde_json::from_str(&schema.to_json().unwrap()).unwrap()
}

#[test]
fn project_schema_uses_the_effective_symbols_for_each_root() {
    let mut provider = provider(&[
        (
            "@example/widgets/surface.fret",
            r#"@fret(1)
export component Panel() { Inner() }
export component Spare() { frame }
export struct Options<T> { value: T }
export type Count = Int
export const size: Int = 2
export fn identity<T>(value: T) -> T = value
export context level: Int = 0
export tokens Palette { surface: Color = #fff }
export theme day for Palette {}
export keyframes appear { to { opacity: 1 } }
export(package) component Inner() { frame }
export(package) enum Detail { One, Two }
export(package) const local_size: Int = 3
export(package) fn local_identity<T>(value: T) -> T = value
export(package) context local_level: Int = 1
export(package) theme night for Palette {}
export(package) keyframes disappear { to { opacity: 0 } }
component Hidden() { frame }
type HiddenType = Bool
"#,
        ),
        (
            "@example/widgets/package.fret",
            r#"@fret(1)
import { Inner as View, Detail as State, local_size as amount, local_identity as echo, local_level as depth, night as dark, disappear as hide } from "./surface.fret"
export component Main() { View() }
"#,
        ),
        (
            "@example/widgets/selected.fret",
            r#"@fret(1)
import { Panel as Card, Options as PropsForCard, Count, size as amount, identity as echo, level as depth, day as light, appear as show } from "./surface.fret"
export component Main() { Card() }
"#,
        ),
        (
            "@example/widgets/broad.fret",
            r#"@fret(1)
import "./surface.fret" as widgets
export component Main() { widgets::Panel() }
"#,
        ),
    ]);

    for (uri, components, types, helpers, visibility) in [
        (
            "@example/widgets/package.fret",
            vec!["Main", "View"],
            vec!["State"],
            ["amount", "echo", "depth", "dark", "hide"],
            "package",
        ),
        (
            "@example/widgets/selected.fret",
            vec!["Card", "Main"],
            vec!["Count", "PropsForCard"],
            ["amount", "echo", "depth", "light", "show"],
            "public",
        ),
        (
            "@example/widgets/broad.fret",
            vec!["Main", "widgets::Inner", "widgets::Panel", "widgets::Spare"],
            vec!["widgets::Count", "widgets::Detail", "widgets::Options"],
            [
                "widgets::size",
                "widgets::identity",
                "widgets::level",
                "widgets::day",
                "widgets::appear",
            ],
            "public",
        ),
    ] {
        let schema = schema_for_root(&mut provider, uri);
        for (group, expected) in [("components", components), ("types", types)] {
            let names: Vec<_> = schema[group]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["name"].as_str().unwrap())
                .collect();
            assert_eq!(names, expected, "{uri}: {group}");
        }
        for (group, name) in ["constants", "functions", "contexts", "themes", "keyframes"]
            .into_iter()
            .zip(helpers)
        {
            let entry = schema[group]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["name"] == name)
                .unwrap();
            assert_eq!(entry["source_uri"], "@example/widgets/surface.fret");
            assert_eq!(entry["visibility"], visibility, "{uri}: {group}");
        }
    }
}

#[test]
fn package_reexports_cap_the_visibility_of_public_declarations() {
    let mut provider = provider(&[
        (
            "@example/widgets/surface.fret",
            r#"@fret(1)
export component Panel() { frame }
export struct Options { value: Int }
export const size: Int = 2
export tokens Palette { surface: Color = #fff }
export theme day for Palette {}
"#,
        ),
        (
            "@example/widgets/index.fret",
            r#"@fret(1)
export(package) { Panel as Card, Options as Props, size as count } from "./surface.fret"
export { day } from "./surface.fret"
export component Main() { frame }
"#,
        ),
        (
            "@example/widgets/main.fret",
            r#"@fret(1)
import "./index.fret" as widgets
export component Main() { widgets::Card() }
"#,
        ),
    ]);
    for (uri, prefix) in [
        ("@example/widgets/index.fret", ""),
        ("@example/widgets/main.fret", "widgets::"),
    ] {
        let schema = schema_for_root(&mut provider, uri);
        for (group, name) in [
            ("components", "Card"),
            ("types", "Props"),
            ("constants", "count"),
        ] {
            let name = format!("{prefix}{name}");
            let binding = schema[group]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["name"] == name)
                .unwrap();
            assert_eq!(binding["visibility"], "package", "{uri}: {name}");
        }
        assert_eq!(schema["themes"][0]["name"], format!("{prefix}day"));
        assert_eq!(schema["themes"][0]["visibility"], "public");
    }
}

#[test]
fn library_source_keeps_type_members_themes_and_skin_recipes_without_an_app() {
    let uri = "@example/widgets/src/library.fret";
    let mut schema = ProjectSchema::new(&[]);
    schema
        .add_source(
            uri,
            r#"@fret(1)
export enum Sample { Empty, Positional(Int), Named(value: Int, label: String?) }
export tokens Palette as palette { surface: Color = #fff }
export theme night for Palette { surface = #111 }
export skin PanelSkin(enabled: Bool = true) {
    bg: $palette.surface
    part caption { when enabled { opacity: 0.75 } }
}
export component Panel() { frame }
"#,
        )
        .unwrap();
    let schema: Value = serde_json::from_str(&schema.to_json().unwrap()).unwrap();
    assert_eq!(schema["components"][0]["name"], "Panel");
    assert_eq!(schema["components"][0]["source_uri"], uri);
    assert_eq!(schema["skins"][0]["params"][0]["type"], "Bool");
    assert_eq!(schema["skins"][0]["recipe"][1]["part"], "caption");
    assert_eq!(schema["themes"][0]["schema"], "Palette");
    for spelling in ["$Palette.surface", "$palette.surface"] {
        let entry = schema["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == spelling)
            .unwrap();
        assert_eq!(entry["themes"], json!(["night"]));
        assert_eq!(entry["declarations"][0]["type"], "Color");
        assert_eq!(entry["declarations"][1]["value"]["value"], "#111");
    }
    assert_eq!(
        schema["types"][0]["members"],
        json!([
            {"name": "Empty", "type": null, "default": null},
            {"name": "Positional", "type": "Int", "default": null},
            {"name": "Named", "type": null, "default": null, "fields": [
                {"name": "value", "type": "Int"},
                {"name": "label", "type": "String?"}
            ]}
        ])
    );
}
