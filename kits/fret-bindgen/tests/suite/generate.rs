use fret_bindgen::{
    Error, Options, RustEdition, generate, generate_with_descriptor_catalog, generate_with_provider,
};
use fret_core::UiTree;
use fret_data::{
    DataStore, UiValue,
    asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri},
    parse_blueprint,
    patch::CustomTagSpec,
    runtime::BundleMountOptions,
    schema::{DescriptorCatalog, TagDescriptor},
};

use super::support;

mod generated {
    include!("../fixtures/hud.rs");
}

use generated::bindings::{
    Bindings, Entries, HOST_ACTION_NAMES, HOST_SCHEMA_HASH, ViewModel, ViewModelSyncError,
};

const SOURCE: &str = include_str!("../fixtures/hud.fret");

fn fixture_options() -> Options {
    let mut options = Options {
        module: Some("bindings".into()),
        ..Options::default()
    };
    for (key, ty) in [
        ("player.level", "crate::Level"),
        ("player.score", "::core::primitive::i32"),
        ("hud.zoom", "::core::primitive::f32"),
    ] {
        options.path_types.insert(key.into(), ty.into());
    }
    options
        .action_names
        .insert("hud.cast".into(), "cast_spell".into());
    options
}

#[test]
fn sync_fret_bindings() {
    let result = generate(&parse_blueprint(SOURCE).unwrap(), &fixture_options()).unwrap();
    support::assert_fixture("hud.rs", &result);
    assert!(result.dependencies.is_empty());
    assert!(
        result
            .code
            .contains("/// Current hit points supplied by the host.")
    );
}

#[test]
fn generated_handles_bind_the_compiled_runtime_paths_and_action_ids() {
    use fret_core::layout::Length;
    use fret_render::Color;

    let compiled = parse_blueprint(SOURCE).unwrap().compile(&[]).unwrap();
    let bundle = support::bundle(&compiled);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let bindings = Bindings::bind(&bundle, &mut store).unwrap();
    let mut model = ViewModel::bind(&bundle, &mut store).unwrap();
    model.set_player_name("Mira".into());
    model.set_player_health(50.0);
    model.set_player_score(8);
    model.set_card_tint(Color::WHITE);
    model.set_card_width(Length::Px(160.0));
    assert_eq!(model.sync_to_store(&mut store), Ok(5));
    let mut mounted = bundle
        .mount(
            Entries::HUD,
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &bindings.paths.extern_paths(),
                actions: HOST_ACTION_NAMES,
                host_schema_hash: Some(HOST_SCHEMA_HASH),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        support::text(&tree, mounted.named_node("name").unwrap()),
        "Mira"
    );
    let stats = mounted.named_node("stats").unwrap();
    assert_eq!(support::text(&tree, stats), "HP 50.0 Score 8");
    assert_eq!(bindings.paths.player_name.get(&store), Some("Mira"));
    assert!(bindings.paths.writer(&mut store).set_player_score(16));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(support::text(&tree, stats), "HP 50.0 Score 16");
    let cast = compiled.action_descriptor("hud.cast").unwrap();
    assert_eq!(
        mounted.action(cast.action_id),
        Some(bindings.actions.cast_spell)
    );
    assert_eq!(
        bindings.actions.decode(bindings.actions.cast_spell),
        Some(generated::bindings::Action::CastSpell)
    );
}

#[test]
fn view_model_syncs_pending_values_and_resumes_after_a_rejected_write() {
    let bundle = support::bundle(&parse_blueprint(SOURCE).unwrap().compile(&[]).unwrap());
    let mut store = DataStore::new();
    let mut model = ViewModel::bind(&bundle, &mut store).unwrap();
    assert_eq!(model.sync_to_store(&mut store), Ok(0));

    let revision = store.value_revision();
    model.set_card_width(fret_core::layout::Length::Px(120.0));
    model.set_hud_zoom(f32::NAN);
    model.set_player_health(50.0);
    model.set_ready(false);
    assert_eq!(
        model.sync_to_store(&mut DataStore::new()),
        Err(ViewModelSyncError::WrongStore)
    );
    let zoom = store.find_path("hud.zoom").unwrap();
    for _ in 0..2 {
        assert_eq!(
            model.sync_to_store(&mut store),
            Err(ViewModelSyncError::Rejected(zoom))
        );
        assert_eq!(store.value_revision(), revision + 1);
    }
    model.set_hud_zoom(1.5);
    assert_eq!(model.sync_to_store(&mut store), Ok(3));
    assert_eq!(store.get(zoom), Some(&UiValue::F64(1.5)));

    let ready = store.key::<bool>("ready");
    assert!(store.set_typed(ready, true));
    model.set_ready(false);
    model.set_player_health(20.0);
    model.set_player_health(50.0);
    let revision = store.value_revision();
    assert_eq!(model.sync_to_store(&mut store), Ok(0));
    assert_eq!(store.get_typed(ready), Some(true));
    assert_eq!(store.value_revision(), revision);
}

#[test]
fn virtual_slice_oracle_borrows_rows_and_parallel_host_columns() {
    use generated::bindings::VirtualSliceOracle;

    struct Columns([u64; 3], [f64; 3]);
    impl VirtualSliceOracle for Columns {
        type Rows<'a> = (&'a [u64], &'a [f64]);

        fn visible_rows(&self, range: std::ops::Range<usize>) -> Option<Self::Rows<'_>> {
            Some((self.0.get(range.clone())?, self.1.get(range)?))
        }
    }
    let columns = Columns([1, 2, 3], [0.1, 0.2, 0.3]);
    let (ids, values) = columns.visible_rows(1..3).unwrap();
    assert_eq!(ids.as_ptr(), columns.0[1..].as_ptr());
    assert_eq!(values, [0.2, 0.3]);
    assert!(columns.visible_rows(2..4).is_none());
    assert_eq!(
        [10, 20, 30].as_slice().visible_rows(1..3),
        Some(&[20, 30][..])
    );
}

