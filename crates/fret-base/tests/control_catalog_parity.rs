//! Parity between the compiler's headless control contracts and both Base mount paths.

use std::collections::BTreeSet;

use fret_base::{
    BaseRuntime, CONTROL_TAGS, ControlEvent, ControlInput, PartId, PortMode,
    builtin_descriptor_catalog,
};
use fret_core::{
    ChangeSource, CommitPolicy, InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, SeatId,
    UiAction, UiTree, WriteBinding,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    BlueprintError, DataStore, UiBlueprint, UiValue, parse_blueprint,
    patch::{MountOptions, MountedBlueprint},
    runtime::{BundleMountOptions, FretBundle, MountedBundle},
    schema::{BindingMode, Placement, TagDescriptor},
};

fn compiler_catalog<'a>(
    source: &str,
    descriptors: impl IntoIterator<Item = &'a TagDescriptor>,
) -> Result<UiBlueprint, BlueprintError> {
    let manifest = "\
[package]
name = 'catalog_parity'
version = '1.0.0'
role = 'app'
entry = 'main.fret'
[controls]
catalog = 'controls.json'
";
    let catalog = descriptors
        .into_iter()
        .map(TagDescriptor::canonical_json)
        .collect::<Vec<_>>()
        .join(",");
    UiBlueprint::from_package_files(
        "",
        [
            ("fret.toml", manifest.to_owned()),
            ("main.fret", source.to_owned()),
            ("controls.json", format!("[{catalog}]")),
        ]
        .map(|(path, contents)| (path.to_owned(), contents.into_bytes())),
    )
}

#[test]
fn exported_control_descriptors_match_runtime_and_are_enforced_by_the_compiler() {
    let catalog = builtin_descriptor_catalog().unwrap();
    let runtime_keys: BTreeSet<_> = CONTROL_TAGS.iter().map(|spec| spec.tag).collect();
    assert_eq!(runtime_keys.len(), CONTROL_TAGS.len());
    assert_eq!(
        runtime_keys,
        catalog
            .iter()
            .map(|descriptor| descriptor.key.as_str())
            .collect()
    );
    for spec in CONTROL_TAGS {
        let tag = spec.tag;
        catalog
            .validate_runtime(spec, "fret-base")
            .unwrap_or_else(|error| panic!("{tag}: {error}"));
        let authored = catalog.get("fret-base", tag).unwrap();
        let runtime = spec.descriptor("fret-base", authored.contract, &authored.behavior);
        assert_eq!(
            authored.parts, runtime.parts,
            "{tag}: part names, placement and cardinality"
        );
        assert_eq!(
            authored.properties, runtime.properties,
            "{tag}: canonical properties, types and binding modes"
        );
        assert_eq!(
            authored.ports, runtime.ports,
            "{tag}: write and commit contracts"
        );
        assert_eq!(authored.events, runtime.events, "{tag}: event signatures");
        assert_eq!(authored.outputs, runtime.outputs, "{tag}: output contracts");

        // Compiling a bare tag exercises the compiler's JSON reader and lookup.
        // Required descendant parts must produce one diagnostic per missing part.
        let source = format!("@fret(1)\nexport component Main() {{ {tag} }}\n");
        let result = compiler_catalog(&source, [authored]);
        let required: Vec<_> = authored
            .parts
            .iter()
            .filter(|part| {
                part.placement != Placement::Root
                    && part.min > 0
                    && part
                        .required_when
                        .as_deref()
                        .is_none_or(|part| part == "root")
            })
            .collect();
        if required.is_empty() && authored.properties.iter().all(|prop| !prop.required) {
            result.unwrap_or_else(|error| panic!("{tag}: {error:#?}"));
        } else {
            let error =
                result.expect_err("the compiler must enforce required parts and properties");
            for part in required {
                let message = format!("`{tag}` requires part `{}`", part.id);
                assert!(
                    error
                        .diagnostics
                        .iter()
                        .any(|issue| issue.message.contains(&message)),
                    "{tag}: {message}: {error:#?}"
                );
            }
            for prop in authored.properties.iter().filter(|prop| prop.required) {
                let name = prop.key.replace('-', "_");
                let message = format!("`{tag}` requires property `{name}`");
                assert!(
                    error
                        .diagnostics
                        .iter()
                        .any(|issue| issue.message.contains(&message)),
                    "{tag}: {message}: {error:#?}"
                );
            }
        }
    }
}

