use std::sync::Arc;

use fret_bindgen::{Error, Generated, Options, generate, generate_with_provider};
use fret_core::{ChangeSource, UiAction, UiTree, layout::Length};
use fret_data::{
    DataStore, MountId, PathKey, PathOrigin, UiValue, UiValueCodec,
    asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri, MemoryAssetProvider, PackageRoots},
    parse_blueprint,
    patch::{CustomTagSpec, mount_blueprint, patch_blueprint},
    schema::{PropSpec, PropType},
};
use fret_render::{Color, TextureId};

type Level = i64;

mod generated {
    include!("fixtures/hud.rs");
}

const SOURCE: &str = include_str!("fixtures/hud.fret");
const GENERATED: &str = include_str!("fixtures/hud.rs");

fn fixture_options() -> Options {
    let mut options = Options {
        module: Some("bindings".into()),
        ..Options::default()
    };
    options
        .path_types
        .insert("player.level".into(), "crate::Level".into());
    options
        .action_names
        .insert("hud.cast".into(), "cast_spell".into());
    options
}

#[test]
fn output_matches_compiled_fixture() {
    let blueprint = parse_blueprint(SOURCE).unwrap();
    let result = generate(&blueprint, &fixture_options()).unwrap();
    assert_eq!(result.code, GENERATED);
    assert!(result.dependencies.is_empty());
}

#[test]
fn compositing_bindings_are_typed_paths_and_render_slots_are_not_host_slots() {
    let blueprint = parse_blueprint(include_str!(
        "../../fret-cli/tests/fixtures/check/w2a_compositing.fret"
    ))
    .unwrap();
    let result = generate(&blueprint, &Options::default()).unwrap();
    for (field, ty, path) in [
        ("graphics_slot", "::core::primitive::i64", "graphics.slot"),
        (
            "graphics_clip",
            "::std::sync::Arc<::core::primitive::str>",
            "graphics.clip",
        ),
        (
            "graphics_fit",
            "::std::sync::Arc<::core::primitive::str>",
            "graphics.fit",
        ),
        (
            "graphics_depth",
            "::fret_core::layout::Length",
            "graphics.depth",
        ),
    ] {
        assert!(
            result
                .code
                .contains(&format!("pub {field}: ::fret_data::PathKey<{ty}>")),
            "{}",
            result.code
        );
        assert!(result.code.contains(&format!("{path:?}")));
    }
    assert!(result.code.contains("OVERLAY: &str = \"overlay\""));
    assert!(!result.code.contains("4294967295"));
    assert!(!result.code.contains("EXTERNAL: &str"));
}

#[test]
fn reachable_private_state_is_generated_without_a_private_entry_constant() {
    let mut provider = MemoryAssetProvider::new(PackageRoots::new());
    provider
        .insert(
            "main.fret",
            AssetBytes::Static(
                br#"
        import "kit.fret" as=kit
        template Main { use "kit::Visible"; }
    "#,
            ),
        )
        .unwrap();
    provider
        .insert(
            "kit.fret",
            AssetBytes::Static(
                br#"
        export template Visible { use Private; }
        template Private {
            state host_control: bool = #false
            computed control_label "{host_control ? 'On' : 'Off'}"
            text value="{control_label}"
        }
    "#,
            ),
        )
        .unwrap();
    let uri = AssetUri::new("main.fret").unwrap();
    let options = Options {
        entry: Some("Main".into()),
        ..Options::default()
    };
    let code = generate_with_provider(&mut provider, &uri, &options)
        .unwrap()
        .unwrap()
        .code;
    assert!(code.contains("pub const KIT_VISIBLE: &str"));
    assert!(!code.contains("pub const KIT_PRIVATE: &str"));
    assert!(code.contains("pub const HOST_CONTROL: ::fret_data::patch::LocalPath"));
    assert!(code.contains("LocalPath::new(\"kit.fret#kit::Private\", \"host_control\")"));
    assert!(code.contains("UntypedLocalPath::new(\"kit.fret#kit::Private\", \"control_label\")"));
    for entry in ["kit::Private", "@1::Private"] {
        let options = Options {
            entry: Some(entry.into()),
            ..options.clone()
        };
        let error = generate_with_provider(&mut provider, &uri, &options).unwrap_err();
        assert!(error.to_string().contains("unknown template"));
    }
}

