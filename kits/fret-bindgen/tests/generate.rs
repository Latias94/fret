use std::sync::Arc;

use fret_bindgen::{
    Error, Generated, Options, RustEdition, generate, generate_with_descriptor_catalog,
    generate_with_provider,
};
use fret_core::{ChangeSource, UiAction, UiTree, layout::Length};
use fret_data::{
    ActionWireEnvelope, ActionWirePayload, DataStore, MountId, PathKey, PathOrigin, UiValue,
    UiValueCodec,
    asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri, MemoryAssetProvider, PackageRoots},
    parse_blueprint,
    patch::{CustomTagSpec, mount_blueprint, patch_blueprint},
    schema::{DescriptorCatalog, PropSpec, PropType, TagDescriptor},
};
use fret_render::{Color, TextureId};

mod support;

type Level = i64;

mod generated {
    include!("fixtures/hud.rs");
}

const SOURCE: &str = include_str!("fixtures/hud.fret");

fn fixture_options() -> Options {
    let mut options = Options {
        module: Some("bindings".into()),
        ..Options::default()
    };
    options
        .path_types
        .insert("player.level".into(), "crate::Level".into());
    options
        .path_types
        .insert("player.score".into(), "::core::primitive::i32".into());
    options
        .path_types
        .insert("hud.zoom".into(), "::core::primitive::f32".into());
    options
        .action_names
        .insert("hud.cast".into(), "cast_spell".into());
    options
}

#[test]
fn sync_fret_bindings() {
    let blueprint = parse_blueprint(SOURCE).unwrap();
    let result = generate(&blueprint, &fixture_options()).unwrap();
    support::assert_fixture("hud.rs", &result);
    assert!(result.dependencies.is_empty());
}

#[test]
fn view_model_syncs_pending_values_and_resumes_after_a_rejected_write() {
    use generated::bindings::{ViewModel, ViewModelSyncError};

    let module = parse_blueprint(SOURCE).unwrap().compile(&[]).unwrap();
    let mut store = DataStore::new();
    let mut model = ViewModel::bind(&module, &mut store).unwrap();
    assert_eq!(model.sync_to_store(&mut store), Ok(0));

    let revision = store.value_revision();
    model.set_camera_position([1.0, 2.0, 3.0]);
    model.set_hud_zoom(f32::NAN);
    model.set_player_health(50.0);
    model.set_ready(false);
    assert_eq!(
        model.sync_to_store(&mut DataStore::new()),
        Err(ViewModelSyncError::WrongStore),
    );
    let zoom = store.find_path("hud.zoom").unwrap();
    assert_eq!(
        model.sync_to_store(&mut store),
        Err(ViewModelSyncError::Rejected(zoom))
    );
    let position = store.key::<[f32; 3]>("camera.position");
    assert_eq!(store.get_typed(position), Some([1.0, 2.0, 3.0]));
    assert_eq!(store.value_revision(), revision + 1);
    assert_eq!(
        model.sync_to_store(&mut store),
        Err(ViewModelSyncError::Rejected(zoom))
    );
    assert_eq!(store.value_revision(), revision + 1);

    model.set_hud_zoom(1.5);
    assert_eq!(model.sync_to_store(&mut store), Ok(3));
    let ready = store.key::<bool>("ready");
    assert_eq!(store.get_typed(ready), Some(false));
    let zoom = store.key::<f64>("hud.zoom");
    assert_eq!(store.get_typed(zoom), Some(1.5));

    // A clean field must leave an independent host write alone.
    assert!(store.set_typed(ready, true));
    let revision = store.value_revision();
    model.set_ready(false);
    model.set_camera_position([3.0, 2.0, 1.0]);
    model.set_camera_position([1.0, 2.0, 3.0]);
    assert_eq!(model.sync_to_store(&mut store), Ok(0));
    assert_eq!(store.get_typed(ready), Some(true));
    assert_eq!(store.value_revision(), revision);
}

