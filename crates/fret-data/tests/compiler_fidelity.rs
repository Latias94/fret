use fret_compiler::{CompileOptions, MemoryPackageFs, Severity, compile_package};
use fret_core::{PointerButton, PointerId, UiTree, input::PointerCapture, layout::AxisSizing};
use fret_data::{
    DataStore, UiValue,
    omega::{OmegaBundle, OmegaMountOptions},
    parse_blueprint, parse_blueprint_with_file_id,
    patch::CustomTagSpec,
    schema::{ControlMetadata, PartId, PartSpec, PropSpec, PropType, property_kind},
};
use fret_render::Color;

fn assert_error(source: &str, code: &str, at: &str) {
    let error = parse_blueprint_with_file_id(source, 19).unwrap_err();
    assert!(error.message.starts_with(code), "{error}");
    assert_eq!(error.span.file_id, 19);
    let location = &source[error.span.start..error.span.start + error.span.len];
    assert!(location.contains(at), "{location:?}: {error}");
}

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
    let source = r#"@fret(1)
export component Main() {
    picker &picker {
        frame as part input
        frame as part row
    }
}
"#;
    let blueprint = parse_blueprint(source).unwrap();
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
        let error = blueprint
            .clone()
            .compile(&[TAG.with_control_behavior(metadata)])
            .unwrap_err();
        assert!(error.message.contains(field), "{error}");
        assert!(
            error.message.contains("undeclared part `missing`"),
            "{error}"
        );
    }
    let program = blueprint
        .compile(&[TAG.with_control_behavior(METADATA)])
        .unwrap();
    assert_eq!(program.custom_tags()[0].control_metadata(), METADATA);
    let mut tree = UiTree::new();
    let mount = program
        .mount(&mut tree, &mut DataStore::new(), "Main", Default::default())
        .unwrap();
    let picker = mount.named_node("picker").unwrap();
    let parts: Vec<_> = tree
        .children(picker)
        .iter()
        .map(|&node| mount.part(node))
        .collect();
    assert_eq!(parts, [Some("input"), Some("row")]);
}

#[test]
fn checks_argument_types_inside_hidden_fills() {
    let source = r#"@fret(1)
component Label(caption: String = "Save", ...root: Props<Layout>) {
    text(caption, ...root)
}
component Panel() { col { slot footer } }
export component Main() {
    if false {
        Panel() { fill footer { Label(caption: true, w: 42px) } }
    }
}
"#;
    assert_error(source, "E205", "true");
    assert_error(
        &source.replace("caption: true, w:", "caption: \"Save\", bg:"),
        "E412",
        "bg",
    );
    assert_error(
        &source.replace("fill footer", "fill missing"),
        "E410",
        "missing",
    );
    parse_blueprint(&source.replace("caption: true", "caption: \"Save\"")).unwrap();
}

#[test]
fn checks_defaults_arguments_and_local_writes_at_the_value_span() {
    for (source, at) in [
        ("export component Main(active: Bool = 1) { row }", "1"),
        (
            "state count: Int = 1 / 2\nexport component Main() { row }",
            "1 / 2",
        ),
        (
            "export component Main() { state count: Int = false; row }",
            "false",
        ),
        (
            "component Counter(count: Int) { row }\nexport component Main() { Counter(count: 3 / 2) }",
            "3 / 2",
        ),
        (
            "export component Main() { state count: Int = 0; row { on press => set count = count == 0 } }",
            "count == 0",
        ),
        (
            "state active: Bool = true\nexport component Main() { row { on press => set active = \"off\" } }",
            "off",
        ),
    ] {
        assert_error(&format!("@fret(1)\n{source}"), "E205", at);
    }
}

#[test]
fn imported_component_diagnostics_point_to_the_callers_argument() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'fidelity'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    );
    fs.insert_text(
        "src/controls.fret",
        "@fret(1)\nexport component Toggle(checked: Bool) { text(checked ? \"On\" : \"Off\") }\n",
    );
    let source = r#"@fret(1)