#[test]
fn entry_bindings_include_literal_row_template_dependencies_in_the_declaring_namespace() {
    const TREE_VIEW_TAG: CustomTagSpec = CustomTagSpec::new("tree_view", &[])
        .with_properties(&[PropSpec::new("row-template", PropType::Text)]);
    let mut provider = MemoryAssetProvider::new(PackageRoots::new());
    provider
        .insert(
            "main.fret",
            AssetBytes::Static(
                br#"
            import "kit.fret" as=kit
            template Main { use "kit::View"; }
            template Row { button "{host.caption}" on-click="host.select"; }
        "#,
            ),
        )
        .unwrap();
    provider
        .insert(
            "kit.fret",
            AssetBytes::Static(
                br#"
            export template View { tree_view row-template=Row; }
            export template Row { use Detail; }
            template Detail { button "{row.caption}" on-click="row.select"; }
        "#,
            ),
        )
        .unwrap();
    let code = generate_with_provider(
        &mut provider,
        &AssetUri::new("main.fret").unwrap(),
        &Options {
            entry: Some("Main".into()),
            custom_tags: vec![TREE_VIEW_TAG],
            ..Options::default()
        },
    )
    .unwrap()
    .unwrap()
    .code;
    assert!(code.contains("pub struct Bindings"));
    assert!(code.contains("pub row_caption:"));
    assert!(code.contains("pub row_select:"));
    assert!(code.contains("pub const KIT_ROW: &str"));
    assert!(!code.contains("host.caption"));
    assert!(!code.contains("host.select"));
}