#[test]
fn virtual_slice_oracle_borrows_rows_and_parallel_host_columns() {
    use generated::bindings::VirtualSliceOracle;

    struct Row(u64);
    let rows = [Row(10), Row(20), Row(30)];
    let visible = rows.as_slice().visible_rows(1..3).unwrap();
    assert!(std::ptr::eq(visible, &rows[1..]));
    assert_eq!(visible[0].0, 20);
    assert_eq!(rows.as_slice().visible_rows(3..3).unwrap().len(), 0);
    assert!(rows.as_slice().visible_rows(0..4).is_none());

    struct Columns<'a> {
        ids: &'a [u64],
        health: &'a [f32],
    }
    impl VirtualSliceOracle for Columns<'_> {
        type Rows<'a>
            = (&'a [u64], &'a [f32])
        where
            Self: 'a;

        fn visible_rows(&self, range: std::ops::Range<usize>) -> Option<Self::Rows<'_>> {
            Some((self.ids.get(range.clone())?, self.health.get(range)?))
        }
    }
    let columns = Columns {
        ids: &[1, 2, 3],
        health: &[70.0, 30.0],
    };
    let (ids, health) = columns.visible_rows(1..2).unwrap();
    assert!(std::ptr::eq(ids, &columns.ids[1..2]));
    assert!(std::ptr::eq(health, &columns.health[1..2]));
    assert!(columns.visible_rows(1..3).is_none());
}

