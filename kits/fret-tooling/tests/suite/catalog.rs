use fret_data::schema::{DescriptorCatalog, PortPhase, TagDescriptor};
use fret_tooling::{
    ProjectSchema, project_symbol_docs,
    {
        catalog::{
            ProjectCatalog, TagResolveError, TagScope, canonical_descriptor_property,
            load_descriptor_catalog_json, merge_descriptor_catalogs, presence_port,
            standard_descriptor_catalog,
        },
        docs::{minimal_skin, symbol_docs},
    },
};

#[test]
fn project_catalog_accepts_manifest_references_and_an_explicit_override() {
    use fret_tooling::catalog::ProjectCatalog;
    use std::{io, path::Path};

    let manifest = r#"[package]
name = "catalog_fixture"
version = "1.0.0"
role = "app"
entry = "src/main.fret"
[controls]
catalog = "controls/scrubber.fret-controls.json"
"#;
    assert_eq!(
        fret_tooling::project::read_manifest(manifest)
            .unwrap()
            .controls
            .unwrap()
            .catalog,
        "controls/scrubber.fret-controls.json",
    );
    let load = |explicit: Option<&Path>| {
        ProjectCatalog::load(
            Some(Path::new("project/fret.toml")),
            explicit,
            |path| match path.to_str().unwrap() {
                "project/fret.toml" => Ok(manifest.to_owned()),
                "project/controls/scrubber.fret-controls.json" => Ok(scrubber_json().to_owned()),
                "replacement.json" => Ok(scrubber_json().replace("Scrubber", "JogDial")),
                _ => Err(io::ErrorKind::NotFound.into()),
            },
        )
    };
    let catalog = load(None).unwrap();
    assert!(catalog.descriptors().get("timeline", "Scrubber").is_some());
    assert_eq!(
        TagScope::default()
            .resolve(catalog.descriptors(), "headless::Scrubber")
            .unwrap()
            .unwrap()
            .key,
        "Scrubber"
    );
    let replacement = load(Some(Path::new("replacement.json"))).unwrap();
    assert!(
        replacement
            .descriptors()
            .get("timeline", "Scrubber")
            .is_none()
    );
    assert!(
        replacement
            .descriptors()
            .get("timeline", "JogDial")
            .is_some()
    );
    assert!(
        replacement
            .tags()
            .iter()
            .any(|tag| tag.tag == "base_button")
    );
}

#[test]
fn project_schema_keeps_the_exact_authoring_descriptor() {
    use fret_tooling::catalog::ProjectCatalog;
    use serde_json::{Value, json};
    use std::path::Path;

    let source = scrubber_json()
        .replace(
            r#""port":"visibility","forward":true"#,
            r#""port":"visibility","forward":true,"aliases":["shown"]"#,
        )
        .replace(
            r#""properties": ["#,
            r#""properties": [{"key":"samples","type":"List<Number>","nullable":true,"modes":["fixed"],"forward":false,"default":[0.25,0.75],"effects":["control"]},"#,
        );
    let project = ProjectCatalog::load(None, Some(Path::new("controls.json")), |_| {
        Ok(source.clone())
    })
    .unwrap();
    let schema = ProjectSchema::with_catalog(project.tags(), project.descriptors());
    let descriptor = project.descriptors().get("timeline", "Scrubber").unwrap();
    let wire: Value = serde_json::from_str(&schema.to_json().unwrap()).unwrap();
    let tag = wire["tags"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tag| tag["package"] == "timeline" && tag["name"] == "Scrubber")
        .unwrap();
    assert_eq!(tag["digest"], descriptor.digest());
    let prop = |name: &str| {
        tag["properties"]
            .as_array()
            .unwrap()
            .iter()
            .find(|prop| prop["name"] == name)
            .unwrap()
    };
    let samples = prop("samples");
    assert_eq!(samples["type"], "List<Number>");
    assert_eq!(samples["kind"], samples["type"]);
    assert_eq!(samples["nullable"], true);
    assert_eq!(samples["modes"], json!(["fixed"]));
    assert_eq!(samples["default"], json!([0.25, 0.75]));
    assert_eq!(prop("visible")["aliases"], json!(["shown"]));
    assert_eq!(
        project_symbol_docs(&schema, "timeline::Scrubber.shown", project.tags()).as_deref(),
        Some("visible (Bool)\n"),
    );
}

