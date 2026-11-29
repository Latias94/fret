use std::{path::Path, process::Command, sync::Arc};

use fret_bindgen::{Error, Options, generate, generate_with_provider};
use fret_core::{ChangeSource, UiAction, UiTree, layout::Length};
use fret_data::{
    DataStore, MountId, PathKey, PathOrigin, UiValue, UiValueCodec,
    asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri},
    parse_blueprint,
    patch::{mount_blueprint, patch_blueprint},
};
use fret_render::{Color, TextureId};

type Level = i64;

mod generated {
    use super::Level;
    include!("fixtures/hud.rs");
}

const SOURCE: &str = include_str!("fixtures/hud.fret");
const GENERATED: &str = include_str!("fixtures/hud.rs");

#[test]
fn output_matches_compiled_fixture_and_cli() {
    let mut options = Options::default();
    options
        .path_types
        .insert("player.level".into(), "Level".into());
    options
        .action_names
        .insert("hud.cast".into(), "cast_spell".into());
    let blueprint = parse_blueprint(SOURCE).unwrap();
    assert_eq!(generate(&blueprint, &options).unwrap(), GENERATED);

    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hud.fret");
    let output = Command::new(env!("CARGO_BIN_EXE_fret-bindgen"))
        .args([
            "--path-type",
            "player.level=Level",
            "--action-name",
            "hud.cast=cast_spell",
        ])
        .arg(source)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, GENERATED.as_bytes());
}

#[test]
fn emitted_handles_share_types_and_ids_with_the_runtime_store() {
    use generated::{Actions, Paths};
    let mut store = DataStore::new();
    let health = store.key::<f64>("player.health");
    let cast = store.action_interner_mut().intern("hud.cast");
    let namespace = MountId("hud".into());
    let paths = Paths::intern(&mut store, &namespace);
    let actions = Actions::intern(&mut store);
    assert_eq!(paths.player_health.id(), health.id());
    assert_eq!(actions.cast_spell, cast);
    assert_eq!(store.action_interner().resolve(actions.gen_), Some("gen"));
    assert_eq!(store.action_interner().resolve(actions.type_), Some("type"));

    fn round_trip<T: UiValueCodec + Copy + PartialEq + std::fmt::Debug>(
        store: &mut DataStore,
        key: PathKey<T>,
        value: T,
    ) {
        assert!(store.set_typed(key, value));
        assert_eq!(store.get_typed(key), Some(value));
    }
    round_trip(&mut store, paths.camera_offset, [1.0_f32, 2.0]);
    round_trip(&mut store, paths.camera_position, [1.0_f32, 2.0, 3.0]);
    round_trip(&mut store, paths.camera_rotation, [1.0_f32, 2.0, 3.0, 4.0]);
    round_trip(&mut store, paths.card_icon, TextureId(7));
    round_trip(&mut store, paths.card_tint, Color::WHITE);
    round_trip(&mut store, paths.card_width, Length::Px(40.0));
    let wide_zoom = f64::from(f32::MAX) * 2.0;
    let wide_score = i64::from(i32::MAX) + 1;
    round_trip(&mut store, paths.hud_zoom, wide_zoom);
    round_trip(&mut store, paths.player_health, 5.0_f64);
    round_trip(&mut store, paths.player_level, 123_i64);
    round_trip(&mut store, paths.player_score, wide_score);
    round_trip(&mut store, paths.ready, true);
    assert!(store.set_typed(paths.player_name, Arc::<str>::from("Player")));
    assert_eq!(
        store.get_typed(paths.player_name).as_deref(),
        Some("Player")
    );

    let list = UiValue::List([UiValue::I64(1)].into());
    assert!(store.set(paths.player_items, list.clone()));
    assert_eq!(store.get(paths.player_items), Some(&list));
    assert!(store.set(paths.host_message, UiValue::Str("Live".into())));

    let mut tree = UiTree::new();
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(SOURCE).unwrap(),
        "Hud",
        Some(namespace.clone()),
    )
    .unwrap();
    assert_eq!(store.get_typed(paths.hud_zoom), Some(wide_zoom));
    assert_eq!(store.get_typed(paths.player_score), Some(wide_score));
    let button = tree.children(mount.root())[2];
    assert_eq!(store.origin(paths.draft), Some(PathOrigin::Local));
    assert_eq!(
        store.get(paths.draft).and_then(UiValue::as_str),
        Some("Draft")
    );
    assert_eq!(store.resolve_path(paths.host_message), Some("host.message"));
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&SOURCE.replace("\"Cast\"", "\"Cast again\"")).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(mount.root())[2], button);
    assert_eq!(
        Paths::intern(&mut store, &namespace).player_health.id(),
        health.id()
    );
    assert!(tree.trigger(
        button,
        &fret_core::EventKind::Click,
        ChangeSource::Programmatic
    ));
    assert!(
        matches!(store.drain_actions(&mut tree).as_slice(), [UiAction::Trigger { action, .. }] if *action == cast)
    );
}