#[test]
fn emitted_handles_share_types_and_ids_with_the_runtime_store() {
    use generated::bindings::{
        Action, Assets, Bindings, Paths, ReadKey, ReadPath, Slots, Templates, Themes,
    };
    let mut store = DataStore::new();
    let health = store.key::<f64>("player.health");
    let cast = store.action_interner_mut().intern("hud.cast");
    let unknown = store.action_interner_mut().intern("hud.unknown");
    let namespace = MountId("hud".into());
    let bindings = Bindings::intern(&mut store, &namespace);
    let (paths, actions) = (bindings.paths, bindings.actions);
    assert_eq!(paths.player_health.id(), health.id());
    let _: ReadKey<f64> = paths.player_health;
    let _: ReadKey<Arc<str>> = paths.player_name;
    let _: ReadPath = paths.host_hint;
    let _: ReadPath = paths.player_metadata;
    let _: ReadPath = paths.caption;
    assert_eq!(actions.cast_spell, cast);
    assert_eq!(actions.decode(cast), Some(Action::CastSpell));
    assert_eq!(actions.decode(actions.type_), Some(Action::Type));
    assert_eq!(actions.decode(unknown), None);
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
    round_trip(&mut store, paths.hud_zoom, 0.75_f32);
    round_trip(&mut store, health, 5.0_f64);
    assert_eq!(paths.player_health.get(&store), Some(5.0_f64));
    round_trip(&mut store, paths.player_level, 123_i64);
    round_trip(&mut store, paths.player_score, i32::MAX);
    round_trip(&mut store, paths.ready, true);
    let name = store.key("player.name");
    let shared_name: Arc<str> = Arc::from("Player");
    assert!(store.set_typed(name, Arc::clone(&shared_name)));
    assert_eq!(paths.player_name.get(&store).as_deref(), Some("Player"));
    let name_references = Arc::strong_count(&shared_name);
    {
        let mut projection = paths.writer(&mut store);
        assert!(projection.set_player_level(124));
        assert_eq!(projection.get_player_level(), Some(124));
        assert_eq!(projection.get_player_health(), Some(5.0));
        let player_name: &str = projection.get_player_name().unwrap();
        assert!(std::ptr::eq(player_name, shared_name.as_ref()));
        assert_eq!(Arc::strong_count(&shared_name), name_references);
    }
    assert_eq!(store.get_typed(paths.player_level), Some(124));

    assert!(store.set(
        paths.player_score.id(),
        UiValue::I64(i64::from(i32::MAX) + 1)
    ));
    assert!(store.set(paths.hud_zoom.id(), UiValue::F64(f64::from(f32::MAX) * 2.0)));
    assert_eq!(store.get_typed(paths.player_score), None);
    assert_eq!(store.get_typed(paths.hud_zoom), None);

    let list = UiValue::List([UiValue::I64(1)].into());
    let mut projection = paths.writer(&mut store);
    assert!(projection.set_player_items(list.clone()));
    assert_eq!(projection.get_player_items(), Some(&list));
    assert!(store.set(paths.host_message, UiValue::Str("Live".into())));

    let mut tree = UiTree::new();
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(SOURCE).unwrap(),
        Templates::HUD,
        Some(namespace.clone()),
    )
    .unwrap();
    assert_eq!(store.get_typed(paths.hud_zoom), None);
    assert_eq!(store.get_typed(paths.player_score), None);
    let button = tree.children(mount.root())[2];
    assert_eq!(store.origin(paths.draft), Some(PathOrigin::Local));
    assert_eq!(
        store.get(paths.draft).and_then(UiValue::as_str),
        Some("Draft")
    );
    assert_eq!(store.resolve_path(paths.host_message), Some("host.message"));
    let draft_token = paths.token_draft.id(&store, &mount).unwrap();
    assert_eq!(store.origin(draft_token), Some(PathOrigin::Token));
    assert_ne!(paths.draft, draft_token);
    assert_eq!(
        paths
            .token_draft
            .get(&store, &mount)
            .and_then(UiValue::as_str),
        Some("Theme draft")
    );
    assert_eq!(
        paths.caption.get(&store).and_then(UiValue::as_str),
        Some("Live")
    );
    assert!(mount.host_slot(Slots::HUD_TOOLS).is_some());
    assert_eq!(Slots::FOOTER, "footer");
    assert_eq!(Themes::NIGHT, "night");
    assert_eq!(Assets::FX_GLOW_WGSL, "fx/glow.wgsl");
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
    let drained = store.drain_actions(&mut tree);
    assert!(
        matches!(drained.as_slice(), [UiAction::Trigger { action, .. }]
        if actions.decode(*action) == Some(Action::CastSpell))
    );
    assert_eq!(
        match bindings.decode_action(&drained[0]).unwrap() {
            Action::CastSpell => "hud.cast",
            Action::Gen => "gen",
            Action::Type => "type",
        },
        "hud.cast",
    );
    let mut unrelated = drained[0].clone();
    if let UiAction::Trigger { action, .. } = &mut unrelated {
        *action = unknown;
    }
    assert_eq!(bindings.decode_action(&unrelated), None);
    tree.emit_path_edit(
        button,
        paths.host_message,
        fret_core::EditMode::Absolute(UiValue::from("Edit")),
        fret_core::EditPhase::Commit,
        ChangeSource::Programmatic,
    );
    let edits = store.drain_actions(&mut tree);
    assert!(matches!(edits.as_slice(), [UiAction::SetPath { .. }]));
    assert_eq!(bindings.decode_action(&edits[0]), None);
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
    let Generated { code: output, .. } = generate(&blueprint, &options).unwrap();
    assert!(output.contains("pub const PANEL_COUNT: &str = \"panel-value\";"));
    assert!(output.contains("pub const PANEL_OPEN_ALT: &str = \"panel-open\";"));
    assert!(output.contains("pub const BINDING_9_STEPS: &str = \"9\\\"steps\";"));
    assert_eq!(output.matches("pub const PANEL_VALUE:").count(), 2);

    options
        .action_names
        .insert("panel-open".into(), "panel__open".into());
    assert!(matches!(
        generate(&blueprint, &options),
        Err(Error::NameCollision { kind: "action variant", identifier, .. }) if identifier == "PanelOpen"
    ));
}