#[test]
fn project_catalog_rejects_malformed_content_and_controller_collisions() {
    use fret_tooling::catalog::ProjectCatalog;
    use std::path::Path;

    let path = Path::new("catalog.json");
    for (contents, expected) in [
        ("[false]".to_owned(), "invalid"),
        (
            scrubber_json().replace("Scrubber", "Button"),
            "conflicts with runtime registration",
        ),
    ] {
        let error = ProjectCatalog::load(None, Some(path), |_| Ok(contents.clone())).unwrap_err();
        assert_eq!(error.path, path);
        assert!(error.message.contains(expected), "{error}");
    }
}

#[test]
fn catalog_snapshots_preserve_types_and_survive_many_hot_edits() {
    use fret_data::schema::{PropertyCoercion, PropertyCoercionDescriptor};
    use std::path::Path;

    let mut contract = scrubber();
    let mut property = contract.properties[1].clone();
    for (key, kind) in [
        ("custom-label", "String"),
        ("dial_rotation", "Angle"),
        ("settle", "Duration"),
        ("settle_ms", "Number"),
        ("glyph", "Asset"),
        ("increment", "Increment"),
    ] {
        property.key = key.into();
        property.kind = kind.into();
        contract.properties.push(property.clone());
    }
    let variant = serde_json::json!({
        "id": "Increment", "kind": "enum", "cases": [{"name": "fine"}, {"name": "coarse"}]
    });
    contract
        .variants
        .push(serde_json::from_value(variant).unwrap());
    let event = serde_json::json!({
        "key": "commit", "owner": "root", "payload": {"kind": "fields", "fields": [
            {"name": "value", "type": "Number", "nullable": false},
            {"name": "from_drag", "type": "Bool", "nullable": false}
        ]}
    });
    contract.events.push(serde_json::from_value(event).unwrap());
    contract
        .property_coercions
        .push(PropertyCoercionDescriptor {
            property: "settle".into(),
            runtime: "settle_ms".into(),
            conversion: PropertyCoercion::DurationToMs,
        });

    let project = |contract: &TagDescriptor| {
        ProjectCatalog::load(None, Some(Path::new("controls.json")), |_| {
            Ok(contract.canonical_json())
        })
        .unwrap()
    };
    let original = project(&contract);
    let descriptor = original.descriptors().get("timeline", "Scrubber").unwrap();
    assert_eq!(
        descriptor
            .properties
            .iter()
            .find(|prop| prop.key == "custom-label")
            .unwrap()
            .kind,
        "String"
    );
    let mut changed = contract.clone();
    for index in 0..1025 {
        changed.key = format!("Scrubber{index}");
        let edited = project(&changed);
        let reloaded = edited.descriptors().get("timeline", &changed.key).unwrap();
        assert_eq!(reloaded.canonical_json(), changed.canonical_json());
        assert!(
            edited
                .descriptors()
                .get("timeline", &changed.key.to_ascii_lowercase())
                .is_none()
        );
        assert!(edited.descriptors().get("timeline", "Scrubber").is_none());
    }
    assert_eq!(descriptor.key, "Scrubber");
    assert_eq!(descriptor.canonical_json(), contract.canonical_json());
}

fn scrubber_json() -> &'static str {
    include_str!("../fixtures/scrubber.json")
}

fn scrubber() -> TagDescriptor {
    TagDescriptor::from_json(scrubber_json()).unwrap()
}

