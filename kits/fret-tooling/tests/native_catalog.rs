use fret_data::schema::{DescriptorCatalog, PortPhase, TagDescriptor};
use fret_tooling::{
    native::{
        catalog::{
            TagResolveError, TagScope, canonical_descriptor_property, load_descriptor_catalog_json,
            merge_descriptor_catalogs, presence_port, standard_descriptor_catalog,
        },
        docs::{minimal_native_skin, native_symbol_docs},
    },
    standard_tags,
};

fn scrubber_json() -> &'static str {
    let spec = include_str!("../../../crates/fret-syntax/tests/fixtures/native-spec.md");
    let (_, section) = spec.split_once("### 4.7 Shared").unwrap();
    let (_, json) = section.split_once("```json\n").unwrap();
    json.split_once("\n```").unwrap().0
}

fn scrubber() -> TagDescriptor {
    TagDescriptor::from_json(scrubber_json()).unwrap()
}

#[test]
fn standard_catalog_covers_all_tags_and_keeps_runtime_contracts() {
    let catalog = standard_descriptor_catalog();
    let scope = TagScope::default();
    for spec in standard_tags() {
        let tag = scope.resolve(&catalog, spec.tag).unwrap().unwrap();
        if let Some(expected) = spec.authoring_descriptor() {
            assert_eq!(tag, &expected);
            catalog.validate_runtime(&spec, &tag.package).unwrap();
        }
    }
    for tag in catalog.iter().chain(std::iter::once(&scrubber())) {
        let skin = minimal_native_skin(tag).unwrap_or_else(|error| panic!("{}: {error}", tag.key));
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
            .contains("unconditional")
    );
    tag.public_parts[0].cardinality = fret_data::schema::PublicCardinality::Optional;
    assert!(load_descriptor_catalog_json(&serde_json::to_string(&tag).unwrap()).is_ok());
}

#[test]
fn generated_skin_rejects_a_required_key_unavailable_on_part_nodes() {
    for key in ["row-id", "width"] {
        let source = scrubber_json().replace("item-key", key);
        let mut tag = TagDescriptor::from_json(&source).unwrap();
        tag.parts[1].min = 1;
        assert!(
            minimal_native_skin(&tag)
                .unwrap_err()
                .to_string()
                .contains(key)
        );
    }
}

#[test]
fn external_forms_keep_the_shared_canonical_bytes_and_digest() {
    let descriptor = scrubber();
    let digest = descriptor.digest();
    assert_eq!(
        digest,
        "39045e71935b0ec53279f76c730f1440ef4dd50a28ff3a69c33f72505731fd4b"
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
        r#""properties": [{"key":"precision-test","type":"List","nullable":false,"modes":["fixed"],"forward":false,"default":[333333333.33333329,0.5]},"#,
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
    assert!(TagDescriptor::from_json(&cyclic).is_ok());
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
    assert_eq!(
        canonical_descriptor_property(tag, "bg").unwrap().key,
        "background"
    );
    assert_eq!(presence_port(tag).unwrap().phase, PortPhase::Presence);
    let skin = minimal_native_skin(tag).unwrap();
    assert!(skin.contains("default-visible: true"));
    assert!(skin.contains("box @part(track)"));
    assert!(!skin.contains("@part(marker)"));
    assert!(fret_syntax::parse(&skin).is_ok());
    let docs = native_symbol_docs(tag);
    for item in [
        "timeline::Scrubber",
        "visibility` · Presence",
        "visibility-change",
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
        !minimal_native_skin(&ordinary)
            .unwrap()
            .contains("default-visible: true")
    );
}

#[test]
fn skin_places_mandatory_children_and_reproduces_matching_part_keys() {
    let mut descriptor = scrubber();
    descriptor.parts[1].placement = fret_data::schema::Placement::DescendantOf;
    descriptor.parts[1].parent = Some("track".into());
    descriptor.parts[1].min = 2;
    let skin = minimal_native_skin(&descriptor).unwrap();
    assert!(skin.contains("        box @part(track) {\n            box @part(marker) {"));
    assert_eq!(skin.matches("@part(marker-label)").count(), 2);
    assert_eq!(skin.matches(r#"item-key: "part-0""#).count(), 2);
    assert_eq!(skin.matches(r#"item-key: "part-1""#).count(), 2);
    assert!(fret_syntax::parse(&skin).is_ok());
}
