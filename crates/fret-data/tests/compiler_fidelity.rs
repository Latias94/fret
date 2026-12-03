use fret_core::{
    ContextTag, EventKind, PointerButton, PointerId, SeatId, UiTree, UiValue, input::PointerCapture,
};
use fret_data::{
    BlueprintError, DataStore, ValueKind,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint},
    parse_blueprint,
    patch::{
        CustomPropSpec, CustomTagSpec, MountOptions, mount_blueprint_with_tags, patch_blueprint,
    },
    schema::{
        BUILTIN_TAGS, ControlMetadata, PartId, PartPlacement, PartSpec, PropSpec, PropType,
        property_kind,
    },
};

const TEST_TAGS: &[CustomTagSpec] = &[
    CustomTagSpec::new("slider", &[])
        .with_properties(&[PropSpec::new("value", PropType::Scalar)])
        .with_parts(&[
            PartSpec::required("track").with_placement(PartPlacement::DirectChild),
            PartSpec::required("thumb")
                .with_placement(PartPlacement::DirectChildOrChildOf("track")),
        ]),
    CustomTagSpec::new("split_pane", &[]).with_parts(&[
        PartSpec::at_least("pane", 2).with_placement(PartPlacement::DirectChild),
        PartSpec::required("divider").with_placement(PartPlacement::DirectChild),
    ]),
];

#[test]
fn control_descriptor_references_must_name_declared_parts() {
    const INPUT: PartId = PartId("input");
    const ROW: PartId = PartId("row");
    const MISSING: PartId = PartId("missing");
    const TAG: CustomTagSpec = CustomTagSpec::new("picker", &[])
        .with_parts(&[PartSpec::required("input"), PartSpec::optional("row")]);
    const METADATA: ControlMetadata = ControlMetadata {
        focus_owner: Some(INPUT),
        active_descendant_target: Some(ROW),
        keyed_parts: &[ROW],
        visual_outputs: &["data-count"],
        parked_input_keepalive: true,
    };
    let blueprint = parse_blueprint("template Main { picker { box part=input; }; }").unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::default();
    for (metadata, field) in [
        (
            ControlMetadata {
                focus_owner: Some(MISSING),
                ..METADATA
            },
            "focus_owner",
        ),
        (
            ControlMetadata {
                active_descendant_target: Some(MISSING),
                ..METADATA
            },
            "active_descendant_target",
        ),
        (
            ControlMetadata {
                keyed_parts: &[MISSING],
                ..METADATA
            },
            "keyed_parts",
        ),
    ] {
        let tags = [TAG.with_control_behavior(metadata)];
        let error = blueprint.clone().compile(&tags).unwrap_err();
        assert!(error.message.contains(field), "{error}");
        assert!(
            error.message.contains("undeclared part `missing`"),
            "{error}"
        );
        let mount_error = mount_blueprint_with_tags(
            &mut tree,
            &mut store,
            blueprint.clone(),
            "Main",
            None,
            &tags,
        )
        .unwrap_err();
        assert_eq!(mount_error.message, error.message);
    }

    let tags = [TAG.with_control_behavior(METADATA)];
    let mut mount =
        mount_blueprint_with_tags(&mut tree, &mut store, blueprint, "Main", None, &tags).unwrap();
    let replacement = parse_blueprint(
        "template Main { picker { box part=input; box part=row item-key=first; }; }",
    )
    .unwrap();
    patch_blueprint(&mut tree, &mut store, &mut mount, replacement).unwrap();
    assert_eq!(mount.module().custom_tags()[0].control_metadata(), METADATA);
}

fn compile_error(source: &str, message: &str, at: &str) -> BlueprintError {
    let error = parse_blueprint(source)
        .unwrap()
        .compile(TEST_TAGS)
        .unwrap_err();
    assert!(error.message.contains(message), "{error}");
    let location = &source[error.span.start..error.span.start + error.span.len];
    assert!(location.contains(at), "{location:?}: {error}");
    error
}

