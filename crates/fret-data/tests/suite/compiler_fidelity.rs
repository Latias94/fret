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
    let blueprint = parse_blueprint(
        r#"@fret(1)
template Main { picker { box @part(input) } }"#,
    )
    .unwrap();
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
        r#"
@fret(1)

template Main {
    picker {
        box @part(input)
        box @part(row) {
            item-key: "first"
        }
    }
}
"#,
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
    assert!(
        error.message.contains(message)
            || (message.contains(" requires `")
                && matches!(
                    error.message.as_str(),
                    "value does not match its declared type"
                        | "expression type does not match its declaration"
                )),
        "{error}"
    );
    let location = &source[error.span.start..error.span.start + error.span.len];
    assert!(location.contains(at), "{location:?}: {error}");
    error
}

#[test]
fn validates_arguments_in_hidden_branches_and_named_slots() {
    let source = r#"
        @fret(1)

        template Label {
            param label: String = "Save"
            forward root: Props<Layout>
            text ...root {
                value: label
            }
        }
        template Panel {
            if (has_slot("footer")) {
                slot footer
            }
        }
        template Main {
            if (false) {
                Panel() {
                    slot footer {
                        Label(lable: "Typo")
                    }
                }
            }
        }
    "#;
    compile_error(source, "unknown argument `lable`", "Typo");
    compile_error(
        &source.replace("Label(lable: \"Typo\")", "Label(width: 42px)"),
        "unknown argument `width`",
        "42px",
    );
    compile_error(
        &source.replace("Label(lable: \"Typo\")", "Label { text(\"Content\") }"),
        "template does not declare a default slot",
        "Content",
    );
    parse_blueprint(&source.replace(
        "Label(lable: \"Typo\")",
        "Label(label: \"Save\") { root { width: 42px } }",
    ))
    .unwrap()
    .compile(TEST_TAGS)
    .unwrap();
}