#[test]
fn distinct_host_names_that_collide_require_an_override() {
    let source =
        "@fret(1)\nextern left: Int = \"a.b\"\nextern right: Int = \"a_b\"\naction gen()\n";
    let blueprint = parse_blueprint(source).unwrap();
    let mut options = Options::default();
    assert!(matches!(
        generate(&blueprint, &options),
        Err(Error::NameCollision { kind: "path", .. })
    ));
    options.path_names.insert("a.b".into(), "dotted".into());
    let result = generate(&blueprint, &options).unwrap();
    assert!(result.code.contains("pub const DOTTED: &str = \"a.b\";"));
    assert!(result.code.contains("pub gen_: ::fret_data::ActionId"));
    options.edition = RustEdition::E2021;
    assert!(
        generate(&blueprint, &options)
            .unwrap()
            .code
            .contains("pub gen: ::fret_data::ActionId")
    );
}

#[test]
fn invalid_and_unused_overrides_name_the_host_key() {
    let blueprint = parse_blueprint(SOURCE).unwrap();
    let mut options = fixture_options();
    options
        .path_types
        .insert("player.score".into(), "Vec<".into());
    assert!(
        matches!(generate(&blueprint, &options), Err(Error::InvalidType { path, .. }) if path == "player.score")
    );
    options
        .path_types
        .insert("player.score".into(), "i32".into());
    options
        .action_names
        .insert("unknown".into(), "rename".into());
    assert!(
        matches!(generate(&blueprint, &options), Err(Error::UnusedOverride { kind: "action", name }) if name == "unknown")
    );
}

#[test]
fn entry_selection_cannot_reach_private_components_or_change_app_wide_paths() {
    let blueprint = parse_blueprint(&format!(
        "{SOURCE}\ncomponent Private() {{ row }}\nexport component Other() {{ row }}"
    ))
    .unwrap();
    let mut options = fixture_options();
    let all = generate(&blueprint, &options).unwrap();
    options.entry = Some("Hud".into());
    let one = generate(&blueprint, &options).unwrap();
    assert!(all.code.contains("pub const OTHER"));
    assert!(!one.code.contains("pub const OTHER"));
    assert_eq!(all.manifest.paths, one.manifest.paths);
    assert_eq!(all.manifest.schema_hash, one.manifest.schema_hash);
    options.entry = Some("Private".into());
    assert!(
        matches!(generate(&blueprint, &options), Err(Error::UnknownEntry(name)) if name == "Private")
    );
}

#[test]
fn generation_checks_runtime_registrations_against_the_descriptor_catalog() {
    let blueprint = parse_blueprint("@fret(1)\nexport component App() { row }").unwrap();
    const TAG: CustomTagSpec = CustomTagSpec::new("extension", &[]);
    fn descriptor() -> TagDescriptor {
        TAG.descriptor("acme", 1, "acme.extension")
    }
    let mut catalog = DescriptorCatalog::default();
    catalog.register(descriptor()).unwrap();
    assert!(
        generate_with_descriptor_catalog(
            &blueprint,
            &Options::default(),
            &catalog,
            &[("acme", TAG)]
        )
        .is_err()
    );
    assert!(
        generate_with_descriptor_catalog(
            &blueprint,
            &Options::default(),
            &catalog,
            &[("acme", TAG.with_authoring_descriptor(descriptor))],
        )
        .is_ok()
    );
}

#[test]
fn provider_waits_and_generates_from_the_linked_import_closure() {
    struct Provider {
        pending: bool,
    }
    impl AssetProvider for Provider {
        fn fetch(&mut self, uri: &str) -> AssetStatus {
            let source = match uri {
                "ui/main.fret" => include_str!("../fixtures/project/ui/main.fret"),
                "shared.fret" if self.pending => return AssetStatus::Pending,
                "shared.fret" => include_str!("../fixtures/project/shared.fret"),
                _ => return AssetStatus::NotFound,
            };
            AssetStatus::Ready {
                bytes: AssetBytes::Static(source.as_bytes()),
                rev: 3,
            }
        }

        fn revision(&self, _uri: &str) -> Option<u64> {
            Some(3)
        }
    }
    let root = AssetUri::new("ui/main.fret").unwrap();
    let mut provider = Provider { pending: true };
    let options = Options::default();
    assert!(
        generate_with_provider(&mut provider, &root, &options)
            .unwrap()
            .is_none()
    );
    provider.pending = false;
    let output = generate_with_provider(&mut provider, &root, &options)
        .unwrap()
        .unwrap();
    assert!(
        output
            .code
            .contains("pub const PROJECT_SHARED: &str = \"project.shared\";")
    );
    let pins: Vec<_> = output
        .manifest
        .dependencies
        .iter()
        .map(|pin| (pin.uri.as_str(), pin.revision))
        .collect();
    assert_eq!(pins, [("ui/main.fret", 3), ("shared.fret", 3)]);
}

#[test]
fn compiler_diagnostics_keep_the_offending_host_declaration_span() {
    let source = "@fret(1)\nextern first: Int = \"dup\"\nextern second: String = \"dup\"\n";
    let error = parse_blueprint(source).unwrap_err();
    assert!(error.message.contains("dup"), "{error:?}");
    assert!(error.span.start > source.find("extern first").unwrap());
}
