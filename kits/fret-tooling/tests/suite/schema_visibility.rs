use std::path::Path;

use fret_data::asset::{
    AssetBytes, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint,
};
use fret_tooling::{
    ProjectSchema,
    project::{MemoryPackageFs, compile_project},
};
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
fn schema_resolves_cross_package_reexports_and_merges_same_origin_bindings() {
    let mut files = MemoryPackageFs::new();
    files.insert_text(
        "app/fret.toml",
        "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n\
         [dependencies]\n'@example/widgets' = { path = '../widgets' }\n",
    );
    files.insert_text(
        "widgets/fret.toml",
        "[package]\nname = '@example/widgets'\nversion = '1.0.0'\nrole = 'library'\n\
         [exports]\n'.' = 'src/index.fret'\n",
    );
    files.insert_text(
        "widgets/src/index.fret",
        r#"@fret(1)
export component Card() {
    row as export part surface: Skin<Paint> {
        slot editor(label: "Edit") { frame }
    }
}
"#,
    );
    files.insert_text(
        "app/src/main.fret",
        r#"@fret(1)
import { PackageCard, PublicCard } from "./forward.fret"
export component App() { row { PackageCard(); PublicCard() } }
"#,
    );

    let private = r#"import { Card as PublicCard } from "@example/widgets""#;
    let public = r#"export { Card as PublicCard } from "@example/widgets""#;
    for (first, second) in [(private, public), (public, private)] {
        files.insert_text(
            "app/src/forward.fret",
            format!(
                "@fret(1)\nexport(package) {{ Card as PackageCard }} from \"@example/widgets\"\n{first}\n{second}\n"
            ),
        );
        let project =
            compile_project(&files, Path::new("app"), |path| path.display().to_string()).unwrap();
        assert!(project.diagnostics.is_empty(), "{:#?}", project.diagnostics);
        let blueprint = project.blueprint().unwrap().unwrap();
        let manifest = blueprint.compile(&[]).unwrap().manifest_all().unwrap();
        let mut schema = ProjectSchema::new(&[]);
        schema.add_project(&project, Some(&manifest)).unwrap();
        let schema: Value = serde_json::from_str(&schema.to_json().unwrap()).unwrap();
        let components = schema["components"].as_array().unwrap();
        for (name, visibility) in [("PackageCard", "package"), ("PublicCard", "public")] {
            let card = components
                .iter()
                .find(|entry| entry["name"] == name)
                .unwrap_or_else(|| panic!("{first}: missing {name}"));
            assert_eq!(card["visibility"], visibility);
            assert_eq!(card["source_uri"], "@example/widgets/src/index.fret");
            assert_eq!(
                card["slot_signatures"],
                json!([{"name": "editor", "fields": [{"name": "label", "type": "String"}]}])
            );
            assert_eq!(
                card["part_contracts"],
                json!([{"name": "surface", "capability_mask": 2}])
            );
        }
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
export component Panel() {
    row as export part surface: Skin<Paint> {
        slot body(z_label: "Edit", a_count: 2)
    }
}
"#,
        )
        .unwrap();
    let schema: Value = serde_json::from_str(&schema.to_json().unwrap()).unwrap();
    assert_eq!(schema["components"][0]["name"], "Panel");
    assert_eq!(schema["components"][0]["source_uri"], uri);
    assert_eq!(
        schema["components"][0]["slot_signatures"],
        json!([{"name": "body", "fields": [
            {"name": "z_label", "type": "String"},
            {"name": "a_count", "type": "Int"}
        ]}])
    );
    assert_eq!(
        schema["components"][0]["part_contracts"],
        json!([{"name": "surface", "capability_mask": 2}])
    );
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

#[test]
fn schema_exports_ordered_slot_fields_and_inherited_part_masks() {
    let mut provider = provider(&[
        (
            "@example/widgets/base.fret",
            r#"@fret(1)
type Caption = String?
export component Field(caption: Caption = null) {
    row as export part surface: Skin<Paint, Typography> {
        slot body(z_caption: caption, a_count: 1 + 2)
    }
}
"#,
        ),
        (
            "@example/widgets/main.fret",
            r#"@fret(1)
import { Field as Editor } from "./base.fret"
export component Main() {
    Editor() { export part surface = surface }
}
"#,
        ),
    ]);
    let schema = schema_for_root(&mut provider, "@example/widgets/main.fret");
    let components = schema["components"].as_array().unwrap();
    let field = components
        .iter()
        .find(|entry| entry["name"] == "Editor")
        .unwrap();
    assert_eq!(field["slots"], json!(["body"]));
    assert_eq!(
        field["slot_signatures"],
        json!([{"name": "body", "fields": [
            {"name": "z_caption", "type": "String?"},
            {"name": "a_count", "type": "Int"}
        ]}])
    );
    let wrapper = components
        .iter()
        .find(|entry| entry["name"] == "Main")
        .unwrap();
    assert_eq!(wrapper["parts"], json!(["surface"]));
    assert_eq!(
        wrapper["part_contracts"],
        json!([{"name": "surface", "capability_mask": 10}])
    );
    assert_eq!(field["part_contracts"], wrapper["part_contracts"]);
}

#[test]
fn checked_library_schema_preserves_slot_types_across_packages() {
    let mut files = MemoryPackageFs::new();
    files.insert_text(
        "widgets/fret.toml",
        r#"
[package]
name = '@example/widgets'
version = '1.0.0'
role = 'library'
[exports]
'.' = 'src/index.fret'
[dependencies]
'@example/types' = { path = '../types' }
"#,
    );
    files.insert_text(
        "types/fret.toml",
        r#"
[package]
name = '@example/types'
version = '1.0.0'
role = 'library'
[exports]
'.' = 'src/index.fret'
"#,
    );
    files.insert_text(
        "types/src/index.fret",
        "@fret(1)\nexport type Count = Int\n",
    );
    files.insert_text(
        "widgets/src/index.fret",
        r#"@fret(1)
import { Editor as ImportedEditor } from "./editor.fret"
export(package) { Editor as InternalEditor } from "./editor.fret"
export { Editor as PublicEditor } from "./editor.fret"
"#,
    );
    files.insert_text(
        "widgets/src/editor.fret",
        r#"@fret(1)
import { Count } from "@example/types"
export component Editor(count: Count = 5) {
    row as export part surface {
        slot body(count: count, label: "edit")
    }
}
"#,
    );
    let project = compile_project(&files, Path::new("widgets"), |path| {
        path.display().to_string()
    })
    .unwrap();
    assert!(project.diagnostics.is_empty(), "{:?}", project.diagnostics);
    assert!(project.bundle.is_none());
    let mut schema = ProjectSchema::new(&[]);
    schema.add_project(&project, None).unwrap();
    let schema: Value = serde_json::from_str(&schema.to_json().unwrap()).unwrap();
    let [editor, alias] = schema["components"].as_array().unwrap().as_slice() else {
        panic!("{}", schema["components"]);
    };
    assert_eq!(editor["name"], "Editor");
    assert_eq!(editor["source_uri"], "src/editor.fret");
    assert_eq!(
        editor["slot_signatures"],
        json!([{"name": "body", "fields": [
            {"name": "count", "type": "Int"},
            {"name": "label", "type": "String"}
        ]}])
    );
    assert_eq!(
        editor["part_contracts"],
        json!([{"name": "surface", "capability_mask": 42}])
    );
    let mut forwarded = editor.clone();
    forwarded["name"] = "PublicEditor".into();
    assert_eq!(*alias, forwarded);
}

fn library_schema(source: &str) -> Value {
    let mut files = MemoryPackageFs::new();
    files.insert_text(
        "widgets/fret.toml",
        "[package]\nname = 'widgets'\nversion = '1.0.0'\nrole = 'library'\n[exports]\n'.' = 'src/index.fret'\n",
    );
    files.insert_text("widgets/src/index.fret", source);
    let project = compile_project(&files, Path::new("widgets"), |path| {
        path.display().to_string()
    })
    .unwrap();
    assert!(project.diagnostics.is_empty(), "{:#?}", project.diagnostics);
    let mut schema = ProjectSchema::new(&[]);
    schema.add_project(&project, None).unwrap();
    serde_json::from_str(&schema.to_json().unwrap()).unwrap()
}

#[test]
fn generic_slot_signatures_are_stable_across_library_instantiations() {
    let declaration = r#"@fret(1)
export component Field<T>(value: T, hint: T? = null) {
    row { slot editor(z_value: value, a_hint: hint) { frame } }
}
"#;
    let mut previous = None;
    for examples in [
        "",
        "component Example() { Field(value: 3) }",
        "component Example() { row { Field(value: 3); Field(value: \"Edit\") } }",
    ] {
        let schema = library_schema(&format!("{declaration}\n{examples}\n"));
        let field = schema["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == "Field")
            .unwrap();
        assert_eq!(
            field["slot_signatures"],
            json!([{"name": "editor", "fields": [
                {"name": "z_value", "type": "T"},
                {"name": "a_hint", "type": "T?"}
            ]}]),
            "{examples}"
        );
        if let Some(previous) = previous.replace(field.clone()) {
            assert_eq!(field, &previous);
        }
    }
}

#[test]
fn generic_slot_signatures_keep_fields_that_need_specialization() {
    let declaration = r#"@fret(1)
export component Field<T>(value: T) {
    row { slot editor(inverse: !value, original: value) { frame } }
}
"#;
    for usage in ["", "component Example() { Field(value: true) }"] {
        let schema = library_schema(&format!("{declaration}\n{usage}\n"));
        let field = schema["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == "Field")
            .unwrap();
        assert_eq!(
            field["slot_signatures"],
            json!([{"name": "editor", "fields": [
                {"name": "inverse", "type": "<unresolved>"},
                {"name": "original", "type": "T"}
            ]}]),
            "{usage}"
        );
    }
}

#[test]
fn slot_signatures_use_canonical_asset_ref_type_names() {
    let schema = library_schema(
        r#"@fret(1)
export component Gallery(
    icon: AssetRef<Icon>, image: AssetRef<Image>, cue: AssetRef<Cue>,
    font: AssetRef<Font>, cursor: AssetRef<Cursor>, optional_image: AssetRef<Image>?,
    icons: List<AssetRef<Icon>>,
) {
    row {
        slot resources(icon: icon, image: image, cue: cue, font: font, cursor: cursor,
            optional_image: optional_image, icons: icons) { frame }
    }
}
"#,
    );
    assert_eq!(
        schema["components"][0]["slot_signatures"],
        json!([{"name": "resources", "fields": [
            {"name": "icon", "type": "AssetRef<Icon>"},
            {"name": "image", "type": "AssetRef<Image>"},
            {"name": "cue", "type": "AssetRef<Cue>"},
            {"name": "font", "type": "AssetRef<Font>"},
            {"name": "cursor", "type": "AssetRef<Cursor>"},
            {"name": "optional_image", "type": "AssetRef<Image>?"},
            {"name": "icons", "type": "List<AssetRef<Icon>>"}
        ]}])
    );
}

#[test]
fn adapter_slot_signatures_preserve_element_types_and_outer_nullability() {
    let schema = library_schema(
        r#"@fret(1)
export struct RowA { label: String }
export struct RowB { count: Int }
export component Collection(a: VirtualAdapter<RowA>, b: VirtualAdapter<RowB>, optional: VirtualAdapter<RowA>?) {
    row { slot editor(z_first: a, b_second: b, a_optional: optional) { frame } }
}
"#,
    );
    assert_eq!(schema["components"][0]["name"], "Collection");
    assert_eq!(
        schema["components"][0]["slot_signatures"],
        json!([{"name": "editor", "fields": [
            {"name": "z_first", "type": "VirtualAdapter<widgets::RowA>"},
            {"name": "b_second", "type": "VirtualAdapter<widgets::RowB>"},
            {"name": "a_optional", "type": "VirtualAdapter<widgets::RowA>?"}
        ]}])
    );
}