#[test]
fn distinct_manifest_names_with_the_same_identifier_require_an_override() {
    let blueprint = parse_blueprint(
        r#"
extern "panel.value" bool
extern "panel-value" i64
action "panel.open"
action "panel-open"
action "panel.value"
action "9\"steps"
"#,
    )
    .unwrap();
    let mut options = Options::default();
    assert!(
        matches!(generate(&blueprint, &options), Err(Error::NameCollision { kind: "path", first, second, .. })
        if first == "panel-value" && second == "panel.value")
    );
    options
        .path_names
        .insert("panel-value".into(), "panel_count".into());
    assert!(matches!(
        generate(&blueprint, &options),
        Err(Error::NameCollision { kind: "action", .. })
    ));
    options
        .action_names
        .insert("panel-open".into(), "panel_open_alt".into());
    let output = generate(&blueprint, &options).unwrap();
    assert!(output.contains("pub const PANEL_COUNT: &str = \"panel-value\";"));
    assert!(output.contains("pub const PANEL_OPEN_ALT: &str = \"panel-open\";"));
    assert!(output.contains("pub const BINDING_9_STEPS: &str = \"9\\\"steps\";"));
    assert_eq!(output.matches("pub const PANEL_VALUE:").count(), 2);
}

#[test]
fn host_types_are_explicit_and_invalid_overrides_have_context() {
    let blueprint = parse_blueprint(r#"template Entry { text "{host.value}"; }"#).unwrap();
    let mut options = Options::default();
    assert!(
        generate(&blueprint, &options)
            .unwrap()
            .contains("host_value: ::fret_data::PathId,")
    );

    options
        .path_types
        .insert("host.value".into(), "crate::HostValue".into());
    assert!(
        generate(&blueprint, &options)
            .unwrap()
            .contains("PathKey<crate :: HostValue>")
    );
    options.path_types.insert("host.value".into(), "[".into());
    assert!(
        matches!(generate(&blueprint, &options), Err(Error::InvalidType { path, .. }) if path == "host.value")
    );
    options.path_types.clear();

    options.path_names.insert("host.value".into(), "gen".into());
    assert!(
        matches!(generate(&blueprint, &options), Err(Error::InvalidIdentifier { identifier, .. }) if identifier == "gen")
    );
    options.path_names.clear();
    options
        .path_names
        .insert("host.typo".into(), "other".into());
    assert!(
        matches!(generate(&blueprint, &options), Err(Error::UnusedOverride { name, .. }) if name == "host.typo")
    );
}

#[test]
fn invalid_contracts_keep_source_spans() {
    let blueprint = parse_blueprint("extern \"host.x\" typo\n").unwrap();
    assert!(
        matches!(generate(&blueprint, &Options::default()), Err(Error::Blueprint(error))
        if error.span == blueprint.declarations[0].arg(1).unwrap().span)
    );
    let blueprint = parse_blueprint(r#"template Entry { toggle bind:value="{a + b}"; }"#).unwrap();
    assert!(
        matches!(generate(&blueprint, &Options::default()), Err(Error::Blueprint(error))
        if error.message == "two-way binding requires a path")
    );
}

#[test]
fn provider_resolves_package_imports_and_waits_for_pending_assets() {
    const ROOT: &str = "import \"@kit/widget.fret\" as=\"widgets\"\n";
    struct Provider {
        pending: bool,
    }
    impl AssetProvider for Provider {
        fn fetch(&mut self, uri: &str) -> AssetStatus {
            let source = match uri {
                "root.fret" => ROOT,
                "@kit/widget.fret" if self.pending => return AssetStatus::Pending,
                "@kit/widget.fret" => {
                    "extern \"host.ready\" bool\nstate \"open\" #false\naction \"kit.open\"\n"
                }
                _ => return AssetStatus::NotFound,
            };
            AssetStatus::Ready {
                bytes: AssetBytes::Static(source.as_bytes()),
                rev: 1,
            }
        }

        fn revision(&self, _uri: &str) -> Option<u64> {
            None
        }
    }

    let options = Options::default();
    assert!(matches!(
        generate(&parse_blueprint(ROOT).unwrap(), &options),
        Err(Error::UnresolvedImports { .. })
    ));
    let root = AssetUri::new("root.fret").unwrap();
    let mut provider = Provider { pending: true };
    assert_eq!(
        generate_with_provider(&mut provider, &root, &options).unwrap(),
        None
    );
    provider.pending = false;
    let output = generate_with_provider(&mut provider, &root, &options)
        .unwrap()
        .unwrap();
    assert!(output.contains("pub const HOST_READY: &str = \"host.ready\";"));
    assert!(output.contains("pub const WIDGETS_OPEN: &str = \"widgets::open\";"));
    assert!(output.contains("pub const KIT_OPEN: &str = \"kit.open\";"));
}