#[test]
fn standard_catalog_covers_all_tags_and_keeps_runtime_contracts() {
    let catalog = standard_descriptor_catalog();
    let scope = TagScope::default();
    for spec in ProjectCatalog::default().tags() {
        let tag = scope.resolve(&catalog, spec.tag).unwrap().unwrap();
        if let Some(expected) = spec.authoring_descriptor() {
            assert_eq!(tag, &expected);
            catalog.validate_runtime(spec, &tag.package).unwrap();
        }
    }
    for tag in catalog.iter().chain(std::iter::once(&scrubber())) {
        let skin = minimal_skin(tag).unwrap_or_else(|error| panic!("{}: {error}", tag.key));
        assert!(fret_syntax::parse(&skin).is_ok(), "{}: {skin}", tag.key);
    }
    assert_eq!(
        scope
            .resolve(&catalog, "render_slot")
            .unwrap()
            .unwrap()
            .package,
        "fret-data"
    );
    assert!(scope.resolve(&catalog, "render-slot").unwrap().is_none());
    assert!(scope.resolve(&catalog, "box").unwrap().is_some());
    let encoded = serde_json::to_string(&catalog).unwrap();
    assert_eq!(load_descriptor_catalog_json(&encoded).unwrap(), catalog);
}

#[test]
fn external_entries_in_a_standard_package_need_an_explicit_import() {
    let external =
        load_descriptor_catalog_json(&scrubber_json().replace("\"timeline\"", "\"fret-table\""))
            .unwrap();
    let merged = merge_descriptor_catalogs([&standard_descriptor_catalog(), &external]).unwrap();
    let mut scope = TagScope::default();
    assert!(scope.resolve(&merged, "Scrubber").unwrap().is_none());
    scope.imports.push("fret-table".into());
    assert_eq!(
        scope.resolve(&merged, "Scrubber").unwrap().unwrap().package,
        "fret-table"
    );
}

#[test]
fn public_one_part_cannot_refer_to_a_conditional_private_part() {
    let mut tag = scrubber();
    tag.parts[0].required_when = Some("marker".into());
    tag.public_parts
        .push(fret_data::schema::PublicPartDescriptor {
            key: "bar".into(),
            part: "track".into(),
            cardinality: fret_data::schema::PublicCardinality::One,
            style_groups: Default::default(),
        });
    assert!(
        load_descriptor_catalog_json(&serde_json::to_string(&tag).unwrap())
            .unwrap_err()
            .to_string()
            .contains("invalid public part cardinality")
    );
    tag.public_parts[0].cardinality = fret_data::schema::PublicCardinality::Optional;
    assert!(load_descriptor_catalog_json(&serde_json::to_string(&tag).unwrap()).is_ok());
}

#[test]
fn generated_skin_rejects_a_required_key_unavailable_on_part_nodes() {
    let source = scrubber_json().replace("item-key", "row-id");
    let mut tag = TagDescriptor::from_json(&source).unwrap();
    tag.parts[1].min = 1;
    assert!(
        minimal_skin(&tag)
            .unwrap_err()
            .to_string()
            .contains("row-id")
    );
}