#[test]
fn validates_arguments_in_hidden_branches_and_named_slots() {
    let source = r#"
        template Label { param label "Save"; text "{label}" ...rest; }
        template Panel { if "{has_slot('footer')}" { slot footer; }; }
        template Main {
            if "{false}" {
                use Panel {
                    slot footer { use Label lable="Typo"; }
                }
            }
        }
    "#;
    compile_error(source, "unknown argument `lable`", "lable=");
    parse_blueprint(&source.replace("lable=\"Typo\"", "label=\"Save\" width=42"))
        .unwrap()
        .compile(TEST_TAGS)
        .unwrap();
}

#[test]
fn validates_static_declaration_defaults_arguments_and_set_writes() {
    for (source, message, at) in [
        (
            r#"template Main { param active: bool = 1; }"#,
            "default of `active` requires `bool`",
            "1",
        ),
        (
            r#"state count: int = "{1 / 2}"; template Main {}"#,
            "default of `count` requires `int`",
            "{1 / 2}",
        ),
        (
            r#"template Main { state count: int = #false; }"#,
            "default of `count` requires `int`",
            "#false",
        ),
        (
            r#"
            extern "host.caption" string
            template Target { param active: bool = #false; }
            template Main { if "{false}" { use Target active="{host.caption}"; }; }
            "#,
            "argument `active` requires `bool`",
            "active=",
        ),
        (
            r#"
            extern "host.count" int
            template Target { param count: int = 0; }
            template Main { use Target count="{host.count / 2}"; }
            "#,
            "argument `count` requires `int`, got `float`",
            "count=",
        ),
        (
            r#"
            extern "host.active" bool
            template Target { param active: bool = #false; }
            template Main { use Target active="{host.active ? 'on' : 'off'}"; }
            "#,
            "argument `active` requires `bool`, got `string`",
            "active=",
        ),
        (
            r#"
            template Main {
                state count: int = 0
                button "Increment" { on click { set "count" "{count == 0}"; }; }
            }
            "#,
            "write to `count` requires `int`",
            "{count == 0}",
        ),
        (
            r#"
            state active: bool = #true
            template Main { button "Clear" { on click { set "active" "{'off'}"; }; }; }
            "#,
            "write to `active` requires `bool`",
            "{'off'}",
        ),
        (
            r#"
            extern "position" vec3
            template Main { button "Move" { on click { set "position.y" "{true}"; }; }; }
            "#,
            "write to `position.y` requires a number",
            "{true}",
        ),
        (
            r#"template Main { param enabled: boolean = #true; }"#,
            "unknown type `boolean`",
            "boolean",
        ),
    ] {
        compile_error(source, message, at);
    }
}

#[test]
fn checks_the_signature_of_an_imported_template() {
    let mut provider = MemoryAssetProvider::default();
    provider
        .insert(
            "controls.fret",
            AssetBytes::Static(b"export template Toggle { param checked: bool = #false; }"),
        )
        .unwrap();
    let main = r#"
        import "controls.fret" as=ui
        template Toggle { param checked: string = "text"; }
        template Main { use "ui::Toggle" checked="yes"; }
    "#;
    provider
        .insert("main.fret", AssetBytes::Static(main.as_bytes()))
        .unwrap();
    let uri = AssetUri::new("main.fret").unwrap();
    let LoadOutcome::Ready(source) = load_blueprint(&mut provider, &uri).unwrap() else {
        panic!("expected imported source");
    };
    let error = source.compile(TEST_TAGS).unwrap_err();
    assert!(error.message.contains("argument `checked` requires `bool`"));
    assert!(main[error.span.start..error.span.start + error.span.len].contains("checked=\"yes\""));
}

#[test]
fn selector_arguments_follow_the_receiving_nodes_file_and_tag() {
    for (private_or_exported, local, accepts) in [
        (r#"style "box[lable]" { width 80; }"#, "", false),
        (r#"export style "text[lable]" { width 80; }"#, "", false),
        (r#"export style "box[lable]" { width 80; }"#, "", true),
        ("", r#"style "box[lable]" { width 80; }"#, true),
    ] {
        let mut provider = MemoryAssetProvider::default();
        provider
            .insert(
                "styles.fret",
                AssetBytes::Static(private_or_exported.as_bytes()),
            )
            .unwrap();
        let controls = format!(
            r#"
            import "styles.fret"
            {local}
            export template Card {{ param label ""; box ...rest; }}
            "#,
        );
        provider
            .insert(
                "controls.fret",
                AssetBytes::Shared(controls.into_bytes().into()),
            )
            .unwrap();
        let main = r#"
            import "controls.fret" as=ui
            style "box[lable]" { height 20; }
            template Main { use "ui::Card" lable="Title"; }
        "#;
        provider
            .insert("main.fret", AssetBytes::Static(main.as_bytes()))
            .unwrap();
        let LoadOutcome::Ready(source) =
            load_blueprint(&mut provider, &AssetUri::new("main.fret").unwrap()).unwrap()
        else {
            panic!("expected imported source");
        };
        let result = source.compile(TEST_TAGS);
        if accepts {
            let mut tree = UiTree::new();
            let mounted = result
                .unwrap()
                .mount(
                    &mut tree,
                    &mut DataStore::new(),
                    "Main",
                    MountOptions::default(),
                )
                .unwrap();
            let node = tree.children(mounted.root())[0];
            assert_eq!(
                tree.style(node).unwrap().width,
                fret_core::layout::Length::Px(80.0)
            );
        } else {
            let error = result.unwrap_err();
            assert!(
                error.message.contains("unknown argument `lable`"),
                "{error}"
            );
            assert!(main[error.span.start..error.span.start + error.span.len].contains("lable="));
        }
    }
}

#[test]
fn forwards_key_context_to_a_component_root() {
    let source = r#"
        template Outliner {
            param label "Scene"
            box ...rest { button "Object" id=row; }
        }
        template Main { use Outliner key-context=Outliner; }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = parse_blueprint(source)
        .unwrap()
        .compile(TEST_TAGS)
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let row = tree.find_by_key(mounted.root(), "row").unwrap();
    let context = tree
        .capture_command_context(mounted.root(), SeatId::PRIMARY, Some(row))
        .unwrap();
    assert_eq!(context.tags(), &[ContextTag("Outliner".into())]);
}

#[test]
fn keeps_implicit_arguments_and_resolves_typed_slot_arguments_in_caller_scope() {
    let source = r##"
        action "save"
        template Label { text "{caption}"; }
        template UseAction {
            param name: action = #null
            param ink: color = "#123456"
            button "Save" on-click="{name}" color="{ink}"
        }
        template Frame { param name: bool = #false; box { slot default name="{'save'}"; }; }
        template Main {
            param name: bool = #false
            use Label caption="Still here"
            use Frame { use UseAction name="{name}"; }
        }
    "##;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = parse_blueprint(source)
        .unwrap()
        .compile(TEST_TAGS)
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let [label, frame]: [_; 2] = tree.children(mounted.root()).try_into().unwrap();
    assert_eq!(
        tree.kind(label),
        Some(&fret_core::NodeKind::Text("Still here".into()))
    );
    let button = tree.children(frame)[0];
    let action = mounted.event_action(button, &EventKind::Click).unwrap();
    assert_eq!(store.action_interner().resolve(action), Some("save"));

    assert_eq!(
        tree.style(button).unwrap().text_color,
        fret_render::Color::from_srgb8(0x12, 0x34, 0x56, 0xff)
    );
}

#[test]
fn checks_default_slot_content_in_the_projected_scope() {
    let source = r#"
        template Caption { param label: string = ""; text "{label}"; }
        template Frame {
            param label: bool = #false
            slot default label="Ready" { use Caption label="{label}"; }
        }
        template Main { use Frame; }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = parse_blueprint(source)
        .unwrap()
        .compile(TEST_TAGS)
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let caption = tree.children(mounted.root())[0];
    assert_eq!(
        tree.kind(caption),
        Some(&fret_core::NodeKind::Text("Ready".into()))
    );
    compile_error(
        &source.replace("label=\"Ready\"", "label=#true"),
        "argument `label` requires `string`, got `bool`",
        "label=\"{label}\"",
    );
}

#[test]
fn checks_types_of_slot_exports_in_the_callers_content() {
    let source = r#"
        template Target { param amount: int = 0; }
        template Frame {
            param offset 2
            param count: int = 1
            box { slot footer amount="{count + offset}"; }
        }
        template Main {
            param amount: bool = #false
            use Frame {
                slot footer { use Target amount="{amount}"; }
            }
        }
    "#;
    parse_blueprint(source).unwrap().compile(TEST_TAGS).unwrap();
    compile_error(
        &source.replace("param offset 2", "param offset 2.5"),
        "argument `amount` requires `int`, got `float`",
        "amount=\"{amount}\"",
    );
    compile_error(
        &source.replace("use Frame {", "use Frame offset=2.5 {"),
        "argument `amount` requires `int`, got `float`",
        "amount=\"{amount}\"",
    );
}

#[test]
fn checks_types_of_reprojected_slot_exports() {
    let source = r#"
        extern "host.offset" float
        template Target { param amount: int = 0; }
        template Inner {
            box { slot content offset="{host.offset}"; }
        }
        template Outer {
            use Inner { slot content { slot footer amount="{offset + 1}"; }; }
        }
        template Main {
            use Outer { slot footer { use Target amount="{amount}"; }; }
        }
    "#;
    compile_error(
        source,
        "argument `amount` requires `int`, got `float`",
        "amount=\"{amount}\"",
    );
    parse_blueprint(&source.replace("\"host.offset\" float", "\"host.offset\" int"))
        .unwrap()
        .compile(TEST_TAGS)
        .unwrap();
}

#[test]
fn reports_unknown_properties_during_style_compilation() {
    compile_error(
        "theme Dark { style .assets { bogus-property start; }; }; template Main {}",
        "unknown style property `bogus-property`",
        "bogus-property start",
    );
}

#[test]
fn descriptors_cover_builtin_and_registered_properties() {
    let tags = [CustomTagSpec::new(
        "meter",
        &[CustomPropSpec {
            name: "level",
            kind: ValueKind::I64,
            required: false,
        }],
    )
    .with_properties(&[PropSpec {
        name: "needle-color",
        kind: PropType::Color,
        required: true,
    }])];
    assert!(BUILTIN_TAGS.iter().any(|spec| spec.tag == "box"));
    assert_eq!(property_kind("box", "bg", &tags), Some(PropType::Color));
    assert_eq!(
        property_kind("meter", "level", &tags),
        Some(PropType::Value(ValueKind::I64))
    );
    assert_eq!(property_kind("box", "level", &tags), None);
    let slider = TEST_TAGS.iter().find(|spec| spec.tag == "slider").unwrap();
    assert!(
        slider
            .parts()
            .iter()
            .any(|part| part.name == "thumb" && part.min_count == 1)
    );
    let missing = parse_blueprint("template Main { meter; }")
        .unwrap()
        .compile(&tags)
        .unwrap_err();
    assert!(missing.message.contains("requires `needle-color`"));

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = parse_blueprint(
        r##"style .level { level 4; }; template Main { meter class=level needle-color="#123456"; }"##,
    )
    .unwrap()
    .compile(&tags)
    .unwrap()
    .mount(&mut tree, &mut store, "Main", MountOptions::default())
    .unwrap();
    let meter = tree.children(mounted.root())[0];
    assert_eq!(mounted.active_prop(&store, meter, "level"), Some(4.into()));
    assert_eq!(
        mounted.active_prop(&store, meter, "needle-color"),
        Some(UiValue::Color(fret_render::Color::from_srgb8(
            0x12, 0x34, 0x56, 0xff,
        )))
    );
}

#[test]
fn static_widget_parts_respect_nested_controllers() {
    let source = r#"
        template Inner {
            slider { box part=track; box part=thumb; }
        }
        template Main {
            slider id=outer {
                box part=track
                use Inner
            }
        }
    "#;
    compile_error(source, "requires part `thumb`", "slider id=outer");
    compile_error(
        r#"
        template Main {
            split_pane {
                box part=divider
                if "{host.alternate}" { box id=first part=pane; }
                else { box id=second part=pane; }
            }
        }
        "#,
        "requires at least 2 `pane` parts",
        "split_pane",
    );
}

#[test]
fn static_widget_parts_substitute_slot_content_and_fallback() {
    let source = r#"
        template SliderFrame {
            slider {
                box part=track {
                    slot default { box part=thumb; }
                }
            }
        }
        template Main { use SliderFrame; }
    "#;
    for source in [
        source.to_owned(),
        source.replace("use SliderFrame;", "use SliderFrame { box part=thumb; }"),
    ] {
        parse_blueprint(&source)
            .unwrap()
            .compile(TEST_TAGS)
            .unwrap();
    }
    for source in [
        source.replace("use SliderFrame;", "use SliderFrame { box part=handle; }"),
        source.replace("use SliderFrame;", "use SliderFrame { slot default {}; }"),
        source.replace("slot default { box part=thumb; }", "slot default;"),
    ] {
        compile_error(&source, "requires part `thumb`", "slider");
    }
}

#[test]
fn static_widget_parts_follow_merge_props_through_a_wrapper() {
    let source = r#"
        template Thumb { box; }
        template SliderFrame {
            slider {
                box part=track { slot default merge-props=#true part=thumb { box part=thumb; }; }
            }
        }
        template Main { use SliderFrame { use Thumb; }; }
    "#;
    parse_blueprint(source).unwrap().compile(TEST_TAGS).unwrap();
    let invalid = source.replace(
        "template Thumb { box; }",
        "template Thumb { box part=fill; }",
    );
    compile_error(&invalid, "requires part `thumb`", "slider");
}

#[test]
fn static_widget_parts_follow_reprojected_slots_and_resolved_slot_guards() {
    let source = r#"
        template Track {
            box part=track {
                if "{has_slot('handle')}" { slot handle; }
                else { box part=thumb; }
            }
        }
        template SliderFrame {
            slider {
                use Track { slot handle { slot thumb { box part=thumb; }; }; }
            }
        }
        template Main { use SliderFrame { slot thumb { box id=grip part=thumb; }; } }
    "#;
    parse_blueprint(source).unwrap().compile(TEST_TAGS).unwrap();
    compile_error(
        &source.replace("id=grip part=thumb", "id=grip part=handle"),
        "requires part `thumb`",
        "slider",
    );
}

#[test]
fn a_failed_dynamic_part_reload_preserves_the_active_capture() {
    let source = r#"
        template Track {
            box part=track width=100 height=24 { slot thumb; }
        }
        template Main {
            slider id=volume width=100 height=24 bind:value="{volume}" {
                use Track {
                    slot thumb { box id=grip part="{thumb_part}" width=12 height=24; }
                }
                slider id=nested display=none { box part=track; box part=thumb; }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let value = store.path("volume");
    let valid_part = store.path("thumb_part");
    let invalid_part = store.path("replacement_part");
    let invalid_parent = store.path("replacement_parent");
    assert!(store.set(value, UiValue::F64(0.25)));
    assert!(store.set(valid_part, "thumb".into()));
    assert!(store.set(invalid_part, "handle".into()));
    assert!(store.set(invalid_parent, "decoration".into()));
    let mut mounted = parse_blueprint(source)
        .unwrap()
        .compile(TEST_TAGS)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let root = mounted.root();
    let slider = tree.find_by_key(root, "volume").unwrap();
    let grip = tree.find_by_key(slider, "grip").unwrap();
    let _ = mounted.take_delta(&mut store);
    assert!(tree.capture_pointer(PointerCapture {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        target: grip,
        cancel_on_escape: true,
        pointer_lock: false,
    }));
    for (candidate, message) in [
        (
            source.replace("{thumb_part}", "{replacement_part}"),
            "requires part `thumb`",
        ),
        (
            source.replace(
                "box part=track width=100 height=24 { slot thumb; }",
                "box part=track width=100 height=24; box part=\"{replacement_parent}\" { slot thumb; }",
            ),
            "part `thumb` must be a direct child of `slider` or its `track` part",
        ),
    ] {
        let source = parse_blueprint(&format!("state discarded: int = 1\n{candidate}")).unwrap();
        let error = patch_blueprint(&mut tree, &mut store, &mut mounted, source).unwrap_err();
        assert!(error.message.contains(message), "{error}");
        assert_eq!(tree.find_by_key(slider, "grip"), Some(grip));
        assert_eq!(mounted.part(grip), Some("thumb"));
        assert_eq!(tree.pointer_capture(PointerId::Mouse).unwrap().target, grip);
        assert!(store.find_path(&mounted.namespace().qualify("discarded")).is_none());
        assert!(mounted.take_delta(&mut store).sessions_reset.is_empty());
    }
}