import "./controls.fret" as ui
export component Main() { ui::Toggle(checked: "yes") }
"#;
    fs.insert_text("src/main.fret", source);
    let output = compile_package(&fs, "", None, &CompileOptions::default());
    assert!(output.fretb.is_none());
    let error = output
        .diagnostics
        .iter()
        .find(|d| d.severity == Severity::Error)
        .unwrap();
    assert_eq!(
        (error.code.as_str(), error.path.as_str()),
        ("E205", "src/main.fret"),
        "{error:?}"
    );
    let (start, end) = error.span.unwrap();
    assert!(
        source[start as usize..end as usize].contains("\"yes\""),
        "{error:?}"
    );

    fs.insert_text("src/main.fret", source.replace("\"yes\"", "true"));
    let bundle = OmegaBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap();
    let mut tree = UiTree::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut DataStore::new(), Default::default())
        .unwrap();
    let [toggle] = tree.children(mount.root()) else {
        panic!("expected one label")
    };
    assert_eq!(tree.text_content(*toggle).unwrap().as_str(), "On");
}

#[test]
fn slot_fallback_and_fill_use_their_lexical_owners() {
    let source = r#"@fret(1)
component Caption(label: String) { text(label) }
component Panel(label: String = "Fallback") {
    frame {
        slot body(anchor: true) { Caption(label: label) }
    }
}
export component Main(label: String = "Caller") {
    Panel &plain()
    Panel &filled() {
        fill body { Caption(label: label) }
    }
}
"#;
    let bundle = OmegaBundle::compile_single_module(source).unwrap();
    let mut tree = UiTree::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut DataStore::new(), Default::default())
        .unwrap();
    for (handle, caption) in [("plain", "Fallback"), ("filled", "Caller")] {
        let panel = mount.named_node(handle).unwrap();
        let [label] = tree.children(panel) else {
            panic!("expected one slot root")
        };
        assert_eq!(tree.text_content(*label).unwrap().as_str(), caption);
    }
    assert_error(
        &source.replace("label: String = \"Fallback\"", "label: Bool = false"),
        "E205",
        "label",
    );
}