#[test]
fn the_compiler_recognizes_exactly_the_base_controls_and_core_editors() {
    // The compiler keeps its native recognition table private. Read only the
    // tag patterns in `Controller::for_tag` so this also detects compiler-only tags.
    let compiler = include_str!("../../fret-compiler/src/typecheck/nodes.rs");
    let (_, lookup) = compiler.split_once("fn for_tag(tag: &str)").unwrap();
    let (_, patterns) = lookup.split_once("Some(match tag {").unwrap();
    let (patterns, _) = patterns.split_once("_ => return None,").unwrap();
    let canonical = |name: &str| {
        let name = if name == "base_button" {
            "button"
        } else {
            name
        };
        name.bytes()
            .filter(|byte| !matches!(byte, b'_' | b'-'))
            .map(|byte| char::from(byte.to_ascii_lowercase()))
            .collect::<String>()
    };
    let names: BTreeSet<_> = patterns.split('"').skip(1).step_by(2).collect();
    for spec in CONTROL_TAGS {
        assert!(
            names.contains(spec.tag),
            "missing native tag `{}`",
            spec.tag
        );
    }
    let compiler: BTreeSet<_> = names.into_iter().map(canonical).collect();
    // TextInput and TextArea are Core editors, with write settlement supplied by fret-data.
    let runtime: BTreeSet<_> = CONTROL_TAGS
        .iter()
        .map(|spec| canonical(spec.tag))
        .chain([canonical("text_input"), canonical("text_area")])
        .collect();
    assert_eq!(compiler, runtime);
}

#[test]
fn compiler_catalog_checks_property_types_write_modes_and_event_output_types() {
    let catalog = builtin_descriptor_catalog().unwrap();
    let toggle = catalog.get("fret-base", "toggle").unwrap();
    assert!(
        toggle
            .effective_property("value")
            .unwrap()
            .modes
            .contains(&BindingMode::Write)
    );
    let source = r#"@fret(1)
action observed(Bool)
export component Main() {
    state enabled: Bool = false
    out checked: Bool = &switch.value
    toggle &switch(value <=> enabled) {
        on change(next) => emit observed(next)
        frame as part trigger
    }
}
"#;
    compiler_catalog(source, [toggle]).unwrap();
    for (before, after, message) in [
        ("value <=> enabled", "value: 7", "expression type"),
        ("value <=> enabled", "disabled <=> enabled", "binding mode"),
        (
            "out checked: Bool",
            "out checked: String",
            "expression type",
        ),
        (
            "action observed(Bool)",
            "action observed(String)",
            "expression type",
        ),
        ("frame as part trigger", "frame", "requires part `trigger`"),
    ] {
        let error = compiler_catalog(&source.replace(before, after), [toggle]).unwrap_err();
        assert!(
            error
                .diagnostics
                .iter()
                .any(|issue| issue.message.contains(message)),
            "{after}: {error:#?}"
        );
    }
}