#[test]
fn host_types_are_explicit_and_invalid_overrides_have_context() {
    let blueprint = parse_blueprint(r#"template Entry { text "{host.value}"; }"#).unwrap();
    let mut options = Options::default();
    assert!(
        generate(&blueprint, &options)
            .unwrap()
            .code
            .contains("host_value: ReadPath,")
    );

    options
        .path_types
        .insert("host.value".into(), "crate::HostValue".into());
    assert!(
        generate(&blueprint, &options)
            .unwrap()
            .code
            .contains("ReadKey<crate :: HostValue>")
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
    let blueprint =
        parse_blueprint(r#"template Entry { text_input bind:value="{a + b}"; }"#).unwrap();
    assert!(
        matches!(generate(&blueprint, &Options::default()), Err(Error::Blueprint(error))
        if error.message == "expected a path or a literal vector channel"
            && error.span == blueprint.declarations[0].children[0].prop("bind:value").unwrap().span)
    );
}

#[test]
fn extern_contract_conflicts_keep_both_spans_and_normalize_aliases() {
    for (first, second) in [
        ("i32", "i64"),
        ("f32", "f64"),
        ("list", "object"),
        ("bool", "bool read-only=#true"),
    ] {
        let source = format!("extern \"host.x\" {first}\nextern \"host.x\" {second}\n");
        let blueprint = parse_blueprint(&source).unwrap();
        assert!(matches!(
            generate(&blueprint, &Options::default()),
            Err(Error::ConflictingExtern { name, first, second })
                if name == "host.x" && first == blueprint.declarations[0].span
                    && second == blueprint.declarations[1].span
        ));
    }
    let source = "extern \"host.x\" int\nextern \"host.x\" i64 read-only=#false\n";
    let result = generate(&parse_blueprint(source).unwrap(), &Options::default()).unwrap();
    assert_eq!(result.code.matches("pub host_x:").count(), 1);
}

#[test]
fn paths_intern_keeps_its_arity_for_empty_global_and_scoped_manifests() {
    for (source, namespace) in [
        ("", "_namespace"),
        ("extern \"host.x\" i32", "_namespace"),
        ("state \"local.x\" 0", "namespace"),
    ] {
        let result = generate(&parse_blueprint(source).unwrap(), &Options::default()).unwrap();
        assert!(
            result
                .code
                .contains(&format!("{namespace}: &::fret_data::MountId,"))
        );
    }
}

#[test]
fn entry_and_module_options_do_not_change_host_path_access() {
    let blueprint = parse_blueprint(
        r#"
template Editor {
    param value
    text_input bind:value="{value}"
}
template Main {
    use "Editor" value="{model.draft}"
    text "{model.label}"
}
template Other {
    text_input bind:value="{model.label}"
}
"#,
    )
    .unwrap();
    let mut options = Options {
        entry: Some("Main".into()),
        ..Options::default()
    };
    let code = generate(&blueprint, &options).unwrap().code;
    assert!(code.contains("model_draft: ::fret_data::PathId,"));
    assert!(code.contains("model_label: ReadPath,"));
    assert!(!code.contains("pub value:"));

    options.module = Some("some::module".into());
    assert!(matches!(
        generate(&blueprint, &options),
        Err(Error::InvalidIdentifier { kind: "module", .. })
    ));
}

#[test]
fn provider_resolves_package_imports_and_waits_for_pending_assets() {
    const ROOT: &str =
        "import \"@kit/widget.fret\" as=\"widgets\"\nimport \"@kit/widget.fret\" as=\"other\"\n";
    struct Provider {
        pending: bool,
    }
    impl AssetProvider for Provider {
        fn fetch(&mut self, uri: &str) -> AssetStatus {
            let source = match uri {
                "root.fret" => ROOT,
                "@kit/widget.fret" if self.pending => return AssetStatus::Pending,
                "@kit/widget.fret" => {
                    "import \"parts/common.fret\"\nextern \"host.ready\" bool\nstate \"open\" #false\naction \"kit.open\"\n"
                }
                "@kit/parts/common.fret" => "theme \"dark\" {}\n",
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
    let Generated {
        code: output,
        dependencies,
    } = generate_with_provider(&mut provider, &root, &options)
        .unwrap()
        .unwrap();
    assert!(output.contains("pub const HOST_READY: &str = \"host.ready\";"));
    assert!(output.contains("pub const WIDGETS_OPEN: &str = \"widgets::open\";"));
    assert!(output.contains("pub const KIT_OPEN: &str = \"kit.open\";"));
    assert!(output.contains("pub const WIDGETS_DARK: &str = \"widgets::dark\";"));
    assert_eq!(
        dependencies
            .iter()
            .map(AssetUri::as_str)
            .collect::<Vec<_>>(),
        ["@kit/parts/common.fret", "@kit/widget.fret", "root.fret"]
    );
}
