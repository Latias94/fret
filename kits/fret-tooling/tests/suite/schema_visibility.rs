use fret_data::asset::{
    AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint,
};
use fret_tooling::ProjectSchema;
use serde_json::{Value, json};

#[test]
fn project_schema_uses_the_effective_symbols_for_each_root() {
    let mut roots = PackageRoots::new();
    roots.insert("@example/widgets").unwrap();
    roots.insert("@example/app").unwrap();
    let mut provider = MemoryAssetProvider::new(roots);
    for (uri, source) in [
        (
            "@example/widgets/surface.fret",
            r#"@fret(1)
export template Panel { Inner; }
export template Spare { box; }
export struct Options<T> { value: T }
export type Count = Int
export const size: Int = 2
export fn identity<T>(value: T) -> T = value
export context level: Int = 0
export theme day {}
export keyframes appear { to { opacity: 1 } }
export(package) template Inner { box; }
export(package) enum Detail { One, Two }
export(package) const local_size: Int = 3
export(package) fn local_identity<T>(value: T) -> T = value
export(package) context local_level: Int = 1
export(package) theme night {}
export(package) keyframes disappear { to { opacity: 0 } }
template Hidden { box; }
type SecretType = Bool
"#,
        ),
        (
            "@example/widgets/main.fret",
            r#"@fret(1)
import { Inner as View, Detail as State, local_size as amount, local_identity as echo, local_level as depth, night as dark, disappear as hide } from "surface.fret"
template Main { View; }
"#,
        ),
        (
            "@example/app/main.fret",
            r#"@fret(1)
import { Panel as Card, Options as PropsForCard, Count, size as amount, identity as echo, level as depth, day as light, appear as show } from "@example/widgets/surface.fret"
template Main { Card; }
"#,
        ),
        (
            "@example/app/broad.fret",
            r#"@fret(1)
import "@example/widgets/surface.fret" as widgets
template Main { widgets::Panel; }
"#,
        ),
    ] {
        provider
            .insert(uri, AssetBytes::Static(source.as_bytes()))
            .unwrap();
    }

    for (uri, templates, types, constant, function, context, theme, keyframes) in [
        (
            "@example/widgets/main.fret",
            vec!["Main", "View"],
            vec!["State"],
            "amount",
            "echo",
            "depth",
            "dark",
            "hide",
        ),
        (
            "@example/app/main.fret",
            vec!["Card", "Main"],
            vec!["Count", "PropsForCard"],
            "amount",
            "echo",
            "depth",
            "light",
            "show",
        ),
        (
            "@example/app/broad.fret",
            vec!["Main", "widgets::Panel", "widgets::Spare"],
            vec!["widgets::Count", "widgets::Options"],
            "widgets::size",
            "widgets::identity",
            "widgets::level",
            "widgets::day",
            "widgets::appear",
        ),
    ] {
        let uri = AssetUri::new(uri).unwrap();
        let LoadOutcome::Ready(blueprint) = load_blueprint(&mut provider, &uri).unwrap() else {
            panic!("all sources are in memory");
        };
        let compiled = blueprint.clone().compile(&[]).unwrap();
        let mut schema = ProjectSchema::new(&[]);
        schema.add(&blueprint, &compiled.manifest_all().unwrap());
        let json: Value = serde_json::from_str(&schema.to_json().unwrap()).unwrap();
        for (group, expected) in [
            ("templates", templates),
            ("types", types),
            ("constants", vec![constant]),
            ("functions", vec![function]),
            ("contexts", vec![context]),
            ("themes", vec![theme]),
            ("keyframes", vec![keyframes]),
        ] {
            let names: Vec<_> = json[group]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["name"].as_str().unwrap())
                .collect();
            assert_eq!(names, expected, "{uri}: {group}");
        }
        assert_eq!(
            json["themes"][0]["source_uri"],
            "@example/widgets/surface.fret"
        );
        let visibility = if uri.as_str() == "@example/widgets/main.fret" {
            "package"
        } else {
            "public"
        };
        for group in ["constants", "functions", "contexts", "themes", "keyframes"] {
            assert_eq!(json[group][0]["visibility"], visibility, "{uri}: {group}");
        }
    }
}

#[test]
fn package_reexports_cap_the_visibility_of_public_declarations() {
    let mut roots = PackageRoots::new();
    roots.insert("@example/widgets").unwrap();
    roots.insert("@example/app").unwrap();
    let mut provider = MemoryAssetProvider::new(roots);
    for (uri, source) in [
        (
            "@example/widgets/surface.fret",
            r#"@fret(1)
export template Panel { box; }
export struct Options { value: Int }
export const size: Int = 2
export theme day {}
"#,
        ),
        (
            "@example/widgets/index.fret",
            r#"@fret(1)
export(package) import { Panel as Card, Options as Props, size as count } from "surface.fret"
export import { day } from "surface.fret"
"#,
        ),
        (
            "@example/widgets/main.fret",
            r#"@fret(1)
import "index.fret" as widgets
template Main { widgets::Card; }
"#,
        ),
        (
            "@example/app/main.fret",
            r#"@fret(1)
import "@example/widgets/index.fret" as widgets
template Main { box; }
"#,
        ),
    ] {
        provider
            .insert(uri, AssetBytes::Static(source.as_bytes()))
            .unwrap();
    }
    for (uri, prefix, package_visible) in [
        ("@example/widgets/index.fret", "", true),
        ("@example/widgets/main.fret", "widgets::", true),
        ("@example/app/main.fret", "widgets::", false),
    ] {
        let LoadOutcome::Ready(blueprint) =
            load_blueprint(&mut provider, &AssetUri::new(uri).unwrap()).unwrap()
        else {
            panic!("all sources are in memory");
        };
        let compiled = blueprint.clone().compile(&[]).unwrap();
        let mut schema = ProjectSchema::new(&[]);
        schema.add(&blueprint, &compiled.manifest_all().unwrap());
        let json: Value = serde_json::from_str(&schema.to_json().unwrap()).unwrap();
        for (group, name) in [
            ("templates", "Card"),
            ("types", "Props"),
            ("constants", "count"),
        ] {
            let name = format!("{prefix}{name}");
            let binding = json[group]
                .as_array()
                .into_iter()
                .flatten()
                .find(|entry| entry["name"] == name);
            assert_eq!(
                binding.map(|entry| &entry["visibility"]),
                package_visible.then_some(&json!("package")),
                "{uri}: {name}"
            );
        }
        assert_eq!(json["themes"][0]["name"], format!("{prefix}day"));
        assert_eq!(json["themes"][0]["visibility"], "public");
    }
}

#[test]
fn enum_members_keep_all_three_payload_shapes() {
    let blueprint = fret_data::parse_blueprint(
        r#"@fret(1)
export enum Sample { Empty, Positional(Int), Named(value: Int, label: String?) }
template Main { box; }
"#,
    )
    .unwrap();
    let compiled = blueprint.clone().compile(&[]).unwrap();
    let mut schema = ProjectSchema::new(&[]);
    schema.add(&blueprint, &compiled.manifest_all().unwrap());
    let json: Value = serde_json::from_str(&schema.to_json().unwrap()).unwrap();
    assert_eq!(
        json["types"][0]["members"],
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