const FAMILIES: &str = r#"@fret(1)
action pressed()
export component Main() {
    state toggled: Bool = false
    state checked: Bool = false
    state slider_value: Number = 2.0
    state input_value: String = "start"
    col(w: 360px, h: 900px) {
        base_button &pressable(loading: false, size: 28px) {
            on press => emit pressed()
            frame &button_trigger(size: 24px) as part trigger
        }
        checkbox &check(value <=> checked) {
            frame &check_trigger(size: 24px) as part trigger
            frame &check_indicator(size: 8px) as part indicator
        }
        toggle &switch(value <=> toggled) {
            frame &switch_trigger(size: 24px) as part trigger
            frame &switch_icon(size: 8px) as part icon
        }
        slider &range(value <=> slider_value, min: 0, max: 10, step: 2, orientation: .vertical, w: 40px, h: 60px) {
            frame &range_track(w: 8px, h: 40px) as part track
            frame &range_thumb(size: 12px) as part thumb
        }
        tabs &pages(default_value: "first", activation: .manual) {
            row &tab_strip as part strip {
                frame &tab_button(item_key: "first", size: 24px) as part tab
            }
            frame &tab_panel(item_key: "first", size: 24px) as part panel
        }
        select &choice(default_value: "one", placement_gap: 8) {
            frame &select_trigger(size: 24px) as part trigger
            col &select_content as part content {
                text &select_option("One", item_key: "one", h: 24px) as part option
            }
        }
        combobox &combo(close_on_select: false) {
            text_input &combo_input(w: 100px, h: 24px) as part input
            col &combo_content as part content {
                text &combo_option("One", item_key: "one", h: 24px) as part option
            }
        }
        dialog &dialog(scrim_blur: 6px) {
            frame &dialog_trigger(size: 24px) as part trigger
            frame &dialog_content(size: 80px) as part content {
                frame &dialog_close(size: 16px) as part close
            }
        }
        popover &popup(side: .bottom, align: .end) {
            frame &popup_trigger(size: 24px) as part trigger
            frame &popup_content(size: 48px) as part content
        }
        tooltip &tip(delay: 150ms) {
            frame &tip_trigger(size: 24px) as part trigger
            frame &tip_content(size: 48px) as part content
        }
        menu &menu(close_on_select: false) {
            frame &menu_trigger(size: 24px) as part trigger
            col &menu_content as part content {
                frame &menu_item(size: 24px) as part item
            }
        }
        accordion &disclosure(collapsible: true) {
            frame &accordion_trigger(item_key: "one", size: 24px) as part trigger
            frame &accordion_content(item_key: "one", size: 24px) as part content
        }
        tree_view &outline(row_height: 24px, selection_mode: .multiple, w: 160px, h: 60px) {
            col &tree_content(w: .fill, h: .fill) as part content
        }
        text_input &editor(value <=> input_value using .change, w: 100px, h: 24px)
        drag_number &number(default_value: 4.0, precision: 2) {
            text_input &number_input(w: 100px, h: 24px) as part input
            frame &number_handle(size: 24px) as part handle
        }
        pin_input &pin(length: 4, pattern: .numeric, default_value: "12") {
            text_input &pin_input(w: 100px, h: 24px) as part input
        }
        radial_menu &radial(deadzone: 16px) {
            frame &radial_item(item_key: "one", size: 24px) as part item
        }
        toast_viewport &toast(swipe_direction: .right) {
            frame &toast_item(item_key: "message", size: 24px) as part item
        }
        split_pane &split(default_value: 0.4, orientation: .horizontal, w: 160px, h: 28px) {
            frame &split_first as part first
            frame &split_handle(w: 8px) as part handle
            frame &split_second as part second
        }
    }
}
"#;

#[test]
fn exported_catalog_accepts_native_control_keywords_and_units() {
    let catalog = builtin_descriptor_catalog().unwrap();
    compiler_catalog(FAMILIES, catalog.iter()).unwrap_or_else(|error| panic!("{error:#?}"));
}

type ExpectedParts = &'static [(&'static str, &'static str)];

const PARTS: &[(&str, &str, ExpectedParts)] = &[
    ("pressable", "base_button", &[("trigger", "button_trigger")]),
    (
        "check",
        "checkbox",
        &[
            ("trigger", "check_trigger"),
            ("indicator", "check_indicator"),
        ],
    ),
    (
        "switch",
        "toggle",
        &[("trigger", "switch_trigger"), ("icon", "switch_icon")],
    ),
    (
        "range",
        "slider",
        &[("track", "range_track"), ("thumb", "range_thumb")],
    ),
    (
        "pages",
        "tabs",
        &[
            ("strip", "tab_strip"),
            ("tab", "tab_button"),
            ("panel", "tab_panel"),
        ],
    ),
    (
        "choice",
        "select",
        &[
            ("trigger", "select_trigger"),
            ("content", "select_content"),
            ("option", "select_option"),
        ],
    ),
    (
        "combo",
        "combobox",
        &[
            ("input", "combo_input"),
            ("content", "combo_content"),
            ("option", "combo_option"),
        ],
    ),
    (
        "dialog",
        "dialog",
        &[
            ("trigger", "dialog_trigger"),
            ("content", "dialog_content"),
            ("close", "dialog_close"),
        ],
    ),
    (
        "popup",
        "popover",
        &[("trigger", "popup_trigger"), ("content", "popup_content")],
    ),
    (
        "tip",
        "tooltip",
        &[("trigger", "tip_trigger"), ("content", "tip_content")],
    ),
    (
        "menu",
        "menu",
        &[
            ("trigger", "menu_trigger"),
            ("content", "menu_content"),
            ("item", "menu_item"),
        ],
    ),
    (
        "disclosure",
        "accordion",
        &[
            ("trigger", "accordion_trigger"),
            ("content", "accordion_content"),
        ],
    ),
    ("outline", "tree_view", &[("content", "tree_content")]),
    (
        "number",
        "drag_number",
        &[("input", "number_input"), ("handle", "number_handle")],
    ),
    ("pin", "pin_input", &[("input", "pin_input")]),
    ("radial", "radial_menu", &[("item", "radial_item")]),
    ("toast", "toast_viewport", &[("item", "toast_item")]),
    (
        "split",
        "split_pane",
        &[
            ("first", "split_first"),
            ("handle", "split_handle"),
            ("second", "split_second"),
        ],
    ),
];