#[test]
fn root_spread_projects_caller_properties_at_its_authored_position() {
    let bundle = OmegaBundle::compile_single_module(
        r##"@fret(1)
component Panel(...root: Props<Layout, Paint>) { frame(w: 32px, ...root, h: 15px) }
export component Main() {
    Panel &plain()
    Panel &styled(w: 75px, h: 30px, bg: #204060)
}
"##,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut DataStore::new(), Default::default())
        .unwrap();
    let px = |value| Some(AxisSizing::Fixed(fret_core::layout::Length::Px(value)));
    let plain = tree.style(mount.named_node("plain").unwrap()).unwrap();
    assert_eq!((plain.w, plain.h), (px(32.0), px(15.0)));
    let styled = tree.style(mount.named_node("styled").unwrap()).unwrap();
    assert_eq!(
        (styled.w, styled.h, styled.background),
        (px(75.0), px(15.0), Color::from_srgb8(32, 64, 96, 255))
    );
}

#[test]
fn projected_slot_arguments_keep_the_callee_type() {
    let source = r#"@fret(1)
component Format(amount: Int) { text(f"{amount}") }
component Panel(offset: Int = 2) { col { slot footer(amount: offset + 1) } }
export component Main() {
    Panel() { fill footer(amount: supplied) { Format(amount: supplied) } }
}
"#;
    parse_blueprint(source).unwrap();
    assert_error(
        &source.replace("offset: Int = 2", "offset: Number = 2.5"),
        "E205",
        "supplied",
    );
    assert_error(
        &source.replace("Panel() { fill", "Panel(offset: 2.5) { fill"),
        "E205",
        "2.5",
    );
    assert_error(
        &source.replace("amount: supplied) {", "typo: supplied) {"),
        "E410",
        "typo",
    );
}

#[test]
fn forwarded_parts_keep_their_capability_and_retained_subtree() {
    let source = r##"@fret(1)
component Handle() { frame(w: 12px, h: 20px) as export part thumb: Skin<Paint> }
component Volume() {
    row {
        Handle &grip() { export part handle = thumb }
    }
}
export component Main() { Volume &volume() }
"##;
    let mut tree = UiTree::new();
    let mount = OmegaBundle::compile_single_module(source)
        .unwrap()
        .mount("Main", &mut tree, &mut DataStore::new(), Default::default())
        .unwrap();
    let volume = mount.named_node("volume").unwrap();
    let [grip] = tree.children(volume) else {
        panic!("expected one grip")
    };
    assert_eq!(mount.part(*grip), Some("thumb"));
    assert_error(
        &source.replace("handle = thumb", "handle = thumb: Skin<Paint, Layout>"),
        "E412",
        "handle",
    );
    assert_error(
        &source.replace("handle = thumb", "handle = missing"),
        "E412",
        "missing",
    );
}

#[test]
fn descriptor_properties_are_available_only_on_the_registered_tag() {
    const PROPERTIES: &[PropSpec] = &[
        PropSpec::new("level", PropType::Scalar),
        PropSpec::new("needle-color", PropType::Color),
    ];
    let tags = [CustomTagSpec::new("meter", &[]).with_properties(PROPERTIES)];
    assert_eq!(property_kind("box", "bg", &tags), Some(PropType::Color));
    assert_eq!(
        property_kind("meter", "level", &tags),
        Some(PropType::Scalar)
    );
    assert_eq!(
        property_kind("meter", "needle-color", &tags),
        Some(PropType::Color)
    );
    assert_eq!(property_kind("box", "level", &tags), None);
}

#[test]
fn rejected_reload_preserves_capture_and_retained_part() {
    let source = r#"@fret(1)
extern readonly title: String = "host.title"
export component Main() {
    row &volume(w: 100px, h: 24px) {
        text &grip(title, w: 60px, h: 24px) as part thumb
    }
}
"#;
    let original = OmegaBundle::compile_single_module(source).unwrap();
    let replacement = OmegaBundle::compile_single_module(
        &source.replace("readonly title: String", "readonly title: Secret<String>"),
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let title = store.path("host.title");
    assert!(store.set(title, UiValue::from("Volume")));
    let options = OmegaMountOptions {
        extern_paths: &[title],
        ..Default::default()
    };
    let mut mount = original
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let root = mount.root();
    let grip = mount.named_node("grip").unwrap();
    let volume = mount.named_node("volume").unwrap();
    assert!(tree.capture_pointer(PointerCapture {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        target: grip,
        cancel_on_escape: true,
        pointer_lock: false,
    }));
    let revision = store.value_revision();
    let error = mount
        .reload(&replacement, "Main", &mut tree, &mut store, options)
        .unwrap_err();
    assert_eq!(error.diagnostic_code(), "E501");
    assert_eq!(mount.root(), root);
    assert_eq!(mount.named_node("grip"), Some(grip));
    assert_eq!(tree.children(volume), [grip]);
    assert_eq!(mount.part(grip), Some("thumb"));
    assert_eq!(
        tree.pointer_capture(PointerId::Mouse)
            .map(|capture| capture.target),
        Some(grip)
    );
    assert_eq!(store.value_revision(), revision);
    assert_eq!(tree.text_content(grip).unwrap().as_str(), "Volume");

    let widened = OmegaBundle::compile_single_module(&source.replace("100px", "120px")).unwrap();
    mount
        .reload(&widened, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.named_node("grip"), Some(grip));
    assert_eq!(
        tree.pointer_capture(PointerId::Mouse)
            .map(|capture| capture.target),
        Some(grip)
    );
    assert_eq!(tree.children(root), [volume]);
}