#[test]
fn validates_static_declaration_defaults_arguments_and_set_writes() {
    for (source, message, at) in [
        (
            r#"@fret(1)
template Main { param active: Bool = 1 }"#,
            "default of `active` requires `bool`",
            "1",
        ),
        (
            r#"@fret(1)
state count: Int = 1 / 2; template Main { }"#,
            "default of `count` requires `int`",
            "1 / 2",
        ),
        (
            r#"@fret(1)
template Main { state count: Int = false }"#,
            "default of `count` requires `int`",
            "false",
        ),
        (
            r#"
            @fret(1)

            extern host_caption: String = "host.caption"
            template Target {
                param active: Bool = false
            }
            template Main {
                if (false) {
                    Target(active: host_caption)
                }
            }
            "#,
            "argument `active` requires `bool`",
            "host_caption",
        ),
        (
            r#"
            @fret(1)

            extern host_count: Int = "host.count"
            template Target {
                param count: Int = 0
            }
            template Main {
                Target(count: host_count / 2)
            }
            "#,
            "argument `count` requires `int`, got `float`",
            "host_count / 2",
        ),
        (
            r#"
            @fret(1)

            extern host_active: Bool = "host.active"
            template Target {
                param active: Bool = false
            }
            template Main {
                Target(active: host_active ? "on" : "off")
            }
            "#,
            "argument `active` requires `bool`, got `string`",
            "host_active ?",
        ),
        (
            r#"
            @fret(1)

            template Main {
                state count: Int = 0
                button {
                    value: "Increment"
                    on click => {
                        set count = count == 0
                    }
                }
            }
            "#,
            "write to `count` requires `int`",
            "count == 0",
        ),
        (
            r#"
            @fret(1)

            state active: Bool = true
            template Main {
                button {
                    value: "Clear"
                    on click => {
                        set active = "off"
                    }
                }
            }
            "#,
            "write to `active` requires `bool`",
            "off",
        ),
        (
            r#"
            @fret(1)

            extern position: Vec3 = "position"
            template Main {
                button {
                    value: "Move"
                    on click => {
                        set position.y = true
                    }
                }
            }
            "#,
            "set requires a UI-local route",
            "set position.y",
        ),
        (
            r#"@fret(1)
template Main { param enabled: Bool = "yes" }"#,
            "default of `enabled` requires `bool`",
            "yes",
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
            AssetBytes::Static(b"@fret(1)\nexport template Toggle { param checked: Bool = false }"),
        )
        .unwrap();
    let main = r#"
@fret(1)

import "controls.fret" as ui
template Toggle {
    param checked: String = "text"
}
template Main {
    ui::Toggle(checked: "yes")
}
    "#;
    provider
        .insert("main.fret", AssetBytes::Static(main.as_bytes()))
        .unwrap();
    let uri = AssetUri::new("main.fret").unwrap();
    let LoadOutcome::Ready(source) = load_blueprint(&mut provider, &uri).unwrap() else {
        panic!("expected imported source");
    };
    let error = source.compile(TEST_TAGS).unwrap_err();
    assert!(
        error.message.contains("argument `checked` requires `bool`")
            || error.message == "value does not match its declared type",
        "{error}"
    );
    assert!(main[error.span.start..error.span.start + error.span.len].contains("yes"));
}

#[test]
fn selectors_do_not_admit_unknown_template_arguments() {
    for (style, local) in [
        ("style (box[lable]) { width: 80px }", ""),
        ("export style (text[lable]) { width: 80px }", ""),
        ("export style (box[lable]) { width: 80px }", ""),
        ("", "style (box[lable]) { width: 80px }"),
    ] {
        let mut provider = MemoryAssetProvider::default();
        let skin = format!("@fret(1)\n@style-facts {{ lable: String }}\n{style}");
        provider
            .insert("styles.fret", AssetBytes::Shared(skin.into_bytes().into()))
            .unwrap();
        let controls = format!(
            r#"
            @fret(1)
            import "styles.fret"
            @style-facts {{ lable: String }}
            {local}
            export template Card {{ param label: String = ""; box @fact(lable, label); }}
            "#,
        );
        provider
            .insert(
                "controls.fret",
                AssetBytes::Shared(controls.into_bytes().into()),
            )
            .unwrap();
        let main = r#"@fret(1)
import "controls.fret" as ui
template Main { ui::Card(lable: "Title") }
"#;
        provider
            .insert("main.fret", AssetBytes::Static(main.as_bytes()))
            .unwrap();
        let LoadOutcome::Ready(source) =
            load_blueprint(&mut provider, &AssetUri::new("main.fret").unwrap()).unwrap()
        else {
            panic!("expected imported source");
        };
        let error = source.compile(TEST_TAGS).unwrap_err();
        assert!(
            error.message.contains("unknown argument `lable`"),
            "{error}"
        );
        assert!(main[error.span.start..error.span.start + error.span.len].contains("Title"));
    }
}

#[test]
fn forwards_key_context_to_a_component_root() {
    let source = r#"
        @fret(1)

        template Outliner {
            param label: String = "Scene"
            param context: String
            box {
                key-context: context
                button &row {
                    key: "row"
                    value: "Object"
                }
            }
        }
        template Main {
            Outliner(context: "Outliner")
        }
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
fn resolves_declared_arguments_and_slot_exports_in_caller_scope() {
    let source = r#"
        @fret(1)

        action save() = "save"
        template Label {
            param caption: String
            text {
                value: caption
            }
        }
        template UseAction {
            param name: Action<Value>? = null
            param ink: Color = #123456
            button {
                value: "Save"
                on click => emit (name)()
                color: ink
            }
        }
        template Frame {
            param name: Bool = false
            box {
                slot default(name: save)
            }
        }
        template Main {
            param name: Bool = false
            Label(caption: "Still here")
            Frame() {
                slot default(name: callback) {
                    UseAction(name: callback)
                }
            }
        }
    "#;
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
    assert!(tree.trigger(
        button,
        &EventKind::Click,
        fret_core::ChangeSource::Programmatic
    ));
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let [fret_core::UiAction::Trigger { action, .. }] = actions.as_slice() else {
        panic!("expected one Save action, got {actions:?}");
    };
    assert_eq!(store.action_interner().resolve(*action), Some("save"));

    assert_eq!(
        tree.style(button).unwrap().text_color,
        fret_render::Color::from_srgb8(0x12, 0x34, 0x56, 0xff)
    );
}

#[test]
fn checks_default_slot_content_in_the_projected_scope() {
    let source = r#"
        @fret(1)

        template Caption {
            param label: String = ""
            text {
                value: label
            }
        }
        template Frame {
            param label: Bool = false
            slot default(label: "Ready") {
                Caption(label: label)
            }
        }
        template Main {
            Frame()
        }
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
        &source.replace("label: \"Ready\"", "label: true"),
        "argument `label` requires `string`, got `bool`",
        "label",
    );
}

#[test]
fn checks_types_of_slot_exports_in_the_callers_content() {
    let source = r#"
        @fret(1)

        template Target {
            param amount: Int = 0
        }
        template Frame {
            param offset: Int = 2
            param count: Int = 1
            box {
                slot footer(amount: count + offset)
            }
        }
        template Main {
            param amount: Bool = false
            Frame() {
                slot footer(amount: supplied) {
                    Target(amount: supplied)
                }
            }
        }
    "#;
    parse_blueprint(source).unwrap().compile(TEST_TAGS).unwrap();
    compile_error(
        &source.replace("param offset: Int = 2", "param offset: Number = 2.5"),
        "argument `amount` requires `int`, got `float`",
        "supplied",
    );
    compile_error(
        &source.replace("Frame() {", "Frame(offset: 2.5) {"),
        "argument `offset` requires `int`, got `float`",
        "2.5",
    );
}

#[test]
fn checks_types_of_reprojected_slot_exports() {
    let source = r#"
        @fret(1)

        extern host_offset: Number = "host.offset"
        template Target {
            param amount: Int = 0
        }
        template Inner {
            box {
                slot content(offset: host_offset)
            }
        }
        template Outer {
            Inner() {
                slot content(offset: exported) {
                    let amount = exported + 1
                    slot footer(amount: amount)
                }
            }
        }
        template Main {
            Outer() {
                slot footer(amount: supplied) {
                    Target(amount: supplied)
                }
            }
        }
    "#;
    compile_error(
        source,
        "argument `amount` requires `int`, got `float`",
        "supplied",
    );
    parse_blueprint(&source.replace("host_offset: Number", "host_offset: Int"))
        .unwrap()
        .compile(TEST_TAGS)
        .unwrap();
    compile_error(
        &source.replace(
            "slot content(offset: exported)",
            "slot content(typo: exported)",
        ),
        "unknown export `typo` on slot `content`",
        "typo",
    );
}

#[test]
fn reports_unknown_properties_during_style_compilation() {
    compile_error(
        r#"
@fret(1)

theme dark {
    style (.assets) {
        bogus-property: "start"
    }
}
template Main {
}
"#,
        "unknown style property `bogus-property`",
        "bogus-property:",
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
    let missing = parse_blueprint(
        r#"@fret(1)
template Main { meter }"#,
    )
    .unwrap()
    .compile(&tags)
    .unwrap_err();
    assert!(missing.message.contains("requires `needle-color`"));

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = parse_blueprint(
        r##"
@fret(1)

style (.level) {
    level: 4
}
template Main {
    meter {
        class: "level"
        needle-color: "#123456"
    }
}
"##,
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
        @fret(1)

        template Inner {
            slider {
                box @part(track)
                box @part(thumb)
            }
        }
        template Main {
            slider &outer {
                box @part(track)
                Inner()
            }
        }
    "#;
    compile_error(source, "requires part `thumb`", "slider &outer");
    compile_error(
        r#"
        @fret(1)

        template Main {
            split_pane {
                box @part(divider)
                if (host.alternate) {
                    box &first @part(pane)
                }
                else {
                    box &second @part(pane)
                }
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
        @fret(1)

        template SliderFrame {
            slider {
                box @part(track) {
                    slot default {
                        box @part(thumb)
                    }
                }
            }
        }
        template Main {
            SliderFrame()
        }
    "#;
    for source in [
        source.to_owned(),
        source.replace("SliderFrame()", "SliderFrame() { box @part(thumb) }"),
    ] {
        parse_blueprint(&source)
            .unwrap()
            .compile(TEST_TAGS)
            .unwrap();
    }
    for source in [
        source.replace("SliderFrame()", "SliderFrame() { box @part(handle) }"),
        source.replace("SliderFrame()", "SliderFrame() { slot default {} }"),
        source.replace(
            "slot default {\n                        box @part(thumb)\n                    }",
            "slot default",
        ),
    ] {
        compile_error(&source, "requires part `thumb`", "slider");
    }
}

#[test]
fn static_widget_parts_follow_a_projected_template_through_a_wrapper() {
    let source = r#"
        @fret(1)

        template Thumb {
            box @part(thumb)
        }
        template SliderFrame {
            slider {
                box @part(track) {
                    slot default {
                        box @part(thumb)
                    }
                }
            }
        }
        template Main {
            SliderFrame() {
                Thumb()
            }
        }
    "#;
    parse_blueprint(source).unwrap().compile(TEST_TAGS).unwrap();
    let invalid = source.replace(
        "template Thumb {\n            box @part(thumb)\n",
        "template Thumb {\n            box @part(fill)\n",
    );
    compile_error(&invalid, "requires part `thumb`", "slider");
}

#[test]
fn static_widget_parts_follow_reprojected_slots_and_resolved_slot_guards() {
    let source = r#"
        @fret(1)

        template Track {
            box @part(track) {
                if (has_slot("handle")) {
                    slot handle
                }
                else {
                    box @part(thumb)
                }
            }
        }
        template SliderFrame {
            slider {
                Track() {
                    slot handle {
                        slot thumb {
                            box @part(thumb)
                        }
                    }
                }
            }
        }
        template Main {
            SliderFrame() {
                slot thumb {
                    box &grip @part(thumb)
                }
            }
        }
    "#;
    parse_blueprint(source).unwrap().compile(TEST_TAGS).unwrap();
    compile_error(
        &source.replace("&grip @part(thumb)", "&grip @part(handle)"),
        "requires part `thumb`",
        "slider",
    );
}

#[test]
fn a_failed_dynamic_part_reload_preserves_the_active_capture() {
    let source = r#"
        @fret(1)

        template Track {
            box @part(track) {
                width: 100px
                height: 24px
                slot thumb
            }
        }
        template Main {
            slider &volume {
                key: "volume"
                width: 100px
                height: 24px
                value <=> volume
                Track() {
                    slot thumb {
                        box &grip @part(name: thumb_part) {
                            key: "grip"
                            width: 12px
                            height: 24px
                        }
                    }
                }
                slider &nested {
                    display: "none"
                    box @part(track)
                    box @part(thumb)
                }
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
            source.replace("name: thumb_part", "name: replacement_part"),
            "requires part `thumb`",
        ),
        (
            source.replace(
                "                slot thumb\n            }",
                "            }\n            box @part(name: replacement_parent) { slot thumb }",
            ),
            "part `thumb` must be a direct child of `slider` or its `track` part",
        ),
    ] {
        let source = parse_blueprint(&candidate.replacen(
            "@fret(1)",
            "@fret(1)\nstate discarded: Int = 1",
            1,
        ))
        .unwrap();
        let error = patch_blueprint(&mut tree, &mut store, &mut mounted, source).unwrap_err();
        assert!(error.message.contains(message), "{error}");
        assert_eq!(tree.find_by_key(slider, "grip"), Some(grip));
        assert_eq!(mounted.part(grip), Some("thumb"));
        assert_eq!(tree.pointer_capture(PointerId::Mouse).unwrap().target, grip);
        assert!(
            store
                .find_path(&mounted.namespace().qualify("discarded"))
                .is_none()
        );
        assert!(mounted.take_delta(&mut store).sessions_reset.is_empty());
    }
}