#[test]
fn external_forms_keep_the_shared_canonical_bytes_and_digest() {
    let descriptor = scrubber();
    let digest = descriptor.digest();
    assert_eq!(
        digest,
        "7abb59692ccbc7c8b67f1cd4f0f68fc764149d0a59fc4614168f23d2beddd16b"
    );
    let object = scrubber_json();
    let locked = format!(r#"{{"descriptor":{object},"digest":"{digest}"}}"#);
    let map = format!(r#"{{"timeline::Scrubber":{locked}}}"#);
    for input in [
        object.into(),
        format!("[{object}]"),
        locked.clone(),
        map.clone(),
        format!(r#"{{"schema":1,"descriptors":[{locked}]}}"#),
        format!(r#"{{"schema":1,"descriptors":{map}}}"#),
    ] {
        let catalog = load_descriptor_catalog_json(&input).unwrap();
        let loaded = catalog.get("timeline", "Scrubber").unwrap();
        assert_eq!(loaded.canonical_json(), descriptor.canonical_json());
        assert_eq!(loaded.digest(), digest);
    }
    let numeric = object.replace(
        r#""properties": ["#,
        r#""properties": [{"key":"precision-test","type":"List<Number>","nullable":false,"modes":["fixed"],"forward":false,"effects":["control"],"default":[333333333.3333333,0.5]},"#,
    );
    let catalog = load_descriptor_catalog_json(&format!("[{numeric}]")).unwrap();
    assert!(
        catalog
            .get("timeline", "Scrubber")
            .unwrap()
            .canonical_json()
            .contains(r#""default":[333333333.3333333,0.5]"#)
    );
}

#[test]
fn external_loader_rejects_bad_envelopes_and_duplicate_ids() {
    let object = scrubber_json();
    for input in [
        format!("[{object},{object}]"),
        format!("[{object},]"),
        format!("[{object}] false"),
        format!(r#"{{"other::Scrubber":{object}}}"#),
        format!(r#"{{"timeline::Scrubber":{object},"timeline::Scru\u0062ber":{object}}}"#),
        format!(r#"{{"schema":2,"descriptors":[{object}]}}"#),
        format!(r#"{{"schema":1,"schema":1,"descriptors":[{object}]}}"#),
        format!(r#"{{"schema":1,"descriptors":[{object}],"extra":true}}"#),
        format!(r#"{{"descriptor":{object},"digest":"{}"}}"#, "0".repeat(64)),
        format!(r#"{{"descriptor":{object}}}"#),
    ] {
        assert!(load_descriptor_catalog_json(&input).is_err(), "{input}");
    }
    let external = load_descriptor_catalog_json(object).unwrap();
    assert!(merge_descriptor_catalogs([&external, &external]).is_err());
    let builtin = standard_descriptor_catalog();
    let merged = merge_descriptor_catalogs([&builtin, &external]).unwrap();
    assert_eq!(merged.iter().count(), builtin.iter().count() + 1);
}

#[test]
fn external_loader_rejects_invalid_descriptor_contracts() {
    let object = scrubber_json();
    for (old, new) in [
        (r#""schema": 1"#, r#""schema": 2"#),
        (r#""schema": 1"#, r#""schema": 1,"extra":true"#),
        (r#""routed-input""#, r#""unknown-capability""#),
        (r#""port":"visibility""#, r#""port":"other""#),
        (r#""commit":["change"]"#, r#""commit":[]"#),
        (r#""min":1,"max":1"#, r#""min":2,"max":1"#),
        (r#""pair":"marker""#, r#""pair":"track""#),
        (r#""owner":"root""#, r#""owner":"missing""#),
        (r#""source":"track""#, r#""source":"missing""#),
        (
            r#""source":"track""#,
            r#""source":"track","source":"track""#,
        ),
        (
            r#""type":"Bool","nullable":false}}"#,
            r#""type":"String","nullable":false}}"#,
        ),
    ] {
        assert!(object.contains(old), "missing fixture text {old}");
        let invalid = object.replace(old, new);
        assert!(
            load_descriptor_catalog_json(&format!("[{invalid}]")).is_err(),
            "{new}"
        );
    }
    let placement = |id: &str, parent: &str| {
        (
            format!(r#""id":"{id}","placement":"descendant""#),
            format!(r#""id":"{id}","placement":"descendant-of","parent":"{parent}""#),
        )
    };
    let (track, under_marker) = placement("track", "marker");
    let (marker, under_track) = placement("marker", "track");
    let cyclic = object
        .replace(&track, &under_marker)
        .replace(&marker, &under_track);
    assert!(TagDescriptor::from_json(&cyclic).is_err());
    assert!(load_descriptor_catalog_json(&cyclic).is_err());
}

#[test]
fn tag_resolution_uses_aliases_local_package_unique_imports_then_builtin() {
    let mut external = DescriptorCatalog::default();
    for package in ["local", "other", "timeline"] {
        let mut descriptor = scrubber();
        descriptor.package = package.into();
        descriptor.key = "slider".into();
        external.register(descriptor).unwrap();
    }
    let catalog = merge_descriptor_catalogs([&standard_descriptor_catalog(), &external]).unwrap();
    let mut scope = TagScope {
        package: "local".into(),
        aliases: [("tools".into(), "timeline".into())].into(),
        imports: vec!["other".into(), "other".into()],
        ..Default::default()
    };
    assert_eq!(
        scope.resolve(&catalog, "slider").unwrap().unwrap().package,
        "local"
    );
    assert_eq!(
        scope
            .resolve(&catalog, "tools::slider")
            .unwrap()
            .unwrap()
            .package,
        "timeline"
    );
    assert!(
        scope
            .resolve(&catalog, "timeline::slider")
            .unwrap()
            .is_none()
    );
    assert!(scope.resolve(&catalog, "tools::button").unwrap().is_none());
    scope.package.clear();
    assert_eq!(
        scope.resolve(&catalog, "slider").unwrap().unwrap().package,
        "other"
    );
    scope.imports.push("timeline".into());
    assert_eq!(
        scope.resolve(&catalog, "slider").unwrap_err(),
        TagResolveError::Ambiguous {
            name: "slider".into(),
            packages: vec!["other".into(), "timeline".into()]
        }
    );
    scope.imports.clear();
    assert_eq!(
        scope.resolve(&catalog, "slider").unwrap().unwrap().package,
        "fret-base"
    );
}

#[test]
fn scrubber_docs_and_skin_are_driven_by_the_descriptor() {
    let object = scrubber_json().replace(
        r#""port":"visibility","forward":true"#,
        r#""port":"visibility","forward":true,"aliases":["shown"]"#,
    );
    let catalog = load_descriptor_catalog_json(&object).unwrap();
    let tag = catalog.get("timeline", "Scrubber").unwrap();
    assert_eq!(
        canonical_descriptor_property(tag, "shown").unwrap().key,
        "visible"
    );
    assert_eq!(canonical_descriptor_property(tag, "bg").unwrap().key, "bg");
    assert_eq!(presence_port(tag).unwrap().phase, PortPhase::Presence);
    let skin = minimal_skin(tag).unwrap();
    assert!(skin.contains("default_visible: true"));
    assert!(skin.contains("col as part track"));
    assert!(!skin.contains("as part marker"));
    assert!(fret_syntax::parse(&skin).is_ok());
    let docs = symbol_docs(tag);
    for item in [
        "timeline::Scrubber",
        "visibility` - Presence",
        "visibility_change",
        "scrubbing",
        "marker-label",
        "Owner `track`",
        "shown",
        &tag.digest(),
        &skin,
    ] {
        assert!(docs.contains(item), "{item}");
    }
    let mut ordinary = tag.clone();
    ordinary.ports[0].phase = PortPhase::Value;
    assert!(
        !minimal_skin(&ordinary)
            .unwrap()
            .contains("default_visible: true")
    );
}

#[test]
fn skin_places_mandatory_children_and_reproduces_matching_part_keys() {
    let mut descriptor = scrubber();
    descriptor.parts[1].placement = fret_data::schema::Placement::DescendantOf;
    descriptor.parts[1].parent = Some("track".into());
    descriptor.parts[1].min = 2;
    let skin = minimal_skin(&descriptor).unwrap();
    assert!(skin.contains(
        "        col as part track {\n            col(item_key: \"part-0\") as part marker"
    ));
    assert_eq!(skin.matches("as part marker_label").count(), 2);
    assert_eq!(skin.matches(r#"item_key: "part-0""#).count(), 2);
    assert_eq!(skin.matches(r#"item_key: "part-1""#).count(), 2);
    assert!(fret_syntax::parse(&skin).is_ok());
}