enum Mount {
    Source(Box<MountedBlueprint>),
    Bundle(Box<MountedBundle>),
}

impl Mount {
    fn root(&self) -> NodeId {
        match self {
            Self::Source(mount) => mount.root(),
            Self::Bundle(mount) => mount.root(),
        }
    }

    fn node(&self, name: &str) -> NodeId {
        match self {
            Self::Source(mount) => mount.named_node(name),
            Self::Bundle(mount) => mount.named_node(name),
        }
        .unwrap_or_else(|| panic!("missing &{name}"))
    }

    fn property(&self, store: &DataStore, node: NodeId, name: &str) -> Option<UiValue> {
        match self {
            Self::Source(mount) => mount.active_prop(store, node, name),
            Self::Bundle(mount) => mount.active_property(store, node, name).cloned(),
        }
    }

    fn write_binding(&self, node: NodeId, name: &str) -> WriteBinding {
        match self {
            Self::Source(mount) => mount.write_binding(node, name),
            Self::Bundle(mount) => mount.node_write_binding(node, name),
        }
        .unwrap_or_else(|| panic!("missing write binding for `{name}`"))
    }
}

#[test]
fn representative_families_attach_discover_parts_and_write_back_in_both_mounts() {
    let program = parse_blueprint(FAMILIES)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap();
    let bundle =
        FretBundle::from_fretb(program.fretb_bytes().unwrap(), &Default::default()).unwrap();
    let mut snapshots = Vec::new();
    for label in ["source", "bundle"] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut base = BaseRuntime::default();
        let mut mount = if label == "source" {
            let mount = program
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
            base.attach(&mut tree, &mut store, &mount).unwrap();
            Mount::Source(Box::new(mount))
        } else {
            let mount = bundle
                .mount(
                    "Main",
                    &mut tree,
                    &mut store,
                    BundleMountOptions {
                        tags: CONTROL_TAGS,
                        actions: &["pressed"],
                        capture_properties: true,
                        ..Default::default()
                    },
                )
                .unwrap();
            base.attach_bundle(&mut tree, &mut store, &mount).unwrap();
            Mount::Bundle(Box::new(mount))
        };
        tree.layout(LayoutPass::new(ViewportMetrics::new([360.0, 900.0])));
        base.sync_layout(&mut tree);
        let root = mount.root();
        let mut observed = Vec::new();
        for &(handle, tag, parts) in PARTS {
            let node = mount.node(handle);
            let id = base
                .control(node)
                .unwrap_or_else(|| panic!("{label}: missing controller for {tag}"));
            let state = base.state(id).unwrap();
            assert_eq!(state.spec().tag, tag, "{label}: {handle}");
            assert_eq!(state.parts().len(), parts.len(), "{label}: {tag}");
            for &(name, handle) in parts {
                assert_eq!(
                    state.part(PartId(name)),
                    Some(mount.node(handle)),
                    "{label}: {tag}.{name}"
                );
            }
            observed.push((state.port().mode(), state.accepted_value().clone()));
        }
        snapshots.push(observed);
        for (handle, property, expected) in [
            ("pressable", "loading", false.into()),
            ("range", "orientation", "vertical".into()),
            ("pages", "activation", "manual".into()),
            ("combo", "close-on-select", false.into()),
            ("popup", "align", "end".into()),
            ("number", "precision", UiValue::I64(2)),
            ("pin", "pattern", "numeric".into()),
            ("toast", "swipe-direction", "right".into()),
        ] {
            assert_eq!(
                mount.property(&store, mount.node(handle), property),
                Some(expected),
                "{label}: {handle}.{property}"
            );
        }

        for (handle, target) in [("switch", "switch_trigger"), ("check", "check_trigger")] {
            let node = mount.node(handle);
            let write = mount.write_binding(node, "value");
            let id = base.control(node).unwrap();
            assert_eq!(
                base.state(id).unwrap().port().mode(),
                PortMode::TwoWay,
                "{label}: {handle}"
            );
            assert_eq!(write.commit, CommitPolicy::Change, "{label}: {handle}");
            assert_eq!(
                store.get(write.path),
                Some(&false.into()),
                "{label}: {handle}"
            );
            assert!(
                base.handle(
                    &mut tree,
                    &mut store,
                    root,
                    ControlInput {
                        target: mount.node(target),
                        source: ChangeSource::Keyboard,
                        seat: SeatId::PRIMARY,
                        event: ControlEvent::Activate,
                    }
                )
                .is_some(),
                "{label}: no edit for {handle}"
            );
            publish(&mut base, &mut tree, &mut store, &mut mount);
            assert_eq!(
                store.get(write.path),
                Some(&true.into()),
                "{label}: writeback for {handle}"
            );
            assert_eq!(
                base.state(id).unwrap().accepted_value(),
                &true.into(),
                "{label}: settled {handle}"
            );
            assert_eq!(mount.property(&store, node, "value"), Some(true.into()));
        }

        let slider = mount.node("range");
        let slider_id = base.control(slider).unwrap();
        let write = mount.write_binding(slider, "value");
        assert_eq!(
            base.state(slider_id).unwrap().port().mode(),
            PortMode::TwoWay
        );
        assert_eq!(write.commit, CommitPolicy::Change);
        assert_eq!(store.get(write.path), Some(&2.0.into()));
        assert!(tree.set_focus_in(root, mount.node("range_thumb")));
        assert!(
            base.dispatch(
                &mut tree,
                &mut store,
                root,
                key_down(KeyCode::Arrow(NavDirection::Up)),
                Default::default(),
            )
            .consumed,
            "{label}: slider arrow"
        );
        publish(&mut base, &mut tree, &mut store, &mut mount);
        assert_eq!(
            store.get(write.path),
            Some(&4.0.into()),
            "{label}: slider writeback"
        );
        assert_eq!(base.state(slider_id).unwrap().accepted_value(), &4.0.into());
        assert_eq!(mount.property(&store, slider, "value"), Some(4.0.into()));

        assert!(tree.set_focus_in(root, mount.node("button_trigger")));
        assert!(
            base.dispatch(
                &mut tree,
                &mut store,
                root,
                key_down(KeyCode::Enter),
                Default::default(),
            )
            .consumed,
            "{label}: Button Enter"
        );
        let actions = publish(&mut base, &mut tree, &mut store, &mut mount);
        let [
            UiAction::Trigger {
                action,
                payload: None,
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("{label}: expected one Button action, got {actions:?}");
        };
        assert_eq!(store.action_interner().resolve(*action), Some("pressed"));

        let editor = mount.node("editor");
        let write = mount.write_binding(editor, "value");
        assert_eq!(
            tree.text_edit(editor).unwrap().draft(),
            "start",
            "{label}: native TextInput"
        );
        assert!(tree.set_focus_in(root, editor));
        assert!(tree.set_text_selection_utf16(editor, [0, 5]));
        assert!(
            base.dispatch(
                &mut tree,
                &mut store,
                root,
                InputEvent::TextCommit("changed".into()),
                Default::default(),
            )
            .consumed,
            "{label}: TextInput commit"
        );
        publish(&mut base, &mut tree, &mut store, &mut mount);
        assert_eq!(
            store.get(write.path),
            Some(&"changed".into()),
            "{label}: TextInput writeback"
        );
    }
    assert_eq!(
        snapshots[0], snapshots[1],
        "initial port modes and accepted values"
    );
}

fn key_down(key: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, Default::default()),
        repeat: false,
    }
}

fn publish(
    base: &mut BaseRuntime,
    tree: &mut UiTree,
    store: &mut DataStore,
    mount: &mut Mount,
) -> Vec<UiAction> {
    match mount {
        Mount::Source(mount) => {
            base.flush(tree, store, mount).unwrap();
            store
                .publish_frame(tree, [&mut **mount])
                .unwrap()
                .into_actions()
                .collect()
        }
        Mount::Bundle(mount) => {
            let batch = store.publish_frame(tree, []).unwrap();
            base.flush_bundle(tree, store, mount).unwrap();
            base.settle_bundle_edits(tree, store, mount, &batch.settlements);
            batch.into_actions().collect()
        }
    }
}