#[test]
fn compositing_bindings_are_typed_paths_and_render_slots_are_not_host_slots() {
    let blueprint = parse_blueprint(
        r#"@fret(1)
extern graphics_slot: Int = "graphics.slot"
extern graphics_clip: String = "graphics.clip"
extern graphics_fit: String = "graphics.fit"
extern graphics_depth: Length = "graphics.depth"
template Main {
    render_slot {
        id: graphics_slot
        clip-path: graphics_clip
        translate-z: graphics_depth
    }
    viewport { fit: graphics_fit; }
    render_slot { id: 4294967295; }
    host_slot { key: "overlay"; }
}
"#,
    )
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
                br#"@fret(1)
        import "kit.fret" as kit
        template Main { kit::Visible(); }
    "#,
            ),
        )
        .unwrap();
    provider
        .insert(
            "kit.fret",
            AssetBytes::Static(
                br#"@fret(1)
        export template Visible { Private(); }
        template Private {
            state host_control: Bool = false
            computed control_label: Value = host_control ? "On" : "Off"
            text(control_label)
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
        .with_properties(&[PropSpec::new("row-template", PropType::Text)])
        .with_template_ref_props(&["row-template"]);
    let mut provider = MemoryAssetProvider::new(PackageRoots::new());
    provider
        .insert(
            "main.fret",
            AssetBytes::Static(
                br#"@fret(1)
            import "kit.fret" as kit
            template Main { kit::View(); }
            template Row { button(host.caption); }
        "#,
            ),
        )
        .unwrap();
    provider
        .insert(
            "kit.fret",
            AssetBytes::Static(
                br#"@fret(1)
            action select() = "row.select"
            export template View { tree_view { row-template: "Row"; } }
            export template Row { Detail(); }
            template Detail { button(row.caption) { on click => emit select(); } }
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
    assert_eq!(store.origin(paths.draft.id()), Some(PathOrigin::Local));
    assert_eq!(store.get_typed_ref(paths.draft), Some("Draft"));
    assert_eq!(store.resolve_path(paths.host_message), Some("host.message"));
    let draft_token = paths.token_draft.id(&store, &mount).unwrap();
    assert_eq!(store.origin(draft_token), Some(PathOrigin::Token));
    assert_ne!(paths.draft.id(), draft_token);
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
    for (payload, expected) in [
        (None, ActionWirePayload::NoPayload),
        (
            Some(UiValue::Null),
            ActionWirePayload::Payload(UiValue::Null),
        ),
        (
            Some(UiValue::U64(u64::MAX)),
            ActionWirePayload::Payload(UiValue::U64(u64::MAX)),
        ),
    ] {
        let mut event = drained[0].clone();
        let UiAction::Trigger {
            payload: actual, ..
        } = &mut event
        else {
            unreachable!();
        };
        *actual = payload;
        if !matches!(expected, ActionWirePayload::NoPayload) {
            assert!(bindings.decode_action(&event).is_none());
            assert!(matches!(
                bindings.action_envelope(&store, &event),
                Err(fret_data::ActionWireError::InvalidValue),
            ));
            continue;
        }
        let wire = bindings.action_envelope(&store, &event).unwrap().unwrap();
        assert_eq!(wire.action, "hud.cast");
        assert_eq!(wire.payload, expected);
        assert_eq!(
            ActionWireEnvelope::from_json(&wire.to_json().unwrap()).unwrap(),
            wire
        );
    }
    let mut unrelated = drained[0].clone();
    if let UiAction::Trigger { action, .. } = &mut unrelated {
        *action = unknown;
    }
    assert_eq!(bindings.decode_action(&unrelated), None);
    assert_eq!(bindings.action_envelope(&store, &unrelated).unwrap(), None);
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
fn unsigned_paths_and_action_identifiers_keep_their_contracts() {
    let blueprint = parse_blueprint(
        r#"@fret(1)
extern counter: u64 = "counter"
action do_2d() = "do_2d"
action do2d() = "do2d"
action gen() = "gen"
template Main { text { value: counter; } }
"#,
    )
    .unwrap();
    let mut options = Options::default();
    assert!(
        matches!(generate(&blueprint, &options), Err(Error::NameCollision {
        kind: "action variant", ref first, ref second, ref identifier,
    }) if first == "do2d" && second == "do_2d" && identifier == "Do2d")
    );
    options
        .action_names
        .insert("do_2d".into(), "draw_2d".into());
    let code = generate(&blueprint, &options).unwrap().code;
    assert!(code.contains("pub counter: ::fret_data::PathKey<::core::primitive::u64>"));
    let mut store = DataStore::new();
    let counter = store.key::<u64>("counter");
    assert!(store.set_typed(counter, u64::MAX));
    assert_eq!(store.get(counter.id()), Some(&UiValue::U64(u64::MAX)));
    assert_eq!(store.get_typed(counter), Some(u64::MAX));
    assert!(code.contains("pub gen_: ::fret_data::ActionId"));
    options.action_names.insert("gen".into(), "gen".into());
    assert!(matches!(
        generate(&blueprint, &options),
        Err(Error::InvalidIdentifier { kind: "action", .. })
    ));
    options.edition = RustEdition::E2021;
    assert!(
        generate(&blueprint, &options)
            .unwrap()
            .code
            .contains("pub gen: ::fret_data::ActionId")
    );
}

#[test]
fn generation_checks_runtime_registrations_against_the_descriptor_catalog() {
    const METER: CustomTagSpec = CustomTagSpec::new("meter", &[]);

    fn descriptor() -> TagDescriptor {
        METER.descriptor("audit", 1, "audit.meter")
    }

    let mut catalog = DescriptorCatalog::default();
    catalog.register(descriptor()).unwrap();
    let blueprint = parse_blueprint("@fret(1)\ntemplate Main { meter; }\n").unwrap();
    let options = Options::default();
    assert!(
        generate_with_descriptor_catalog(
            &blueprint,
            &options,
            &catalog,
            &[("audit", METER.with_authoring_descriptor(descriptor))],
        )
        .unwrap()
        .code
        .contains("MAIN: &str = \"Main\"")
    );
    let error =
        generate_with_descriptor_catalog(&blueprint, &options, &catalog, &[("audit", METER)])
            .unwrap_err();
    assert!(error.to_string().contains("no independent descriptor"));
}

#[test]
fn distinct_manifest_names_with_the_same_identifier_require_an_override() {
    let blueprint = parse_blueprint(
        r#"@fret(1)

extern panel_value: Bool = "panel.value"
extern panel_count: Int = "panel-value"
action panel_open() = "panel.open"
action panel_open_alt() = "panel-open"
action panel_value() = "panel.value"
action value_9_steps() = "9\"steps"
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
    let blueprint = parse_blueprint(
        r#"@fret(1)

template Entry {
    text {
        value: host.value
    }
}
"#,
    )
    .unwrap();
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
    let error = parse_blueprint(
        r#"@fret(1)

template Entry {
    text_input {
        value <=> a + b
    }
}
"#,
    )
    .unwrap_err();
    assert!(error.span.len > 0);
    assert_eq!(error.diagnostics[0].line, 5);
}

#[test]
fn extern_contract_conflicts_keep_both_spans_and_normalize_aliases() {
    for (first, second) in [
        ("Int", "u64"),
        ("Number", "Int"),
        ("List<Value>", "Map<Value>"),
    ] {
        let source = format!(
            "@fret(1)\nextern first: {first} = \"host.x\"\nextern second: {second} = \"host.x\"\n"
        );
        let blueprint = parse_blueprint(&source).unwrap();
        assert!(matches!(
            generate(&blueprint, &Options::default()),
            Err(Error::ConflictingExtern { name, first, second })
                if name == "host.x" && first == blueprint.declarations[0].span
                    && second == blueprint.declarations[1].span
        ));
    }
    let directions = parse_blueprint(
        "@fret(1)\nextern first: Bool = \"host.x\"\nextern readonly second: Bool = \"host.x\"\n",
    )
    .unwrap();
    assert!(matches!(
        generate(&directions, &Options::default()),
        Err(Error::ConflictingExtern { .. })
    ));
    let source = "@fret(1)\n\nextern first: Int = \"host.x\"\nextern second: Int = \"host.x\"\n";
    let result = generate(&parse_blueprint(source).unwrap(), &Options::default()).unwrap();
    assert_eq!(result.code.matches("pub host_x:").count(), 1);
}

#[test]
fn paths_intern_keeps_its_arity_for_empty_global_and_scoped_manifests() {
    for (source, namespace) in [
        ("@fret(1)\n", "_namespace"),
        (
            "@fret(1)\n\nextern host_x: Int = \"host.x\"\n",
            "_namespace",
        ),
        ("@fret(1)\n\nstate local_x: Int = 0\n", "namespace"),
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
        r#"@fret(1)

template Editor {
    param inout! value: Value
    text_input {
        value <=> value
    }
}
template Main {
    Editor(value <=> model.draft)
    text {
        value: model.label
    }
}
template Other {
    text_input {
        value <=> model.label
    }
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
    const ROOT: &str = "@fret(1)\n\nimport \"@kit/assets/widget.fret\" as widgets\nimport \"@kit/assets/widget.fret\" as other\n";
    struct Provider {
        pending: bool,
    }
    impl AssetProvider for Provider {
        fn fetch(&mut self, uri: &str) -> AssetStatus {
            let source = match uri {
                "root.fret" => ROOT,
                "@kit/assets/widget.fret" if self.pending => return AssetStatus::Pending,
                "@kit/assets/widget.fret" => {
                    "@fret(1)\n\nexport import \"parts/common.fret\"\nextern host_ready: Bool = \"host.ready\"\nstate open: Bool = false\naction kit_open() = \"kit.open\"\n"
                }
                "@kit/assets/parts/common.fret" => "@fret(1)\n\nexport theme dark {\n}\n",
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
        manifest,
    } = generate_with_provider(&mut provider, &root, &options)
        .unwrap()
        .unwrap();
    assert!(output.contains("pub const HOST_READY: &str = \"host.ready\";"));
    assert!(output.contains("pub const WIDGETS_DARK: &str = \"widgets::dark\";"));
    assert!(output.contains("pub const OTHER_DARK: &str = \"other::dark\";"));
    assert!(output.contains("pub const KIT_OPEN: &str = \"kit.open\";"));
    assert!(
        manifest
            .dependencies
            .iter()
            .any(|pin| pin.namespace == "widgets")
    );
    assert_eq!(manifest.dependencies[0].uri, root);
    assert_eq!(
        dependencies
            .iter()
            .map(AssetUri::as_str)
            .collect::<Vec<_>>(),
        [
            "@kit/assets/parts/common.fret",
            "@kit/assets/widget.fret",
            "root.fret"
        ]
    );
}
