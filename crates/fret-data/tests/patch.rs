use std::{fmt::Write as _, sync::Arc};

use fret_core::{
    ActionId, ChangeSource, CommitPolicy, DirtyFlags, EditMode, EditPhase, InputEvent, NodeKind,
    PseudoState, UiTree, ValueEdit,
    input::{KeyCode, KeyStroke, Modifiers},
    layout::{Direction, Length},
};
use fret_data::{
    DataStore, MountId, PathOrigin, UiValue, ValueKind,
    blueprint::{BlueprintNode, SourceSpan, parse_blueprint},
    expr::CompiledExpr,
    i18n::{L10nRequest, Localizer},
    patch::{
        CustomPropSpec, CustomTagSpec, MountDelta, MountOptions, MountOwnership, mount_blueprint,
        mount_blueprint_with_tags, patch_blueprint,
    },
    store::FlushStats,
};
use fret_render::Color;
use smol_str::SmolStr;

const TRACK_CHANGES: MountOptions = MountOptions {
    namespace: None,
    track_changes: true,
    environment: fret_data::patch::EnvironmentScope::Surface,
    presentation_seat: fret_core::SeatId::PRIMARY,
    input_roles: Vec::new(),
    virtual_adapters: None,
};

#[test]
fn typed_key_mismatch_and_retired_mount_reject_without_modifying_the_store() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    store.path("count");
    let source = r#"@fret(1)
extern count: Int = "count"; export component Main() { text(f"{count}") }"#;
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let key = store.try_key::<i32>("count").unwrap();
    assert_eq!(
        store.try_key::<String>("count"),
        Err(fret_data::store::StoreError::Extern(key.id()))
    );
    assert_eq!(store.try_key::<i32>("count").unwrap(), key);
    assert!(store.set_typed(key, 3));
    assert!(tree.remove_subtree(mounted.root()));
    assert!(
        mounted
            .flush(&mut tree, &mut store)
            .unwrap_err()
            .message
            .contains("no longer exists")
    );
    let replacement = parse_blueprint(
        r#"@fret(1)
state pending: Int = 7; export component Main() { text("replacement") }"#,
    )
    .unwrap();
    assert!(patch_blueprint(&mut tree, &mut store, &mut mounted, replacement).is_err());
    assert!(tree.is_empty());
    assert_eq!(
        store.find_path(&mounted.namespace().qualify("pending")),
        None
    );
    assert_eq!(store.get_typed(key), Some(3));
}

#[test]
fn material_parameter_layouts_and_render_slots_share_one_compiled_bundle() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let bundle = fret_data::runtime::FretBundle::compile_single_module(
        r#"@fret(1)
export component Main() {
    frame @material("mesh_one", params: { vertices: 48 })
    frame @material("mesh_two", params: { vertices: 24 })
    render_slot &primitive(id: 1)
    render_slot &mesh(id: 2)
}
"#,
    )
    .unwrap();
    let mount = bundle
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    assert_eq!(mount.material_layouts().len(), 2);
    for name in ["mesh_one", "mesh_two"] {
        assert!(mount.material_layouts().iter().any(|layout| {
            layout.material_name_hash == fret_loader::blake3_64(name.as_bytes())
                && layout.byte_size == 16
        }));
    }
    for (handle, id) in [("primitive", 1), ("mesh", 2)] {
        assert_eq!(
            tree.kind(mount.named_node(handle).unwrap()),
            Some(&NodeKind::RenderSlot { id })
        );
    }
}

#[test]
fn a_late_render_slot_uses_the_latest_binding() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let material = store.key::<i64>("mesh");
    let count = store.key::<i64>("count");
    let _ = store.set_typed(count, 12);
    let source = parse_blueprint(
        r#"@fret(1)
extern readonly mesh: Int?
extern readonly count: Int
export component Main() {
    if let material = mesh {
        render_slot &literal(id: material)
        render_slot &reactive(id: count)
    }
}
"#,
    )
    .unwrap();
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [literal, reactive]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    assert_eq!(
        tree.style(reactive).unwrap().display_mode,
        fret_core::layout::DisplayMode::None
    );

    assert!(store.set_typed(count, 30));
    store.flush(&mut tree);
    assert!(store.set_typed(material, 3));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(literal), Some(&NodeKind::RenderSlot { id: 3 }));
    assert_eq!(tree.kind(reactive), Some(&NodeKind::RenderSlot { id: 30 }));
}

#[test]
fn template_argument_updates_only_through_its_leaf_binding() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let count = store.key::<i32>("count");
    let _ = store.set_typed(count, 1);
    let source = r#"@fret(1)
extern readonly count: Int
component Card(caption: Int) { text(f"{caption * 3}") }
export component Main() { Card(caption: count + 2) }
"#;
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let label = tree.children(mount.root())[0];
    assert_eq!(tree.text_content(label).unwrap().as_str(), "9");
    // Reconciliation would replace the runtime action with the template's empty action list.
    tree.set_click_action(label, Some(ActionId(42)));
    let probe = store.path("before-update");
    let _ = store.set_typed(count, 5);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.text_content(label).unwrap().as_str(), "21");
    assert_eq!(store.path("after-update").0, probe.0 + 1);
    assert!(tree.trigger(
        label,
        &fret_core::EventKind::Click,
        ChangeSource::Programmatic
    ));
}

#[test]
fn templates_resolve_free_names_in_their_own_scope_and_slots_keep_the_caller() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let _ = store.set(rows, UiValue::List([row(1, "caller")].into()));
    let source = r#"@fret(1)
struct Row { id: Int; label: String }
extern readonly rows: List<Row>
state row_label: String = "free"
component Leaf(label: String) { text(row_label); text(label); slot }
component Wrapper(record: Row) { Leaf(label: record.label) { slot } }
export component Main() {
    for item in rows key item.id { Wrapper(record: item) { text(item.label) } }
}
"#;
    let mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let nodes = tree.children(mounted.root());
    assert_eq!(nodes.len(), 3);
    for (&node, expected) in nodes.iter().zip(["free", "caller", "caller"]) {
        assert_eq!(tree.text_content(node).unwrap().as_str(), expected);
    }
}

#[test]
fn row_constants_do_not_register_dead_bindings() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let probe = store.path("probe");
    let _ = store.set(rows, UiValue::List([row(3, "label")].into()));
    let _ = store.set(probe, UiValue::Str("returned".into()));
    let source = r#"@fret(1)
struct Row { id: Int; label: String }
extern readonly rows: List<Row>
component Card(index: Int, label: String) { text_input(value: f"{index * 2}: {label}") }
export component Main() {
    for item in rows key item.id { Card(index: item.id, label: item.label) }
}
"#;
    let mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let id = tree.children(mounted.root())[0];
    assert_eq!(tree.kind(id), Some(&NodeKind::Text("6: label".into())));
    tree.set_text_editing(id, true);
    tree.node_mut(id)
        .and_then(|mut node| node.set_text("draft"))
        .unwrap();
    tree.set_text_editing(id, false);
    store.flush(&mut tree);
    assert_eq!(tree.kind(id), Some(&NodeKind::Text("draft".into())));
    // Sanity-check the same edit-completion path with a real binding.
    store.replace_bindings(
        &tree,
        id,
        [("value".into(), Arc::new(CompiledExpr::Direct(probe)), None)],
    );
    store.flush(&mut tree);
    assert_eq!(tree.kind(id), Some(&NodeKind::Text("returned".into())));
}

fn row(id: i64, label: &str) -> UiValue {
    UiValue::Object(
        [
            (SmolStr::new("id"), UiValue::I64(id)),
            ("label".into(), UiValue::Str(label.into())),
        ]
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>()
        .into(),
    )
}

#[test]
fn keyed_flow_and_slot_projection_preserve_identity_after_reorder() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let flag = store.key::<bool>("visible");
    let _ = store.set(rows, UiValue::List([row(1, "a"), row(2, "b")].into()));
    let _ = store.set_typed(flag, true);
    let source = r#"@fret(1)
struct Row { id: Int; label: String }
extern readonly rows: List<Row>
extern readonly visible: Bool
component Card(label: String) { col { slot title } }
export component Main() {
    if visible {
        for item in rows key item.id {
            Card(label: "shadow") { fill title { text_input &title(value: item.label) } }
        }
    }
}
"#;
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let [a, b] = tree.children(mount.root()).try_into().unwrap();
    let [a_label, b_label] = [a, b].map(|parent| tree.children(parent)[0]);
    tree.set_focus(Some(b_label));
    let _ = store.set(rows, UiValue::List([row(2, "changed"), row(1, "a")].into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(mount.root()), &[b, a]);
    assert_eq!(tree.children(a), &[a_label]);
    assert_eq!(tree.children(b), &[b_label]);
    assert_eq!(tree.focused(), Some(b_label));
    assert_eq!(tree.text_content(b_label).unwrap().as_str(), "changed");
    let _ = store.set_typed(flag, false);
    mount.flush(&mut tree, &mut store).unwrap();
    for id in [a, b] {
        assert_eq!(
            tree.style(id).unwrap().display_mode,
            fret_core::layout::DisplayMode::None
        );
    }
    assert_eq!(tree.focused(), None);
}

#[test]
fn distinct_branches_have_distinct_identities_and_use_literals_follow_the_destination_type() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let show = store.key::<bool>("show");
    let _ = store.set_typed(show, true);
    let source = r#"@fret(1)
extern readonly show: Bool
component Card(width: Size, label: String) { text &label(label, w: width) }
export component Main() {
    if show { Card &wide(width: 50%, label: "50%") }
    else { Card &narrow(width: 25%, label: "25%") }
}
"#;
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let label = tree.children(mount.root())[0];
    assert_eq!(
        tree.style(label).unwrap().w,
        Some(fret_core::layout::AxisSizing::Percent(50.0))
    );
    assert_eq!(tree.text_content(label).unwrap().as_str(), "50%");
    let _ = store.set_typed(show, false);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.style(label).unwrap().display_mode,
        fret_core::layout::DisplayMode::None
    );
    let label = mount.named_node("narrow").unwrap();
    assert_eq!(
        tree.style(label).unwrap().w,
        Some(fret_core::layout::AxisSizing::Percent(25.0))
    );
    assert_eq!(tree.text_content(label).unwrap().as_str(), "25%");
}

#[test]
fn sibling_flow_ids_are_unique_even_in_inactive_branches_and_distinct_templates() {
    for body in [
        "if false { text &duplicate(\"a\") }; if true { text &duplicate(\"b\") }",
        "A &duplicate; B &duplicate;",
        r#"if false { text &duplicate("a") }; B &duplicate()"#,
    ] {
        let source = format!(
            r#"
@fret(1)

component A() {{ text("a") }}
component B() {{ text("b") }}
export component Main() {{
    {body}
}}
"#
        );
        let error = parse_blueprint(&source).unwrap_err();
        assert!(
            error.message.starts_with("E202: duplicate sibling handle"),
            "{error}"
        );
    }
}

#[test]
fn changing_a_keyed_slots_name_replaces_its_projected_identity() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = |name| {
        parse_blueprint(&format!(
            r#"
@fret(1)

component Card() {{ slot {name} }}
export component Main() {{ Card &card() {{ fill {name} {{ text_input &label(value: "{name}") }} }} }}
    "#
        ))
        .unwrap()
    };
    let mut mounted =
        mount_blueprint(&mut tree, &mut store, source("title"), "Main", None).unwrap();
    let label = tree.children(mounted.root())[0];
    tree.set_focus(Some(label));
    let _ = tree.dispatch(
        mounted.root(),
        InputEvent::TextCommit(" draft".into()),
        Default::default(),
    );
    assert_eq!(
        tree.kind(label),
        Some(&NodeKind::Text("title draft".into()))
    );
    patch_blueprint(&mut tree, &mut store, &mut mounted, source("body")).unwrap();
    assert!(tree.kind(label).is_none());
    let replacement = tree.children(mounted.root())[0];
    assert_eq!(tree.kind(replacement), Some(&NodeKind::Text("body".into())));
}

#[test]
fn positional_slots_preserve_explicit_editor_ids_on_reload() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = || {
        parse_blueprint(
            r#"
        @fret(1)

        component Card() { slot }
export component Main() { Card &card() { text_input &field(value: "original") } }
    "#,
        )
        .unwrap()
    };
    let mut mounted = source()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", TRACK_CHANGES)
        .unwrap();
    let field = tree.children(mounted.root())[0];
    mounted.take_delta(&mut store);
    tree.set_focus(Some(field));
    let _ = tree.dispatch(
        mounted.root(),
        InputEvent::TextCommit(" draft".into()),
        Default::default(),
    );
    assert_eq!(
        tree.kind(field),
        Some(&NodeKind::Text("original draft".into()))
    );
    patch_blueprint(&mut tree, &mut store, &mut mounted, source()).unwrap();
    assert_eq!(tree.children(mounted.root()), &[field]);
    assert!(mounted.take_delta(&mut store).sessions_reset.is_empty());
    assert_eq!(tree.focused(), Some(field));
    assert!(tree.is_text_editing(field));
    assert_eq!(
        tree.kind(field),
        Some(&NodeKind::Text("original draft".into()))
    );
}

#[test]
fn projected_slots_resolve_accessibility_links_in_the_caller() {
    let source = parse_blueprint(
        r##"@fret(1)
component Frame() {
    col { text &label("Local"); slot }
}
export component Main() {
    text &label("Caller")
    Frame() { button(labelled_by: &label) { text("Action") } }
}
"##,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [label, frame] = tree.children(mounted.root()).try_into().unwrap();
    let [local, action] = tree.children(frame).try_into().unwrap();
    let semantics = tree.semantic_node(action).unwrap();
    assert_eq!(semantics.labelled_by, Some(label));
    assert_ne!(semantics.labelled_by, Some(local));
}

#[test]
fn span_only_reload_keeps_clean_presentation_and_updates_provenance() {
    let source = r#"@fret(1)
action save()
export component Main() {
    button &save_button { on click => emit save(); text("Save") }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", TRACK_CHANGES)
        .unwrap();
    let button = tree.children(mount.root())[0];
    let span = mount
        .module()
        .documents()
        .declarations("component")
        .next()
        .unwrap()
        .span;
    let mut cursor = tree.subscribe_a11y();
    let _ = cursor.pull(&tree).unwrap();
    tree.clear_dirty();
    mount.take_delta(&mut store);
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&format!(" {source}")).unwrap(),
    )
    .unwrap();
    assert!(tree.dirty_nodes().is_empty());
    assert!(!cursor.has_pending(&tree));
    assert_eq!(mount.take_delta(&mut store), Default::default());
    assert_eq!(mount.named_node("save_button"), Some(button));
    let next = mount
        .module()
        .documents()
        .declarations("component")
        .next()
        .unwrap()
        .span;
    assert_eq!(next.start, span.start + 1);
}

#[test]
fn logical_padding_mirrors_in_rtl() {
    use fret_core::layout::{LayoutPass, ViewportMetrics};

    let source = parse_blueprint(
        r#"@fret(1)
export component Main() {
    col(w: 100px, h: 40px, pad_end: 4px, pad_start: 20px) {
        frame(w: 1fr, h: 10px)
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let parent = tree.children(mount.root())[0];
    let child = tree.children(parent)[0];
    let viewport = ViewportMetrics::new([100.0, 40.0]);
    tree.layout(LayoutPass::new(viewport));
    assert_eq!(
        tree.bounds(child).unwrap().x - tree.bounds(parent).unwrap().x,
        20.0
    );
    tree.set_root_language(Direction::Rtl, None);
    tree.layout(LayoutPass::new(viewport));
    assert_eq!(
        tree.bounds(child).unwrap().x - tree.bounds(parent).unwrap().x,
        4.0
    );
    assert_eq!(tree.content_bounds(parent).unwrap().width, 76.0);
}

#[test]
fn an_immutable_compiled_module_can_mount_twice_with_distinct_state() {
    let module = parse_blueprint(
        r#"@fret(1)
extern readonly label: String = "host.label"
component Counter(label: String) {
    state counter: Int = 1
    button &bump { on click => set counter = counter + 7; text(f"{counter} {label}") }
}
export component Main() { Counter(label: label) }
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let manifest = module.manifest("Main").unwrap();
    assert!(
        manifest
            .read_paths
            .iter()
            .any(|entry| entry.name == "host.label")
    );
    assert!(
        !manifest
            .read_paths
            .iter()
            .any(|entry| entry.name == "outside.secret")
    );
    assert!(
        !manifest
            .templates
            .iter()
            .any(|entry| entry.name == "Unused")
    );

    let mut left = UiTree::new();
    let mut right = UiTree::new();
    let mut store = DataStore::new();
    let label = store.path("host.label");
    assert!(store.set(label, "Shared".into()));
    let mut left_mount = module
        .mount(&mut left, &mut store, "Main", MountOptions::default())
        .unwrap();
    let mut right_mount = module
        .mount(&mut right, &mut store, "Main", MountOptions::default())
        .unwrap();
    assert!(std::sync::Arc::ptr_eq(
        left_mount.module(),
        right_mount.module()
    ));
    let bump = left.children(left_mount.root())[0];
    assert!(left.trigger(
        bump,
        &fret_core::EventKind::Click,
        ChangeSource::Programmatic
    ));
    assert!(
        store
            .publish_frame(&mut left, [&mut left_mount])
            .unwrap()
            .actions
            .is_empty()
    );
    right_mount.flush(&mut right, &mut store).unwrap();
    assert_eq!(
        left.text_content(left.children(bump)[0]).unwrap().as_str(),
        "8 Shared"
    );
    assert_eq!(
        right
            .text_content(right.children(right.children(right_mount.root())[0])[0])
            .unwrap()
            .as_str(),
        "1 Shared"
    );
    assert_eq!(left_mount.take_delta(&mut store), Default::default());
}

struct PromptLocalizer;

impl Localizer for PromptLocalizer {
    fn revision(&self) -> u64 {
        0
    }
    fn locale(&self) -> &str {
        "en"
    }
    fn direction(&self) -> Direction {
        Direction::Ltr
    }
    fn format(&self, _: &L10nRequest<'_>, _: &mut String) -> bool {
        false
    }
    fn input_prompt(
        &self,
        action: &str,
        family: &str,
        _: bool,
    ) -> Option<fret_data::i18n::InputPrompt> {
        assert_eq!(action, "accept");
        Some(fret_data::i18n::InputPrompt {
            width: 16.0,
            height: 16.0,
            alt: family.into(),
        })
    }
}

#[test]
fn presentation_seat_changes_only_its_mount_projection() {
    use fret_core::{ActiveInputDevice, SeatId};
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    store.set_localizer(Some(Box::new(PromptLocalizer)));
    let source = r#"@fret(1)
action accept()
export component Main() { rich_text(input_prompt(accept)) }
"#;
    let mut first = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let mut second = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let _ = tree.dispatch(
        first.root(),
        InputEvent::Confirm {
            seat: SeatId::PRIMARY,
            device: ActiveInputDevice::Keyboard,
        },
        Default::default(),
    );
    let _ = tree.dispatch(
        second.root(),
        InputEvent::Confirm {
            seat: SeatId(1),
            device: ActiveInputDevice::Gamepad,
        },
        Default::default(),
    );
    tree.set_controller_glyph_family_for_seat(
        SeatId(1),
        fret_core::behaviors::ControllerGlyphFamily::Xbox,
    );
    second
        .set_presentation_seat(&tree, &mut store, SeatId(1))
        .unwrap();
    first.flush(&mut tree, &mut store).unwrap();
    second.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.semantic_node(tree.children(first.root())[0])
            .unwrap()
            .label
            .as_deref(),
        Some("kbm")
    );
    assert_eq!(
        tree.semantic_node(tree.children(second.root())[0])
            .unwrap()
            .label
            .as_deref(),
        Some("xbox")
    );
    assert!(store.find_path("ui.input.device").is_none());
    tree.set_reduced_motion(true);
    assert_eq!(
        first
            .flush(&mut tree, &mut store)
            .unwrap()
            .bindings_evaluated,
        0
    );
    assert_eq!(
        second
            .flush(&mut tree, &mut store)
            .unwrap()
            .bindings_evaluated,
        0
    );
}

#[test]
fn edited_text_restores_literal_and_constant_expression_values_after_reload() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = |value: &str| {
        parse_blueprint(&format!(
            "@fret(1)\nexport component Main() {{ text_input &field(value: {value}) }}"
        ))
        .unwrap()
    };
    let mut mount =
        mount_blueprint(&mut tree, &mut store, source(r#""initial""#), "Main", None).unwrap();
    let id = tree.children(mount.root())[0];
    for (previous, input, expected) in [
        ("initial", r#"f"{2 + 2}""#, "4"),
        ("4", r#""final""#, "final"),
    ] {
        assert!(tree.set_focus_in(mount.root(), id));
        tree.set_text_editing(id, true);
        assert!(tree.is_text_editing(id));
        assert!(tree.set_text_selection_utf16(id, [0, previous.len()]));
        assert!(
            tree.dispatch(
                mount.root(),
                InputEvent::TextCommit("draft".into()),
                Default::default()
            )
            .consumed
        );
        assert_eq!(tree.kind(id), Some(&NodeKind::Text("draft".into())));
        patch_blueprint(&mut tree, &mut store, &mut mount, source(input)).unwrap();
        assert_eq!(tree.kind(id), Some(&NodeKind::Text("draft".into())));
        tree.set_text_editing(id, false);
        let stats = mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(stats.bindings_evaluated, 0);
        assert_eq!(tree.kind(id), Some(&NodeKind::Text(expected.into())));
    }
}

#[test]
fn selection_binding_refreshes_two_of_ten_thousand_rows() {
    let source = r#"@fret(1)
extern readonly rows: List<Int>
extern readonly selected: Int
tokens Palette { dim: Ratio = 0.25 }
state bright: Ratio = 1.0
export component Main() {
    for item in rows key item { frame(opacity: selected == item ? bright : $Palette.dim) }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let selected = store.path("selected");
    let _ = store.set(rows, UiValue::List((0..10_000).map(UiValue::I64).collect()));
    let _ = store.set(selected, UiValue::I64(11));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let children = tree.children(mount.root());
    let (previous, next) = (children[11], children[9_999]);
    assert_eq!(tree.style(previous).unwrap().opacity, 1.0);
    tree.clear_dirty();
    let _ = store.set(selected, UiValue::I64(91));
    let _ = store.set(selected, UiValue::I64(9_999));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.dirty_nodes(), &[previous, next]);
    assert_eq!(tree.dirty_flags(next), DirtyFlags::PAINT);
    assert_eq!(tree.style(previous).unwrap().opacity, 0.25);
    assert_eq!(tree.style(next).unwrap().opacity, 1.0);
    tree.clear_dirty();
    let _ = store.set(selected, UiValue::I64(11));
    let _ = store.set(selected, UiValue::I64(9_999));
    assert_eq!(
        mount.flush(&mut tree, &mut store).unwrap(),
        FlushStats::default()
    );
    assert!(tree.dirty_nodes().is_empty());
}

#[test]
fn rotating_row_keys_do_not_intern_paths_and_loop_variables_cannot_write() {
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let rows = store.path("rows");
    let source = r#"@fret(1)
struct Detail { label: String }
struct Row { id: Int; label: String; details: Detail }
extern readonly rows: List<Row>
component Card(record: Row) { text(record.details.label) }
export component Main() {
    for item in rows key item.id { text(item.label); Card(record: item) }
}
"#;
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let probe = store.path("before-rows");
    for id in 0..64 {
        let UiValue::Object(mut fields) = row(id, "current") else {
            unreachable!()
        };
        let details = UiValue::Object(Arc::new([("label".into(), "nested".into())].into()));
        Arc::make_mut(&mut fields).insert("details".into(), details);
        let _ = store.set(rows, UiValue::List([UiValue::Object(fields)].into()));
        mounted.flush(&mut tree, &mut store).unwrap();
        let nodes = tree.children(mounted.root());
        assert_eq!(tree.text_content(nodes[0]).unwrap().as_str(), "current");
        assert_eq!(tree.text_content(nodes[1]).unwrap().as_str(), "nested");
    }
    assert!(store.path("after-rows").0 - probe.0 <= 5);

    let invalid = r#"@fret(1)
struct Row { id: Int; label: String }
extern rows: List<Row>
export component Main() {
    for item in rows key item.id { text_input(value <=> item.label) }
}
"#;
    let error = parse_blueprint(invalid).unwrap_err();
    assert!(error.message.starts_with("E407:"), "{error}");
}

#[test]
fn position_indexes_expressions_and_state_initializers_read_settled_computed_values() {
    fn erase_locations(nodes: &mut [BlueprintNode]) {
        for node in nodes {
            node.span = SourceSpan::default();
            for entry in Arc::make_mut(&mut node.entries) {
                entry.span = SourceSpan::default();
            }
            erase_locations(&mut node.children);
        }
    }

    let source = parse_blueprint(
        r#"@fret(1)
state base: Int = 9
computed computed_width: Length = base * 5px
state first: Length = computed_width
export component Main() { frame(w: first, h: computed_width + 10px) }
"#,
    )
    .unwrap();
    let mut modified = source.clone();
    erase_locations(&mut modified.declarations);
    assert!(modified.compile(&[]).is_err());
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let style = tree.style(tree.children(mounted.root())[0]).unwrap();
    assert_eq!(
        (style.w, style.h),
        (
            Some(fret_core::layout::AxisSizing::Fixed(Length::Px(45.0))),
            Some(fret_core::layout::AxisSizing::Fixed(Length::Px(55.0)))
        )
    );
}

#[test]
fn rejects_unknown_themes_and_duplicate_state_paths() {
    for (source, diagnostic) in [
        (
            r#"@fret(1)
export component Main() { frame @theme(apply: missing) }"#,
            "E",
        ),
        (
            r#"@fret(1)
state value: Int = 1; computed value: Int = 2; export component Main() {}"#,
            "E",
        ),
    ] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let error = parse_blueprint(source)
            .and_then(|blueprint| mount_blueprint(&mut tree, &mut store, blueprint, "Main", None))
            .unwrap_err();
        assert!(error.message.starts_with(diagnostic), "{error}");
    }
}

#[test]
fn mount_delta_tracks_effective_values_and_reconciled_lifetimes() {
    let source = r#"@fret(1)
extern readonly amount: Int
extern readonly extras: List<Int>
export component Main() {
    frame &first(z_index: amount)
    for item in extras key item { frame &second(z_index: 2) }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let extras = store.path("extras");
    let amount = store.key::<i64>("amount");
    let set_extras = |store: &mut DataStore, present| {
        assert!(store.set(
            extras,
            UiValue::List(if present { vec![2.into()] } else { Vec::new() }.into())
        ));
    };
    set_extras(&mut store, false);
    let _ = store.set_typed(amount, 1);
    let mut mounted = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", TRACK_CHANGES)
        .unwrap();
    let id = tree.children(mounted.root())[0];
    assert_eq!(mounted.tag(id), Some("frame"));
    assert_eq!(mounted.tag(mounted.root()), None);
    assert_eq!(
        mounted.active_prop(&store, id, "z-index"),
        Some(UiValue::I64(1))
    );
    assert_eq!(
        mounted.take_delta(&mut store),
        MountDelta {
            spawned: vec![id],
            ..Default::default()
        }
    );

    let _ = store.set_typed(amount, 4);
    assert_eq!(
        mounted.active_prop(&store, id, "z-index"),
        Some(UiValue::I64(1))
    );
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        mounted.active_prop(&store, id, "z-index"),
        Some(UiValue::I64(4))
    );
    assert_eq!(
        mounted.take_delta(&mut store),
        MountDelta {
            props_changed: vec![id],
            ..Default::default()
        }
    );
    assert_eq!(
        mounted.flush(&mut tree, &mut store).unwrap(),
        FlushStats::default()
    );
    assert_eq!(mounted.take_delta(&mut store), MountDelta::default());

    set_extras(&mut store, true);
    mounted.flush(&mut tree, &mut store).unwrap();
    let temporary = tree.children(mounted.root())[1];
    set_extras(&mut store, false);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.kind(temporary).is_none());
    assert_eq!(mounted.take_delta(&mut store), MountDelta::default());

    set_extras(&mut store, true);
    mounted.flush(&mut tree, &mut store).unwrap();
    let second = tree.children(mounted.root())[1];
    assert_eq!(mounted.take_delta(&mut store).spawned, [second]);
    let updated = source
        .replace("z_index: amount", "z_index: amount + 1")
        .replace("z_index: 2", "");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&updated).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(mounted.root()), &[id, second]);
    assert_eq!(mounted.active_prop(&store, id, "z-index"), Some(5.into()));
    assert_eq!(mounted.active_prop(&store, second, "z-index"), None);
    assert_eq!(mounted.take_delta(&mut store).props_changed, [id, second]);
    set_extras(&mut store, false);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mounted.tag(second), None);
    assert_eq!(mounted.active_prop(&store, second, "z-index"), None);
    assert_eq!(mounted.take_delta(&mut store).removed, [second]);
    assert_eq!(mounted.unmount(&mut tree, &mut store).removed, [id]);
}

#[test]
fn untracked_mount_does_not_retain_deltas_across_replacements() {
    let slot_source = parse_blueprint(
        r#"@fret(1)
export component Main() { host_slot &tools(key: "tools") }"#,
    )
    .unwrap();
    let box_source = parse_blueprint(
        r#"@fret(1)
export component Main() { frame &tools }"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted =
        mount_blueprint(&mut tree, &mut store, slot_source.clone(), "Main", None).unwrap();
    let root = mounted.root();

    for _ in 0..128 {
        let slot = mounted.host_slot("tools").unwrap();
        let child = tree
            .spawn_child(slot, NodeKind::Box, Default::default())
            .unwrap();
        patch_blueprint(&mut tree, &mut store, &mut mounted, box_source.clone()).unwrap();
        assert!(tree.kind(slot).is_none());
        assert!(tree.kind(child).is_none());
        assert_eq!(tree.children(root).len(), 1);
        patch_blueprint(&mut tree, &mut store, &mut mounted, slot_source.clone()).unwrap();
    }

    assert_eq!(mounted.take_delta(&mut store), MountDelta::default());
    assert_eq!(
        mounted.unmount(&mut tree, &mut store),
        MountDelta::default()
    );
    assert!(tree.is_empty());
}

#[test]
fn custom_tag_contract_rejects_invalid_mounts_and_patches_atomically() {
    let tags = [CustomTagSpec::new(
        "meter",
        &[
            CustomPropSpec {
                name: "level",
                kind: ValueKind::I64,
                required: true,
            },
            CustomPropSpec {
                name: "unit",
                kind: ValueKind::Str,
                required: false,
            },
        ],
    )];
    let missing = r#"@fret(1)
export component Main() { meter(unit: "kg") }"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let error = mount_blueprint_with_tags(
        &mut tree,
        &mut store,
        parse_blueprint(missing).unwrap(),
        "Main",
        None,
        &tags,
    )
    .unwrap_err();
    assert_eq!(error.span.start, missing.find("meter").unwrap());
    assert!(error.message.contains("requires `level`"));
    assert!(tree.is_empty());
    let valid = r#"@fret(1)
state level: Int = 3
export component Main() {
    out current: Int = level
    meter &stable(level: level, unit: "kg")
}"#;
    let mut mounted = parse_blueprint(valid)
        .unwrap()
        .compile(&tags)
        .unwrap()
        .mount(&mut tree, &mut store, "Main", TRACK_CHANGES)
        .unwrap();
    let id = tree.children(mounted.root())[0];
    assert_eq!(mounted.output("current"), Some(&UiValue::I64(3)));
    assert_eq!(mounted.take_delta(&mut store).spawned, [id]);
    let invalid = r#"@fret(1)
state discarded: Int = 1
export component Main() {
    out current: Int = discarded
    meter &stable(level: false, unit: "kg")
}"#;
    let error = patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(invalid).unwrap(),
    )
    .unwrap_err();
    assert!(
        error
            .message
            .contains("`meter` property `level` has an incompatible type")
    );
    assert!(
        invalid[error.span.start..error.span.start + error.span.len].starts_with("meter &stable")
    );
    assert_eq!(mounted.output("current"), Some(&UiValue::I64(3)));
    assert_eq!(tree.children(mounted.root()), &[id]);
    assert_eq!(
        mounted.active_prop(&store, id, "level"),
        Some(UiValue::I64(3))
    );
    assert_eq!(mounted.take_delta(&mut store), MountDelta::default());
}

#[test]
fn custom_tag_render_property_names_keep_the_types_declared_by_the_tag() {
    let tags = [CustomTagSpec::new(
        "meter",
        &[
            CustomPropSpec {
                name: "fit",
                kind: ValueKind::Str,
                required: true,
            },
            CustomPropSpec {
                name: "view-box",
                kind: ValueKind::I64,
                required: true,
            },
        ],
    )];
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint_with_tags(
        &mut tree,
        &mut store,
        parse_blueprint(
            r#"@fret(1)
export component Main() { meter(fit: "width", view_box: 4) }
"#,
        )
        .unwrap(),
        "Main",
        None,
        &tags,
    )
    .unwrap();
    let id = tree.children(mounted.root())[0];
    assert_eq!(mounted.active_prop(&store, id, "fit"), Some("width".into()));
    assert_eq!(mounted.active_prop(&store, id, "view-box"), Some(4.into()));
}

#[test]
fn custom_props_survive_edge_names_aliases_and_typed_reload() {
    let tags = [CustomTagSpec::new(
        "meter",
        &[
            CustomPropSpec {
                name: "bg",
                kind: ValueKind::Color,
                required: true,
            },
            CustomPropSpec {
                name: "fill",
                kind: ValueKind::Color,
                required: true,
            },
            CustomPropSpec {
                name: "padding_extra",
                kind: ValueKind::Length,
                required: true,
            },
            CustomPropSpec {
                name: "inset_offset",
                kind: ValueKind::Length,
                required: true,
            },
            CustomPropSpec {
                name: "inset_area",
                kind: ValueKind::Str,
                required: false,
            },
            CustomPropSpec {
                name: "margin_label",
                kind: ValueKind::Str,
                required: true,
            },
        ],
    )];
    let source = r##"@fret(1)
extern readonly hint: String
export component Main() {
    meter &stable(bg: #224466, fill: #336699, padding_extra: 50px, inset_offset: 12px,
        inset_area: "25%", margin_label: "safe-start", inset_hint: hint, pad: 4px, pad_top: 9px)
}
"##;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let hint = store.path("hint");
    let _ = store.set(hint, UiValue::Str("first".into()));
    let mut mounted = parse_blueprint(source)
        .unwrap()
        .compile(&tags)
        .unwrap()
        .mount(&mut tree, &mut store, "Main", TRACK_CHANGES)
        .unwrap();
    let id = tree.children(mounted.root())[0];
    let background = Some(UiValue::Color(Color::from_srgb8(0x22, 0x44, 0x66, 0xff)));
    for name in ["bg", "background"] {
        assert_eq!(mounted.active_prop(&store, id, name), background);
    }
    for (name, kind) in [
        (
            "fill",
            UiValue::Color(Color::from_srgb8(0x33, 0x66, 0x99, 0xff)),
        ),
        ("padding_extra", UiValue::Length(Length::Px(50.0))),
        ("inset_offset", UiValue::Length(Length::Px(12.0))),
        ("inset_area", UiValue::Str("25%".into())),
        ("margin_label", UiValue::Str("safe-start".into())),
    ] {
        assert_eq!(mounted.active_prop(&store, id, name), Some(kind), "{name}");
    }
    let padding = tree.style(id).unwrap().padding;
    assert_eq!(padding.start, Length::Px(4.0));
    assert_eq!(padding.top, Length::Px(9.0));
    assert_eq!(mounted.take_delta(&mut store).spawned, [id]);

    let _ = store.set(hint, UiValue::Str("updated".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        mounted.active_prop(&store, id, "inset_hint"),
        Some(UiValue::Str("updated".into()))
    );
    assert_eq!(mounted.take_delta(&mut store).props_changed, [id]);

    let valid = source.replace("padding_extra: 50px", "padding_extra: 75px");
    let valid = valid.replace(r##"fill: #336699"##, "fill: #33669980");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&valid).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(mounted.root()), &[id]);
    let length = Some(UiValue::Length(Length::Px(75.0)));
    assert_eq!(mounted.active_prop(&store, id, "padding_extra"), length);
    assert_eq!(
        mounted.active_prop(&store, id, "fill"),
        Some(UiValue::Color(Color::from_srgb8(0x33, 0x66, 0x99, 0x80)))
    );
    assert_eq!(mounted.take_delta(&mut store).props_changed, [id]);

    let invalid = valid.replace("padding_extra: 75px", "padding_extra: true");
    let error = patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&invalid).unwrap(),
    )
    .unwrap_err();
    assert!(
        error
            .message
            .contains("`meter` property `padding_extra` has an incompatible type")
    );
    assert!(
        invalid[error.span.start..error.span.start + error.span.len].starts_with("meter &stable")
    );
    assert_eq!(mounted.active_prop(&store, id, "padding_extra"), length);
    assert_eq!(mounted.take_delta(&mut store), MountDelta::default());
}

fn localized_bundle(source: &str, english: &str, arabic: &str) -> fret_data::runtime::FretBundle {
    use fret_compiler::{CompileOptions, MemoryPackageFs};
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        r#"
[package]
name = "localized"
version = "1.0.0"
role = "app"
entry = "main.fret"
[i18n]
canonical = "locales/en.ftl"
locales = ["ar"]
"#,
    );
    fs.insert_text("main.fret", source);
    fs.insert_text("locales/en.ftl", english);
    fs.insert_text("locales/ar.ftl", arabic);
    fret_data::runtime::FretBundle::compile_package(&fs, "", None, &CompileOptions::default())
        .unwrap()
}

#[test]
fn localization_catalog_accepts_public_arguments_and_rejects_secret_arguments() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let label = store.path("host.label");
    let source = r#"@fret(1)
extern readonly label: String = "host.label"
export component Main() { text(f"[{t("title", args: {label: label})}]") }
"#;
    let mut fs = fret_compiler::MemoryPackageFs::new();
    fs.insert_text("fret.toml", "[package]\nname = 'localized'\nversion = '1.0.0'\nrole = 'app'\nentry = 'main.fret'\n[i18n]\ncanonical = 'locales/en.ftl'\n");
    fs.insert_text("locales/en.ftl", "title = { $label }\n");
    fs.insert_text(
        "main.fret",
        source.replace("label: String", "secret label: String"),
    );
    let rejected = fret_compiler::compile_package(&fs, "", None, &Default::default());
    assert!(rejected.fretb.is_none());
    assert!(
        rejected
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "E501")
    );

    let at_limit = "é".repeat(24);
    assert!(store.set(label, UiValue::Str(at_limit.clone().into())));
    let bundle = localized_bundle(source, "title = { $label }\n", "title = { $label }\n");
    let mounted = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            fret_data::runtime::BundleMountOptions {
                extern_paths: &[label],
                ..Default::default()
            },
        )
        .unwrap();
    let id = tree.children(mounted.root())[0];
    assert_eq!(
        tree.text_content(id).unwrap().as_str(),
        format!("[{at_limit}]")
    );
}

#[test]
fn mount_reload_and_pseudo_refresh_preserve_localization_and_scope_dirtiness() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = |key: &str| {
        localized_bundle(
            &format!(
                r#"@fret(1)
skin Cue {{ when .hover {{ opacity: 0.5 }} }}
export component Main() {{ text &title(f"[{{t("{key}")}}]", skin: Cue) }}
"#
            ),
            "first = first\nsecond = second\n",
            "first = one\nsecond = two\n",
        )
    };
    let mut mounted = source("first")
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    let id = mounted.named_node("title").unwrap();
    assert_eq!(tree.text_content(id).unwrap().as_str(), "[first]");
    mounted
        .reload(
            &source("second"),
            "Main",
            &mut tree,
            &mut store,
            Default::default(),
        )
        .unwrap();
    assert_eq!(mounted.named_node("title"), Some(id));
    assert_eq!(tree.text_content(id).unwrap().as_str(), "[second]");
    tree.set_pseudo_state(id, PseudoState::HOVERED, true);
    tree.clear_dirty();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(id).unwrap().opacity, 0.5);
    assert_eq!(tree.text_content(id).unwrap().as_str(), "[second]");
    assert_eq!(tree.dirty_nodes(), &[id]);
    assert_eq!(tree.dirty_flags(id), DirtyFlags::PAINT);
}

#[test]
fn disabled_binding_updates_input_semantics_and_cascade_in_one_flush() {
    let source = r#"@fret(1)
extern readonly locked: Bool
action apply()
skin Disabled { when .disabled { bg: #112233 } }
export component Main() {
    button &target(disabled: locked, skin: Disabled) { on click => emit apply(); text("Apply") }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let locked = store.key::<bool>("locked");
    let _ = store.set_typed(locked, false);
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let node = tree.children(mounted.root())[0];
    for (locked_out, background) in [
        (true, Color::from_srgb8(17, 34, 51, 255)),
        (false, Color::TRANSPARENT),
    ] {
        let _ = store.set_typed(locked, locked_out);
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.style(node).unwrap().background, background);
        assert_eq!(
            tree.pseudo_state(node).contains(PseudoState::DISABLED),
            locked_out
        );
        assert_eq!(tree.activate_semantic(mounted.root(), node), !locked_out);
    }
}

#[test]
fn static_disabled_applies_cascade_on_initial_mount_and_patch() {
    let disabled_src = r#"@fret(1)
action apply()
skin Disabled { when .disabled { bg: #112233 } }
export component Main() {
    button &target(disabled: true, skin: Disabled) { on click => emit apply(); text("Apply") }
}"#;
    let enabled_src = r#"@fret(1)
action apply()
skin Disabled { when .disabled { bg: #112233 } }
export component Main() {
    button &target(disabled: false, skin: Disabled) { on click => emit apply(); text("Apply") }
}"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(disabled_src).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let node = tree.children(mounted.root())[0];
    assert_eq!(
        tree.style(node).unwrap().background,
        Color::from_srgb8(17, 34, 51, 255)
    );
    assert!(tree.pseudo_state(node).contains(PseudoState::DISABLED));

    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(enabled_src).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.style(node).unwrap().background, Color::TRANSPARENT);
    assert!(!tree.pseudo_state(node).contains(PseudoState::DISABLED));

    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(disabled_src).unwrap(),
    )
    .unwrap();
    assert_eq!(
        tree.style(node).unwrap().background,
        Color::from_srgb8(17, 34, 51, 255)
    );
}

#[test]
fn theme_changes_keep_explicit_overrides_and_live_nodes() {
    let source = r#"@fret(1)
extern readonly dark_mode: Bool
extern readonly override_accent: Bool
tokens Palette { surface: Color = #111111; accent: Color = #000000 }
theme night for Palette { surface = #222222; accent = #ff0000 }
theme day for Palette { surface = #eeeeee; accent = #0000ff }
theme custom for Palette { accent = #00ff00 }
export component Main() {
    col &scope @theme(apply: dark_mode ? night : day) {
        frame &surface(bg: $Palette.surface)
        frame &accent(bg: override_accent ? #00ff00 : $Palette.accent)
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let scheme = store.key::<bool>("dark_mode");
    let explicit = store.key::<bool>("override_accent");
    assert!(store.set_typed(scheme, true));
    assert!(store.set_typed(explicit, false));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let [surface, accent] = ["surface", "accent"].map(|name| mount.named_node(name).unwrap());
    let background = |tree: &UiTree, node| tree.style(node).unwrap().background;
    let gray = |channel| Color::from_srgb8(channel, channel, channel, 255);
    assert_eq!(background(&tree, surface), gray(0x22));
    assert_eq!(background(&tree, accent), Color::from_srgb8(255, 0, 0, 255));
    assert!(store.set_typed(explicit, true));
    assert!(store.set_typed(scheme, false));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(background(&tree, surface), gray(0xee));
    assert_eq!(background(&tree, accent), Color::from_srgb8(0, 255, 0, 255));

    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&source.replace("dark_mode ? night : day", "dark_mode ? night : Palette"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(mount.named_node("surface"), Some(surface));
    assert_eq!(mount.named_node("accent"), Some(accent));
    assert_eq!(background(&tree, surface), gray(0x11));
    assert_eq!(background(&tree, accent), Color::from_srgb8(0, 255, 0, 255));
    assert!(store.set_typed(explicit, false));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(background(&tree, accent), Color::BLACK);
}

#[test]
fn themes_locale_and_transitions_update_their_own_projections() {
    let source = r#"@fret(1)
extern readonly contrasted: Bool
tokens Palette { accent: Color = #ff0000 }
theme dark for Palette { accent = #001122 }
theme contrast for Palette { accent = #ffffff }
skin Active {
    bg: $Palette.accent
    when .hover { bg: #00ff00; @transition(prop: .bg, duration: 180ms, curve: .ease_out) }
}
export component Main() {
    frame &active(skin: Active) @theme(apply: contrasted ? contrast : Palette)
    frame &scoped(bg: $Palette.accent) @theme(apply: dark)
    frame &overridden(skin: Active, bg: #0000ff)
    text &title(t("title"))
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let contrast = store.key::<bool>("contrasted");
    assert!(store.set_typed(contrast, false));
    let bundle = localized_bundle(source, "title = Fallback\n", "title = عنوان\n");
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            fret_data::runtime::BundleMountOptions {
                extern_paths: &[contrast.id()],
                ..Default::default()
            },
        )
        .unwrap();
    let [active, scoped, inline, title] =
        ["active", "scoped", "overridden", "title"].map(|name| mount.named_node(name).unwrap());
    assert_eq!(tree.text_content(title).unwrap().as_str(), "Fallback");
    let scoped_color = Color::from_srgb8(0x00, 0x11, 0x22, 255);
    assert_eq!(tree.style(scoped).unwrap().background, scoped_color);
    tree.clear_dirty();
    assert!(store.set_typed(contrast, true));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(active).unwrap().background, Color::WHITE);
    assert_eq!(tree.style(scoped).unwrap().background, scoped_color);
    assert!(tree.dirty_nodes().contains(&active));
    assert!(!tree.dirty_nodes().contains(&scoped));
    for id in [active, inline] {
        tree.set_pseudo_state(id, PseudoState::HOVERED, true);
    }
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(active).unwrap().background, Color::WHITE);
    let _ = tree.tick_animations(0.181);
    assert_eq!(
        tree.style(active).unwrap().background,
        Color::from_srgb8(0, 255, 0, 255)
    );
    assert_eq!(
        tree.style(inline).unwrap().background,
        Color::from_srgb8(0, 0, 255, 255)
    );
    store.set_system_locale(Some("ar"), Direction::Rtl);
    store.flush(&mut tree);
    tree.clear_dirty();
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        (tree.root_direction(), tree.root_locale()),
        (Direction::Rtl, Some("ar"))
    );
    assert!(tree.dirty_nodes().contains(&title));
    assert!(!tree.dirty_nodes().contains(&scoped));
    assert_eq!(tree.text_content(title).unwrap().as_str(), "عنوان");
}

#[test]
fn hot_reload_of_500_nodes_keeps_focus_and_state() {
    let document = |width, reloaded| {
        let mut source = format!(
            "@fret(1)\nextern tab: String\nextern readonly score: Int\nexport component Main() {{\n col &root(w: {width}px) {{\n"
        );
        if reloaded {
            source.push_str("text &inserted(f\"{score}\")\n");
        }
        for index in 0..500 {
            let index = if reloaded { 499 - index } else { index };
            writeln!(source, "text_input &row{index}(value <=> tab using .enter)").unwrap();
        }
        source.push_str(" }\n}\n");
        source
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let tab = store.path("tab");
    assert!(store.set(tab, "initial".into()));
    let score = store.key::<i32>("score");
    let _ = store.set_typed(score, 72);
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(&document(240, false)).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let panel = tree.children(mounted.root())[0];
    let children = tree.children(panel).to_vec();
    let focused = children[250];
    tree.set_focus(Some(focused));
    tree.set_pseudo_state(focused, PseudoState::HOVERED | PseudoState::ACTIVE, true);
    let edit = |trigger| ValueEdit {
        mode: EditMode::Absolute(UiValue::Str("saved".into())),
        phase: EditPhase::Commit,
        trigger,
        source_kind: ChangeSource::Keyboard,
    };
    assert!(!tree.edit_bound_value(focused, "value", edit(CommitPolicy::Change)));
    assert!(tree.set_text_selection_utf16(focused, [0, 7]));
    let _ = tree.dispatch(
        mounted.root(),
        InputEvent::TextCommit("saved".into()),
        Default::default(),
    );
    let _ = tree.dispatch(
        mounted.root(),
        InputEvent::KeyDown {
            stroke: KeyStroke {
                physical_key: None,
                key: KeyCode::Enter,
                modifiers: Modifiers::default(),
            },
            repeat: false,
        },
        Default::default(),
    );
    let published = store.publish_frame(&mut tree, []).unwrap();
    assert!(published.into_actions().any(|action| matches!(action,
        fret_core::UiAction::SetPath { path, phase: EditPhase::Commit, .. } if path == tab
    )));
    assert!(store.set(tab, "saved".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(focused), Some(&NodeKind::Text("saved".into())));
    tree.set_text_editing(focused, true);
    assert!(tree.set_text_selection_utf16(focused, [0, 5]));
    let _ = tree.dispatch(
        mounted.root(),
        InputEvent::TextCommit("draft".into()),
        Default::default(),
    );
    let steps = if cfg!(debug_assertions) { 1 } else { 20 };
    for step in 0..steps {
        let width = 300 + step % 2;
        let source = document(width, true);
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mounted,
            parse_blueprint(&source).unwrap(),
        )
        .unwrap();
        assert_eq!(
            tree.style(panel).unwrap().w,
            Some(fret_core::layout::AxisSizing::Fixed(Length::Px(
                width as f32
            )))
        );
    }
    let reordered = tree.children(panel).to_vec();
    assert!(reordered[1..].iter().eq(children.iter().rev()));
    assert_eq!(tree.text_content(reordered[0]).unwrap().as_str(), "72");
    assert_eq!(tree.focused(), Some(focused));
    assert!(
        tree.pseudo_state(focused)
            .contains(PseudoState::HOVERED | PseudoState::ACTIVE | PseudoState::FOCUSED)
    );
    assert_eq!(tree.kind(focused), Some(&NodeKind::Text("draft".into())));
    assert_eq!(store.get(tab), Some(&UiValue::Str("saved".into())));
    assert_eq!(store.origin(tab), Some(PathOrigin::Host));
    assert_eq!(store.get_typed(score), Some(72));
    assert_eq!(store.origin(score.id()), Some(PathOrigin::Host));
    let span = mounted.source_span(focused).unwrap();
    assert_eq!(span.file_id, 0);
    assert!(
        document(300, true)[span.start..span.start + span.len].starts_with("text_input &row250")
    );
    let error = parse_blueprint("@fret(1)\nskin Invalid { bg: #wrong }").unwrap_err();
    assert!(error.span.start > 0 && error.span.len > 0);
    let invalid_reload = r#"@fret(1)
extern readonly tab: Int
state discarded: String = "duplicate"
export component Main() { text(f"{tab}") }
"#;
    let error = patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(invalid_reload).unwrap(),
    )
    .unwrap_err();
    assert!(
        error
            .message
            .contains("extern conflicts with the host value")
    );
    assert!(
        store
            .find_path(&mounted.namespace().qualify("discarded"))
            .is_none()
    );
    assert_eq!(tree.children(panel), &reordered);
    assert_eq!(tree.focused(), Some(focused));
    let latest = UiValue::Str("latest".into());
    let _ = store.set(tab, latest.clone());
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(
        store
            .find_path(&mounted.namespace().qualify("current"))
            .is_none()
    );
    assert_eq!(
        tree.kind(children[0]),
        Some(&NodeKind::Text("latest".into()))
    );
    assert_eq!(tree.kind(focused), Some(&NodeKind::Text("draft".into())));
    tree.set_text_editing(focused, false);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(focused), Some(&NodeKind::Text("latest".into())));
}

#[test]
fn mounted_text_input_defers_reads_for_blur_and_enter_and_applies_each_commit_policy() {
    use fret_core::UiAction;

    for (name, after_edit, after_blur, after_enter) in [
        ("change", true, false, false),
        ("blur", false, true, false),
        ("enter", false, false, true),
    ] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let path = store.path("label");
        let _ = store.set(path, UiValue::Str("初".into()));
        let source = format!(
            r#"@fret(1)
extern label: String
export component Main() {{ text_input(value <=> label using .{name}); button {{ text("OK") }} }}"#
        );
        let mut mounted = mount_blueprint(
            &mut tree,
            &mut store,
            parse_blueprint(&source).unwrap(),
            "Main",
            None,
        )
        .unwrap();
        let root = mounted.root();
        let input = tree.children(root)[0];
        let next = tree.children(root)[1];
        tree.set_focus(Some(input));
        assert!(tree.wants_keyboard(root));
        let _ = tree.dispatch(
            root,
            InputEvent::ImePreedit {
                text: "中文".into(),
                selection_utf16: Some(fret_core::Utf16Range::new(1, 2)),
            },
            Default::default(),
        );
        if name != "change" {
            let _ = store.set(path, UiValue::Str("外部".into()));
        }
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.text_edit(input).unwrap().draft(), "初中文");
        assert!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        let _ = tree.dispatch(
            root,
            InputEvent::TextCommit("中".into()),
            Default::default(),
        );
        let edit = |store: &mut DataStore, tree: &mut UiTree, expected| {
            let actions = store
                .publish_frame(tree, [])
                .unwrap()
                .into_actions()
                .collect::<Vec<_>>();
            if expected {
                assert!(
                    matches!(actions.as_slice(), [UiAction::SetPath { source, path: target,
                    mode: EditMode::Absolute(value), phase: EditPhase::Commit, source_kind: ChangeSource::Keyboard,
                    surface, channel: None, .. }] if *source == input && *target == path && *surface == tree.surface_origin(root) && value.as_str() == Some("初中"))
                );
                let _ = store.set(path, UiValue::Str("初中".into()));
            } else {
                assert!(actions.is_empty());
            }
        };
        edit(&mut store, &mut tree, after_edit);
        let confirm = InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Enter, Modifiers::default()),
            repeat: false,
        };
        assert!(tree.dispatch(root, confirm, Default::default()).ime_owned);
        assert!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        let _ = tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke {
                    physical_key: None,
                    key: KeyCode::Enter,
                    modifiers: Modifiers::default(),
                },
                repeat: false,
            },
            Default::default(),
        );
        edit(&mut store, &mut tree, after_enter);
        let moved = tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke {
                    physical_key: None,
                    key: KeyCode::Tab,
                    modifiers: Modifiers::default(),
                },
                repeat: false,
            },
            Default::default(),
        );
        assert_eq!(moved.target, Some(next));
        edit(&mut store, &mut tree, after_blur);
        assert!(!tree.is_text_editing(input));
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.kind(input), Some(&NodeKind::Text("初中".into())));
    }
}

#[test]
fn declarative_text_editors_apply_multiline_and_primary_enter_submit() {
    use fret_core::UiAction;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.key::<SmolStr>("note");
    let _ = store.set_typed(path, "draft".into());
    let source = r#"@fret(1)
extern note: String
export component Main() {
    text_input(multiline: true, value: "notes", a11y_label: "Notes")
    text_input(multiline: true, value: "alias")
    text_input(multiline: true, value: "message")
    text_input(value: "line")
    text_input(value: "override", multiline: false)
    text_input(value <=> note using .enter, multiline: true, primary_enter_submit: true)
}
"#;
    let mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let fields = tree.children(root).to_vec();
    let enter = |tree: &mut UiTree, modifiers| {
        let _ = tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Enter, modifiers),
                repeat: false,
            },
            Default::default(),
        );
    };
    for (&field, expected) in
        fields
            .iter()
            .zip(["notes\n", "alias\n", "message\n", "line", "override"])
    {
        tree.set_focus(Some(field));
        assert!(tree.is_text_editing(field));
        enter(&mut tree, Modifiers::default());
        assert_eq!(tree.kind(field), Some(&NodeKind::Text(expected.into())));
        if expected.ends_with('\n') {
            enter(&mut tree, Modifiers::PRIMARY);
            assert!(tree.is_text_editing(field));
            assert_eq!(tree.kind(field), Some(&NodeKind::Text(expected.into())));
        }
    }

    let field = fields[5];
    tree.set_focus(Some(field));
    enter(&mut tree, Modifiers::default());
    assert_eq!(tree.kind(field), Some(&NodeKind::Text("draft\n".into())));
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    enter(&mut tree, Modifiers::PRIMARY);
    assert!(
        matches!(store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(), [UiAction::SetPath { source, path: target,
        mode: EditMode::Absolute(value), phase: EditPhase::Commit, source_kind: ChangeSource::Keyboard,
        channel: None, .. }] if *source == field && *target == path.id() && value.as_str() == Some("draft\n"))
    );
}

#[test]
fn declarative_text_selection_stays_read_only_across_reload() {
    use fret_core::{
        input::{PointerButton, PointerId, PointerPhase},
        layout::{LayoutPass, ViewportMetrics},
    };

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let value = store.key::<SmolStr>("prose");
    assert!(store.set_typed(value, "Read this".into()));
    let document = |option: &str| {
        parse_blueprint(&format!(
            r"
@fret(1)

extern readonly prose: String
    export component Main() {{ text &prose(prose, w: 100px, h: 24px, {option}) }}
"
        ))
    };
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        document("selectable: true").unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let prose = tree.children(root)[0];
    let select_all = |tree: &mut UiTree| {
        tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Character("a".into()), Modifiers::PRIMARY),
                repeat: false,
            },
            Default::default(),
        )
        .consumed
    };
    let select = |tree: &mut UiTree| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 30.0])));
        let button = PointerButton::Primary;
        for phase in [PointerPhase::Down(button), PointerPhase::Up(button)] {
            let _ = tree.dispatch(
                root,
                phase.at(PointerId::Mouse, [5.0, 5.0]),
                Default::default(),
            );
        }
        assert!(select_all(tree));
        assert_eq!(tree.copy_selection(root), Some("Read this"));
    };
    select(&mut tree);
    assert!(!tree.is_text_editing(prose));
    assert_eq!(tree.cut_selection(root, ChangeSource::Keyboard), None);
    assert!(!tree.paste_text(root, "paste", ChangeSource::Keyboard));
    for event in [
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Backspace, Modifiers::default()),
            repeat: false,
        },
        InputEvent::ImePreedit {
            text: "compose".into(),
            selection_utf16: None,
        },
        InputEvent::TextCommit("type".into()),
    ] {
        assert!(!tree.dispatch(root, event, Default::default()).accepts_text);
    }
    assert_eq!(tree.kind(prose), Some(&NodeKind::Text("Read this".into())));
    assert_eq!(tree.copy_selection(root), Some("Read this"));
    assert!(tree.drain_actions().next().is_none());
    assert_eq!(store.get_typed(value).as_deref(), Some("Read this"));

    let error = document("selectable: 1").unwrap_err();
    assert!(error.message.starts_with("E205:"), "{error}");
    assert_eq!(tree.copy_selection(root), Some("Read this"));

    for option in ["selectable: false", ""] {
        patch_blueprint(&mut tree, &mut store, &mut mount, document(option).unwrap()).unwrap();
        assert_eq!(tree.children(root), &[prose]);
        assert!(!select_all(&mut tree));
        assert_eq!(tree.copy_selection(root), None);
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mount,
            document("selectable: true").unwrap(),
        )
        .unwrap();
        select(&mut tree);
    }
}

#[test]
fn declarative_double_click_routes_a_trigger_to_the_authored_row() {
    use fret_core::{
        UiAction,
        input::{PointerButton, PointerId, PointerPhase},
        layout::{LayoutPass, ViewportMetrics},
    };

    let source = parse_blueprint(
        r#"@fret(1)
action studio_open() = "studio.open"
export component Main() {
    row &target(w: 100px, h: 24px) {
        on double_click => emit studio_open()
        text("Scene", w: 80px, h: 24px)
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let root = mount.root();
    let row = tree.children(root)[0];
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 30.0])));
    let button = PointerButton::Primary;
    let click = |tree: &mut UiTree| {
        for phase in [PointerPhase::Down(button), PointerPhase::Up(button)] {
            let response = tree.dispatch(
                root,
                phase.at(PointerId::Mouse, [5.0, 5.0]),
                Default::default(),
            );
            assert_eq!(response.target, Some(row));
        }
    };
    click(&mut tree);
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    click(&mut tree);
    let [
        UiAction::Trigger {
            source,
            action,
            source_kind,
            ..
        },
    ] = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>()[..]
    else {
        panic!("expected one double-click trigger");
    };
    assert_eq!(source, row);
    assert_eq!(source_kind, ChangeSource::Mouse);
    assert_eq!(store.action_interner().resolve(action), Some("studio.open"));
}

#[test]
fn retagging_a_composing_editor_keeps_its_key_and_discards_only_the_draft() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let old = r#"@fret(1)
export component Main() { text_input &field(value: "起点") }"#;
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(old).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mounted.root();
    let field = tree.children(root)[0];
    tree.set_focus(Some(field));
    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "終点".into(),
            selection_utf16: Some(fret_core::Utf16Range::new(1, 2)),
        },
        Default::default(),
    );
    assert_eq!(
        tree.marked_range_utf16(field),
        Some(fret_core::Utf16Range::new(2, 4))
    );
    let revised = r#"@fret(1)
export component Main() { frame &field }"#;
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(revised).unwrap(),
    )
    .unwrap();
    let replacement = tree.children(root)[0];
    assert!(tree.text_edit(field).is_none());
    assert_eq!(tree.kind(replacement), Some(&NodeKind::Box));
    assert!(tree.text_edit(replacement).is_none());
    assert!(tree.drain_actions().next().is_none());
}

#[test]
fn reload_only_migrates_compatible_keyed_editor_sessions() {
    use fret_core::{
        PointerId,
        input::PointerPhase,
        layout::{LayoutPass, ViewportMetrics},
    };

    let field = |identity: &str, path: &str, policy: &str, options: &str| {
        format!(
            r#"text_input {identity}(value <=> {path} using .{policy}, w: 100px, h: 30px, overflow_y: .scroll, {options})"#
        )
    };
    let document = |fields: &[String]| {
        parse_blueprint(&format!(
            "@fret(1)\nextern width: String\nextern opacity: String\nexport component Main() {{ {} }}",
            fields.join("\n")
        ))
        .unwrap()
    };
    for (identity, target, policy, options, insert, preserves) in [
        ("", "width", "blur", "", true, false),
        ("&field", "width", "blur", "", true, true),
        ("&field", "opacity", "blur", "", false, false),
        ("&field", "width", "enter", "", false, false),
        (
            "&field",
            "width",
            "blur",
            "multiline: false, primary_enter_submit: false",
            false,
            true,
        ),
        ("&field", "width", "blur", "multiline: true", false, false),
        (
            "&field",
            "width",
            "blur",
            "primary_enter_submit: true",
            false,
            false,
        ),
    ] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let width = store.key::<SmolStr>("width");
        let opacity = store.key::<SmolStr>("opacity");
        let _ = store.set_typed(width, "宽度".into());
        let _ = store.set_typed(opacity, "透明度".into());
        let mut mounted = document(&[field(identity, "width", "blur", "")])
            .compile(&[])
            .unwrap()
            .mount(&mut tree, &mut store, "Main", TRACK_CHANGES)
            .unwrap();
        let _ = mounted.take_delta(&mut store);
        let root = mounted.root();
        let id = tree.children(root)[0];
        let mut measure = |_, _: &NodeKind, _: fret_core::text::ResolvedTextStyle<'_>, _, _| {
            fret_core::layout::Size {
                width: 60.0,
                height: 120.0,
            }
        };
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([120.0, 100.0])).with_measure(&mut measure),
        );
        let bounds = tree.bounds(id).unwrap();
        let _ = tree.dispatch(
            root,
            PointerPhase::Wheel([0.0, 12.0], Default::default())
                .at(PointerId::Mouse, [bounds.x + 1.0, bounds.y + 1.0]),
            Default::default(),
        );
        assert_eq!(tree.scroll_offset(id), [0.0, 12.0]);
        tree.set_focus(Some(id));
        let _ = tree.dispatch(
            root,
            InputEvent::TextCommit("草".into()),
            Default::default(),
        );
        let _ = tree.dispatch(
            root,
            InputEvent::ImePreedit {
                text: "中文".into(),
                selection_utf16: Some(fret_core::Utf16Range::new(1, 2)),
            },
            Default::default(),
        );
        assert_eq!(tree.text_edit(id).unwrap().draft(), "宽度草中文");
        let mut revised = vec![field(identity, target, policy, options)];
        if insert {
            revised.insert(0, field("", "opacity", "blur", ""));
        }
        patch_blueprint(&mut tree, &mut store, &mut mounted, document(&revised)).unwrap();
        assert_eq!(tree.children(root)[usize::from(insert && preserves)], id);
        assert_eq!(
            mounted.take_delta(&mut store).sessions_reset.contains(&id),
            !preserves
        );
        if preserves {
            assert_eq!(tree.focused(), Some(id));
            assert_eq!(tree.text_edit(id).unwrap().draft(), "宽度草中文");
            assert_eq!(
                tree.marked_range_utf16(id),
                Some(fret_core::Utf16Range::new(3, 5))
            );
            assert_eq!(tree.scroll_offset(id), [0.0, 12.0]);
        } else {
            assert_eq!(tree.focused(), None);
            assert!(!tree.is_text_editing(id));
            assert_eq!(tree.marked_range_utf16(id), None);
            assert_eq!(tree.scroll_offset(id), [0.0; 2]);
            let expected = if target == "opacity" || insert {
                "透明度"
            } else {
                "宽度"
            };
            assert_eq!(tree.kind(id), Some(&NodeKind::Text(expected.into())));
        }
        let config = tree.text_edit(id).unwrap().config().unwrap();
        assert_eq!(config.multiline, options == "multiline: true");
        assert_eq!(
            config.submit_on_primary_enter,
            options == "primary_enter_submit: true"
        );
        assert!(tree.drain_actions().next().is_none());
        assert_eq!(store.get_typed(width).unwrap(), "宽度");
        assert_eq!(store.get_typed(opacity).unwrap(), "透明度");
    }
}

#[test]
fn two_mounted_trees_flush_shared_paths_without_aliasing_node_ids() {
    let mut store = DataStore::new();
    let hp = store.key::<i64>("player.hp");
    let _ = store.set_typed(hp, 10);
    let source = r#"@fret(1)
extern readonly hp: Int = "player.hp"
computed score: Int = hp * 2
export component Hud() { text(f"HUD {score}") }
export component World() { text(f"World {score}") }
"#;
    let mut hud = UiTree::new();
    let mut world = UiTree::new();
    let mut mount = |tree: &mut UiTree, template| {
        parse_blueprint(source)
            .unwrap()
            .compile(&[])
            .unwrap()
            .mount(tree, &mut store, template, TRACK_CHANGES)
            .unwrap()
    };
    let mut hud_mount = mount(&mut hud, "Hud");
    let mut world_mount = mount(&mut world, "World");
    let node = hud.children(hud_mount.root())[0];
    assert_eq!(world.children(world_mount.root()), [node]);
    let _ = store.set_typed(hp, 11);
    hud_mount.flush(&mut hud, &mut store).unwrap();
    assert_eq!(world.text_content(node).unwrap().as_str(), "World 20");
    world_mount.flush(&mut world, &mut store).unwrap();
    assert_eq!(hud.text_content(node).unwrap().as_str(), "HUD 22");
    assert_eq!(world.text_content(node).unwrap().as_str(), "World 22");
    assert!(world_mount.flush(&mut hud, &mut store).is_err());
    assert_eq!(
        hud_mount.unmount(&mut world, &mut store),
        MountDelta::default()
    );
    assert_eq!(world.text_content(node).unwrap().as_str(), "World 22");
    hud_mount.unmount(&mut hud, &mut store);
    let _ = store.set_typed(hp, 12);
    world_mount.flush(&mut world, &mut store).unwrap();
    assert_eq!(world.text_content(node).unwrap().as_str(), "World 24");
}

#[test]
fn host_containers_keep_rust_children_in_place_through_patch_and_flow() {
    use fret_core::NodeStyle;

    let tags = [CustomTagSpec::new("curve_editor", &[])];
    let template = |children| {
        parse_blueprint(&format!(
            r#"@fret(1)
struct Row {{ id: Int; label: String }}
extern readonly show: Bool
extern readonly rows: List<Row>
export component Main() {{
    col &panel {{
        {children}
        if show {{ frame &conditional }}
        for item in rows key item.id {{ frame &row_node }}
        frame &ordinary
    }}
}}"#
        ))
        .unwrap()
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let show = store.key::<bool>("show");
    let rows = store.path("rows");
    let _ = store.set_typed(show, false);
    let _ = store.set(rows, UiValue::List([row(1, "one"), row(2, "two")].into()));
    let mut mounted = template(
        r#"
host_slot &tools(key: "viewport_tools") { text &before("before"); text &after("after") }
curve_editor &curve
"#,
    )
    .compile(&tags)
    .unwrap()
    .mount(&mut tree, &mut store, "Main", TRACK_CHANGES)
    .unwrap();
    let slot = mounted.host_slot("viewport_tools").unwrap();
    let panel = tree.children(mounted.root())[0];
    let curve = tree.children(panel)[1];
    let ordinary = *tree.children(panel).last().unwrap();
    for id in [slot, curve] {
        assert!(mounted.is_host_container(id));
    }
    assert!(!mounted.is_host_container(ordinary));
    let [before, after]: [_; 2] = tree.children(slot).try_into().unwrap();
    let [a, b, point, stray] = [(); 4].map(|_| tree.spawn(NodeKind::Box, NodeStyle::default()));
    tree.append_child(slot, a).unwrap();
    tree.append_child(slot, b).unwrap();
    tree.reorder_children(slot, &[before, a, after, b]).unwrap();
    tree.append_child(curve, point).unwrap();
    assert!(mounted.check_ownership(&tree).next().is_none());
    tree.append_child(ordinary, stray).unwrap();
    mounted.take_delta(&mut store);
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        template(
            r#"
curve_editor &curve
host_slot &tools(key: "viewport_tools") { text &after("after"); text &before("before") }
"#,
        ),
    )
    .unwrap();
    assert_eq!(tree.children(panel)[..2], [curve, slot]);
    for (visible, items) in [
        (true, vec![row(2, "two"), row(3, "three")]),
        (false, vec![]),
    ] {
        let _ = store.set_typed(show, visible);
        let _ = store.set(rows, UiValue::List(items.into()));
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.children(slot), [after, a, before, b]);
        assert_eq!(tree.children(curve), [point]);
        assert_eq!(tree.children(ordinary), [stray]);
        assert!(mounted.check_ownership(&tree).eq([MountOwnership {
            parent: ordinary,
            child: stray
        }]));
    }
    mounted.take_delta(&mut store);
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        template(r#"curve_editor &curve;"#),
    )
    .unwrap();
    let delta = mounted.take_delta(&mut store);
    assert!(delta.removed.contains(&slot));
    assert!(mounted.host_slot("viewport_tools").is_none());
    assert!(tree.kind(slot).is_none());
    assert!(tree.kind(a).is_none() && tree.kind(b).is_none());
    assert_eq!(tree.children(curve), [point]);
    assert!(parse_blueprint("@fret(1)\nexport component Main() { host_slot }").is_err());
}

#[test]
fn keyed_for_rows_keep_their_editor_when_reordered() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let _ = store.set(rows, UiValue::List([row(1, "a"), row(2, "b")].into()));
    let source = r#"@fret(1)
struct Row { id: Int; label: String }
extern readonly rows: List<Row>
extern readonly other: List<Row>
export component Main() {
    for item in rows key item.id { text_input &editor(value: item.label) }
}
"#;
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let original = tree.children(mount.root())[0];
    tree.set_focus(Some(original));
    let _ = tree.dispatch(
        mount.root(),
        InputEvent::ImePreedit {
            text: "中文".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    let _ = store.set(rows, UiValue::List([row(2, "b"), row(1, "a")].into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(mount.root())[1], original);
    assert_eq!(tree.focused(), Some(original));
    assert_eq!(
        tree.marked_range_utf16(original),
        Some(fret_core::Utf16Range::new(1, 3))
    );

    let other = store.path("other");
    let _ = store.set(other, UiValue::List([row(1, "different list")].into()));
    let inserted = source.replace(
        "export component Main() {",
        r#"export component Main() {
        for item in other key item.id { text_input &other_editor(value: item.label) }
    "#,
    );
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&inserted).unwrap(),
    )
    .unwrap();
    let children = tree.children(mount.root());
    assert_eq!(children[2], original);
    assert_ne!(children[0], original);
    assert_eq!(tree.focused(), Some(original));
    assert_eq!(
        tree.marked_range_utf16(original),
        Some(fret_core::Utf16Range::new(1, 3))
    );
}

#[test]
fn recovering_focus_skips_every_positional_field_reused_by_a_patch() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    for name in ["width", "height", "opacity"] {
        let key = store.key::<SmolStr>(name);
        let _ = store.set_typed(key, name.into());
    }
    let source = r#"@fret(1)
extern width: String
extern height: String
extern opacity: String
export component Main() {
    text_input(value <=> width)
    text_input(value <=> height)
}
"#;
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let width = tree.children(root)[0];
    tree.set_focus(Some(width));
    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "输入".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    let revised = source.replace(
        "export component Main() {",
        "export component Main() { text_input(value <=> opacity);",
    );
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&revised).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(root)[0], width);
    assert_eq!(tree.focused(), None);
    let _ = tree.dispatch(
        root,
        InputEvent::TextCommit("输入".into()),
        Default::default(),
    );
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(tree.kind(width), Some(&NodeKind::Text("opacity".into())));
}

#[test]
fn retagging_a_custom_controller_clears_its_retired_projection() {
    use fret_core::{
        FocusMode,
        semantics::{SemanticsNode, SemanticsRole},
    };

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = parse_blueprint("@fret(1)\nexport component Main() { catalog &items }")
        .unwrap()
        .compile(&[CustomTagSpec::new("catalog", &[])])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", TRACK_CHANGES)
        .unwrap();
    let root = mount.root();
    let node = tree.children(root)[0];
    let occupant = tree.occupant_id(node).unwrap();
    let mut semantics = SemanticsNode::new(SemanticsRole::ListBox);
    semantics.size_of_set = Some(12);
    tree.node_mut(node)
        .unwrap()
        .set_semantics(Some(semantics))
        .unwrap();
    tree.set_control_focus_mode(node, Some(FocusMode::All));
    assert!(tree.set_focus_in(root, node));

    let replacement = "@fret(1)\nexport component Main() { frame &items(a11y_label: \"Catalog\") }";
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(replacement).unwrap(),
    )
    .unwrap();

    let [replacement]: [_; 1] = tree.children(root).try_into().unwrap();
    assert!(!occupant.is_live_in(&tree));
    assert_eq!(tree.focused(), None);
    assert_eq!(tree.focus_mode(replacement), FocusMode::None);
    let semantics = tree.semantic_node(replacement).unwrap();
    assert_eq!(semantics.role, SemanticsRole::Box);
    assert_eq!(semantics.size_of_set, None);
    assert_eq!(semantics.label.as_deref(), Some("Catalog"));
}

#[test]
fn retagging_a_host_slot_before_the_first_delta_reports_its_removal() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(
        r#"@fret(1)
export component Main() { host_slot &tools(key: "tools") }"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap()
    .mount(&mut tree, &mut store, "Main", TRACK_CHANGES)
    .unwrap();
    let slot = mount.host_slot("tools").unwrap();
    let child = tree.spawn(NodeKind::Box, Default::default());
    tree.append_child(slot, child).unwrap();
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(
            r#"@fret(1)
export component Main() { frame &tools }"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(mount.take_delta(&mut store).removed, [slot]);
    assert!(tree.kind(child).is_none());
    assert!(tree.kind(slot).is_none());
    assert!(mount.check_ownership(&tree).next().is_none());
}

#[test]
fn retagging_a_host_slot_as_a_custom_container_removes_its_rust_subtree() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let tags = [CustomTagSpec::new("data_grid", &[])];
    let mut mount = parse_blueprint(
        r#"@fret(1)
export component Main() { host_slot &tools(key: "tools") }"#,
    )
    .unwrap()
    .compile(&tags)
    .unwrap()
    .mount(&mut tree, &mut store, "Main", TRACK_CHANGES)
    .unwrap();
    let slot = mount.host_slot("tools").unwrap();
    let child = tree.spawn(NodeKind::Box, Default::default());
    tree.append_child(slot, child).unwrap();
    mount.take_delta(&mut store);
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(
            r#"@fret(1)
export component Main() { data_grid &tools }"#,
        )
        .unwrap(),
    )
    .unwrap();
    let replacement = tree.children(mount.root())[0];
    assert_eq!(mount.tag(replacement), Some("data_grid"));
    assert!(mount.is_host_container(replacement));
    let delta = mount.take_delta(&mut store);
    assert_eq!(delta.removed, [slot]);
    assert_eq!(delta.spawned, [replacement]);
    assert!(tree.kind(slot).is_none() && tree.kind(child).is_none());
    assert!(tree.children(replacement).is_empty());
}

#[test]
fn input_and_motion_tokens_stay_scoped_across_shared_trees() {
    use fret_core::ActiveInputDevice::{Gamepad, Keyboard};
    let mut store = DataStore::new();
    let source = r#"@fret(1)
export component Main() {
    text_input &editor(value: "width")
    text &motion(f"{$env.prefers_reduced_motion}")
}
"#;
    let mount = |store: &mut DataStore, tree: &mut UiTree| {
        mount_blueprint(tree, store, parse_blueprint(source).unwrap(), "Main", None).unwrap()
    };
    let mut hud = UiTree::new();
    let mut hud_mount = mount(&mut store, &mut hud);
    let root = hud_mount.root();
    let input = hud.children(root)[0];
    let _ = hud.dispatch(
        root,
        InputEvent::Confirm {
            seat: fret_core::SeatId::PRIMARY,
            device: Keyboard,
        },
        Default::default(),
    );
    hud_mount.flush(&mut hud, &mut store).unwrap();

    let mut world = UiTree::new();
    let mut world_mount = mount(&mut store, &mut world);
    world.set_reduced_motion(true);
    let _ = world.dispatch(
        world_mount.root(),
        InputEvent::Confirm {
            seat: fret_core::SeatId::PRIMARY,
            device: Gamepad,
        },
        Default::default(),
    );
    world_mount.flush(&mut world, &mut store).unwrap();
    let mut idle = UiTree::new();
    let _idle_mount = mount(&mut store, &mut idle);
    hud_mount.flush(&mut hud, &mut store).unwrap();
    assert_eq!(hud.children(root).len(), 2);
    assert_eq!(
        hud.text_content(hud.children(root)[1]).unwrap().as_str(),
        "false"
    );

    hud.set_focus(Some(input));
    let _ = hud.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "中文".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    for _ in 0..3 {
        world_mount.flush(&mut world, &mut store).unwrap();
        hud_mount.flush(&mut hud, &mut store).unwrap();
        assert_eq!(hud.focused(), Some(input));
        assert_eq!(
            hud.marked_range_utf16(input),
            Some(fret_core::Utf16Range::new(5, 7))
        );
        assert_eq!(hud.children(root).len(), 2);
    }
}

#[test]
fn cancelling_a_live_text_session_never_targets_the_replacement_binding() {
    use fret_core::{NodeStyle, UiAction, WriteBinding};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [width, opacity] = ["width", "opacity"].map(|name| store.key::<SmolStr>(name));
    let _ = store.set_typed(width, "before".into());
    let _ = store.set_typed(opacity, "other".into());
    let source = r#"@fret(1)
extern width: String
extern opacity: String
export component Main() { text_input &field(value <=> width) }"#;
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let field = tree.children(root)[0];
    let fallback = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(root, fallback).unwrap();
    tree.set_write_bindings(
        field,
        &[(
            "value".into(),
            WriteBinding {
                path: width.id(),
                commit: CommitPolicy::Session,
            },
        )],
    );
    tree.set_focus(Some(field));
    let _ = tree.dispatch(
        root,
        InputEvent::TextCommit(" live".into()),
        Default::default(),
    );
    assert_eq!(store.publish_frame(&mut tree, []).unwrap().actions.len(), 2);
    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "中文".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    let revised = source.replace("<=> width", "<=> opacity");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&revised).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.focused(), Some(fallback));
    assert_eq!(tree.kind(field), Some(&NodeKind::Text("other".into())));
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.as_slice(), [UiAction::SetPath { source, path,
        mode: EditMode::Absolute(value), phase: EditPhase::Cancel, source_kind: ChangeSource::Programmatic,
        surface, channel: None, .. }] if *source == field && *path == width.id() && *surface == tree.surface_origin(root) && value.as_str() == Some("before")),
        "{actions:?}"
    );
}

#[test]
fn reusing_positional_slots_releases_capture_and_cancels_their_drag() {
    use fret_core::{
        PointerButton, PointerId,
        input::{DragKindId, DragPayload, PointerCapture, PointerPhase},
    };
    use fret_render::Rect;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = r#"@fret(1)
export component Main() { frame; viewport; frame &compatible }"#;
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", TRACK_CHANGES)
        .unwrap();
    let root = mount.root();
    let [draggable, captured, keyed]: [_; 3] = tree.children(root).try_into().unwrap();
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 120.0, 40.0)))
        .unwrap();
    for (i, node) in [draggable, captured, keyed].into_iter().enumerate() {
        tree.node_mut(node)
            .and_then(|mut node| node.set_bounds(Rect::new(i as f32 * 40.0, 0.0, 40.0, 40.0)))
            .unwrap();
    }
    tree.set_drag_source(draggable, Some(DragPayload::new(DragKindId(1), 5)));
    let touch = PointerId::Touch(1);
    let primary = PointerButton::Primary;
    let _ = tree.dispatch(
        root,
        PointerPhase::Down(primary).at(touch, [4.0, 4.0]),
        Default::default(),
    );
    let _ = tree.dispatch(
        root,
        PointerPhase::Move([12.0, 0.0]).at(touch, [16.0, 4.0]),
        Default::default(),
    );
    assert_eq!(tree.drag_session().unwrap().pointer(), touch);
    for (id, target, pointer_lock) in [
        (PointerId::Mouse, captured, true),
        (PointerId::Pen(7), keyed, false),
    ] {
        assert!(tree.capture_pointer(PointerCapture {
            id,
            target,
            button: primary,
            pointer_lock,
            cancel_on_escape: true
        }));
    }
    assert_eq!(tree.take_pointer_lock_request(), Some(true));
    let _ = tree.dispatch(
        root,
        PointerPhase::Move([5.0, 0.0]).at(PointerId::Mouse, [45.0, 4.0]),
        Default::default(),
    );
    assert!(tree.pseudo_state(captured).contains(PseudoState::HOVERED));
    mount.take_delta(&mut store);
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(
            r#"@fret(1)
export component Main() { text &inserted("inserted"); frame; viewport; frame &compatible }"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(root)[3], keyed);
    assert!(tree.kind(draggable).is_none());
    assert!(tree.kind(captured).is_none());
    assert!(tree.drag_session().is_none());
    assert!(tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(
        tree.pointer_capture(PointerId::Pen(7)).unwrap().target,
        keyed
    );
    assert_eq!(tree.take_pointer_lock_request(), Some(false));
    assert_eq!(mount.take_delta(&mut store).removed, [draggable, captured]);
    assert!(
        tree.dispatch(
            root,
            PointerPhase::Up(primary).at(touch, [300.0, 4.0]),
            Default::default()
        )
        .consumed
    );
}

#[test]
fn reloading_the_source_of_a_transferred_drag_suppresses_the_foreign_drop() {
    use fret_core::{
        PointerButton, PointerId,
        input::{DragKindId, DragPayload, DropTarget, PointerPhase},
    };
    use fret_render::Rect;

    let mut source = UiTree::new();
    let mut target = UiTree::new();
    let mut store = DataStore::new();
    let document = || {
        parse_blueprint(
            r#"@fret(1)
export component Main() { frame }
"#,
        )
        .unwrap()
    };
    let mut mount = mount_blueprint(&mut source, &mut store, document(), "Main", None).unwrap();
    let root = mount.root();
    let node = source.children(root)[0];
    let bounds = Rect::new(0.0, 0.0, 40.0, 40.0);
    source
        .node_mut(root)
        .and_then(|mut node| node.set_bounds(bounds))
        .unwrap();
    source
        .node_mut(node)
        .and_then(|mut node| node.set_bounds(bounds))
        .unwrap();
    let kind = DragKindId(5);
    source.set_drag_source(node, Some(DragPayload::new(kind, 1)));
    let pointer = PointerId::Mouse;
    let button = PointerButton::Primary;
    let _ = source.dispatch(
        root,
        PointerPhase::Down(button).at(pointer, [4.0, 4.0]),
        Default::default(),
    );
    let _ = source.dispatch(
        root,
        PointerPhase::Move([12.0, 0.0]).at(pointer, [16.0, 4.0]),
        Default::default(),
    );
    let drag = source.take_drag_session().unwrap();

    let drop = target.spawn(NodeKind::Box, Default::default());
    target
        .node_mut(drop)
        .and_then(|mut node| node.set_bounds(bounds))
        .unwrap();
    target.set_drop_target(
        drop,
        Some(DropTarget {
            accepts: [kind].into_iter().collect(),
            zones: Default::default(),
            allow_ui_descendant: false,
        }),
    );
    target.resume_drag_session(drop, drag, [8.0, 8.0]).unwrap();
    let _ = target.dispatch(
        drop,
        PointerPhase::Move([1.0, 0.0]).at(pointer, [9.0, 8.0]),
        Default::default(),
    );
    assert!(target.drag_over().is_some());
    target.reset_interactive_state(drop);
    assert!(target.drag_over().is_none());
    assert!(target.drag_session().is_some());
    let _ = target.dispatch(
        drop,
        PointerPhase::Move([1.0, 0.0]).at(pointer, [10.0, 8.0]),
        Default::default(),
    );
    assert!(target.drag_over().is_some());

    let drag = target.take_drag_session().unwrap();
    patch_blueprint(&mut source, &mut store, &mut mount, document()).unwrap();
    assert_eq!(source.children(root), [node]);
    assert!(target.resume_drag_session(drop, drag, [9.0, 8.0]).is_err());
    assert!(target.drag_session().is_none() && target.drag_over().is_none());
    assert!(target.drain_actions().next().is_none());
}

#[test]
fn transferred_drag_completion_never_triggers_a_reloaded_sources_handler() {
    use fret_core::{
        EventKind, PointerButton, PointerId, UiAction,
        input::{DragKindId, DropTarget, PointerPhase},
    };
    use fret_render::Rect;

    for accepted in [true, false] {
        let mut origin = UiTree::new();
        let mut receiver = UiTree::new();
        let mut store = DataStore::new();
        let document = |action: &str| {
            parse_blueprint(&format!(
                r#"@fret(1)
action ended() = "{action}.end"
action cancelled() = "{action}.cancel"
export component Main() {{
    frame &source(draggable: true, drag_kind: 17, drag_handle: 1) {{
        on drag_end => emit ended()
        on drag_cancel => emit cancelled()
    }}
}}
"#
            ))
            .unwrap()
        };
        let mut mount =
            mount_blueprint(&mut origin, &mut store, document("old"), "Main", None).unwrap();
        let root = mount.root();
        let source = origin.children(root)[0];
        assert!(origin.has_node_event(source, &EventKind::DragEnd));
        assert!(origin.has_node_event(source, &EventKind::DragCancel));
        let identity = origin.semantics_id(source);
        let bounds = Rect::new(0.0, 0.0, 40.0, 40.0);
        origin.node_mut(source).unwrap().set_bounds(bounds).unwrap();
        let target = receiver.spawn(NodeKind::Box, Default::default());
        receiver
            .node_mut(target)
            .unwrap()
            .set_bounds(bounds)
            .unwrap();
        receiver.set_drop_target(target, Some(DropTarget::new(DragKindId(17))));
        let pointer = PointerId::Mouse;
        let button = PointerButton::Primary;
        let _ = origin.dispatch(
            root,
            PointerPhase::Down(button).at(pointer, [4.0, 4.0]),
            Default::default(),
        );
        let _ = origin.dispatch(
            root,
            PointerPhase::Move([12.0, 0.0]).at(pointer, [16.0, 4.0]),
            Default::default(),
        );
        receiver
            .resume_drag_session(target, origin.take_drag_session().unwrap(), [8.0, 8.0])
            .unwrap();
        let release = |tree: &mut UiTree| {
            let _ = tree.dispatch(
                target,
                PointerPhase::Up(button).at(pointer, [8.0, 8.0]),
                Default::default(),
            );
        };
        if accepted {
            release(&mut receiver);
            assert!(matches!(
                receiver.pending_actions(),
                [UiAction::DragDrop { .. }]
            ));
            assert!(origin.has_pending_drag_events());
        }
        patch_blueprint(&mut origin, &mut store, &mut mount, document("new")).unwrap();
        assert_eq!(origin.children(root), [source]);
        assert_eq!(origin.semantics_id(source), identity);
        assert!(origin.has_node_event(source, &EventKind::DragEnd));
        assert!(origin.has_node_event(source, &EventKind::DragCancel));
        if !accepted {
            release(&mut receiver);
            assert!(receiver.pending_actions().is_empty());
        }
        let actions: Vec<_> = store
            .publish_frame(&mut origin, [])
            .unwrap()
            .into_actions()
            .collect();
        assert!(
            if accepted {
                matches!(actions.as_slice(), [UiAction::DragEnd { source: id, .. }] if *id == source)
            } else {
                matches!(actions.as_slice(), [UiAction::DragCancel { source: id, .. }] if *id == source)
            },
            "unexpected completion actions: {actions:?}"
        );
    }
}

#[test]
fn unmount_retires_drag_sources_and_drop_targets_reparented_out_of_the_mount() {
    use fret_core::{
        PointerButton, PointerId,
        input::{DragKindId, DragPayload, PointerPhase},
    };
    use fret_render::Rect;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let external = tree.spawn(NodeKind::Box, Default::default());
    let runtime_source = tree
        .spawn_child(external, NodeKind::Box, Default::default())
        .unwrap();
    tree.set_drag_source(runtime_source, Some(DragPayload::new(DragKindId(17), 2)));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(
            r#"@fret(1)
export component Main() {
    frame &source(draggable: true, drag_kind: 17, drag_handle: 1)
    frame &target(drop_kinds: 17)
}
"#,
        )
        .unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let [source, target]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    for (node, left) in [(source, 0.0), (target, 50.0), (runtime_source, 100.0)] {
        tree.append_child(external, node).unwrap();
        tree.node_mut(node)
            .unwrap()
            .set_bounds(Rect::new(left, 0.0, 40.0, 40.0))
            .unwrap();
    }
    let pointer = PointerId::Mouse;
    let button = PointerButton::Primary;
    let start = |tree: &mut UiTree, x| {
        let _ = tree.dispatch(
            external,
            PointerPhase::Down(button).at(pointer, [x, 5.0]),
            Default::default(),
        );
        let _ = tree.dispatch(
            external,
            PointerPhase::Move([55.0 - x, 0.0]).at(pointer, [55.0, 5.0]),
            Default::default(),
        );
    };
    start(&mut tree, 5.0);
    assert_eq!(tree.drag_over().map(|hit| hit.0), Some(target));
    let _ = tree.dispatch(
        external,
        PointerPhase::Up(button).at(pointer, [55.0, 5.0]),
        Default::default(),
    );
    let _ = mount.unmount(&mut tree, &mut store);
    assert_eq!(tree.parent(source), Some(external));
    assert_eq!(tree.parent(target), Some(external));

    start(&mut tree, 5.0);
    assert!(tree.drag_session().is_none());
    let _ = tree.dispatch(
        external,
        PointerPhase::Up(button).at(pointer, [55.0, 5.0]),
        Default::default(),
    );
    start(&mut tree, 105.0);
    assert!(tree.drag_session().is_some());
    assert!(tree.drag_over().is_none());
}

#[test]
fn authored_drag_props_mount_and_reconcile_bound_sources_targets_and_routes() {
    use fret_core::{
        DragEffect, NodeKind, PointerButton, PointerId, UiAction,
        input::{DragKindId, DropZone, PointerPhase},
    };
    use fret_render::Rect;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let enabled = store.key::<bool>("drag.enabled");
    let kinds = store.path("drag.targets");
    let handles = store.path("drag.entities");
    assert!(store.set_typed(enabled, true));
    assert!(store.set(
        kinds,
        UiValue::List([UiValue::U64(17), UiValue::U64(42)].into())
    ));
    assert!(store.set(
        handles,
        UiValue::List([UiValue::U64(5), UiValue::U64(u64::MAX)].into())
    ));
    let source = r##"@fret(1)
extern readonly enabled: Bool = "drag.enabled"
extern readonly entities: List<u64> = "drag.entities"
extern readonly targets: List<u64> = "drag.targets"
action studio_cancel() = "studio.cancel"
action studio_drop(String) = "studio.drop"
action studio_end() = "studio.end"
action studio_start() = "studio.start"
export component Main() {
    col &source(draggable: enabled, drag_kind: 17, drag_handle: entities, drag_effect: .copy, drag_preview: &ghost) {
        on drag_start => emit studio_start()
        on drag_end => emit studio_end()
        on drag_cancel => emit studio_cancel()
        frame &ghost(bg: #304050)
    }
    frame &target(drop_kinds: targets, drop_zones: .vertical_inset) { on drop => emit studio_drop("target") }
}
"##;
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let [from, to]: [_; 2] = tree.children(root).try_into().unwrap();
    let ghost = tree.children(from)[0];
    for (id, bounds) in [
        (root, Rect::new(0.0, 0.0, 160.0, 80.0)),
        (from, Rect::new(0.0, 0.0, 50.0, 80.0)),
        (ghost, Rect::new(25.0, 10.0, 22.0, 16.0)),
        (to, Rect::new(60.0, 0.0, 100.0, 80.0)),
    ] {
        tree.node_mut(id)
            .and_then(|mut node| node.set_bounds(bounds))
            .unwrap();
    }
    let pointer = PointerId::Mouse;
    let primary = PointerButton::Primary;
    let start = |tree: &mut UiTree| {
        let _ = tree.dispatch(
            root,
            PointerPhase::Down(primary).at(pointer, [5.0, 5.0]),
            Default::default(),
        );
        let _ = tree.dispatch(
            root,
            PointerPhase::Move([65.0, 15.0]).at(pointer, [70.0, 20.0]),
            Default::default(),
        );
    };
    let action_name = |store: &DataStore, action: &UiAction, name| matches!(action, UiAction::Trigger { action, .. } if store.action_interner().resolve(*action) == Some(name));
    start(&mut tree);
    let drag = tree.drag_session().unwrap().payload();
    assert_eq!(
        (drag.kind, drag.handles.as_slice(), drag.effect),
        (DragKindId(17), [5, u64::MAX].as_slice(), DragEffect::Copy)
    );
    let preview = tree.surface_layers(root).next().unwrap().root;
    assert_eq!(tree.kind(preview), Some(&NodeKind::Box));
    assert_eq!(
        tree.visual_bounds(preview),
        Some(Rect::new(78.0, 28.0, 22.0, 16.0))
    );
    assert_eq!(tree.drag_over(), Some((to, DropZone::Inside)));
    let _ = tree.dispatch(
        root,
        PointerPhase::Up(primary).at(pointer, [70.0, 65.0]),
        Default::default(),
    );
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let [started, drop, target_action, ended, source_action] = actions.as_slice() else {
        panic!("{actions:?}")
    };
    assert!(action_name(&store, started, "studio.start"));
    assert!(
        matches!(drop, UiAction::DragDrop { source: Some(id), target, zone: DropZone::After, .. } if (*id, *target) == (from, to))
    );
    assert!(action_name(&store, target_action, "studio.drop"));
    assert!(
        matches!(target_action, UiAction::Trigger { payload: Some(value), .. } if value.as_str() == Some("target"))
    );
    assert!(matches!(ended, UiAction::DragEnd { source, .. } if *source == from));
    assert!(action_name(&store, source_action, "studio.end"));

    assert!(store.set(kinds, UiValue::List([UiValue::U64(99)].into())));
    mount.flush(&mut tree, &mut store).unwrap();
    start(&mut tree);
    assert!(tree.drag_over().is_none());
    let _ = tree.dispatch(root, InputEvent::WindowFocus(false), Default::default());
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.as_slice(), [start, UiAction::DragCancel { source, .. }, cancel]
        if *source == from && action_name(&store, start, "studio.start") && action_name(&store, cancel, "studio.cancel"))
    );

    assert!(store.set_typed(enabled, false));
    mount.flush(&mut tree, &mut store).unwrap();
    let _ = tree.dispatch(root, InputEvent::WindowFocus(true), Default::default());
    start(&mut tree);
    assert!(tree.drag_session().is_none());
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
}

#[test]
fn explicit_editor_ids_survive_parent_and_control_flow_restructuring() {
    let field = r#"text_input &title(value: "original")"#;
    for (declaration, before, after) in [
        (
            "",
            format!("frame {{ {field} }}"),
            format!("col {{ frame {{ {field} }} }}"),
        ),
        (
            "",
            format!("if show {{ {field} }}"),
            format!(
                r#"if !show {{ text_input &alternative(value: "alternate") }}; if show {{ {field} }}"#
            ),
        ),
        (
            r#"component Field() { text_input &title(value: "original") }"#,
            "Field &existing;".into(),
            "Field &added; Field &existing;".into(),
        ),
    ] {
        let document = |body: &str| {
            parse_blueprint(&format!(
                "@fret(1)\nextern readonly show: Bool\n{declaration}\nexport component Main() {{\n{body}\n}}"
            ))
            .unwrap()
        };
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let show = store.key::<bool>("show");
        let _ = store.set_typed(show, true);
        let mut mount = document(&before)
            .compile(&[])
            .unwrap()
            .mount(&mut tree, &mut store, "Main", TRACK_CHANGES)
            .unwrap();
        let root = mount.root();
        let branch = tree.children(root)[0];
        let input = tree.children(branch).first().copied().unwrap_or(branch);
        mount.take_delta(&mut store);
        tree.set_focus(Some(input));
        let other_seat = fret_core::SeatId(1);
        assert!(tree.set_focus_for_seat(root, other_seat, input));
        let _ = tree.dispatch(
            root,
            InputEvent::ImePreedit {
                text: "入力".into(),
                selection_utf16: None,
            },
            Default::default(),
        );
        assert!(tree.marked_range_utf16(input).is_some());
        patch_blueprint(&mut tree, &mut store, &mut mount, document(&after)).unwrap();
        assert!(
            !mount.take_delta(&mut store).sessions_reset.contains(&input),
            "{after}"
        );
        assert_eq!(tree.focused_for_seat(other_seat), Some(input), "{after}");
        assert!(
            tree.pseudo_state(input).contains(PseudoState::FOCUSED),
            "{after}"
        );
        assert!(tree.marked_range_utf16(input).is_some(), "{after}");
        assert_eq!(
            tree.kind(input),
            Some(&NodeKind::Text("original入力".into())),
            "{after}"
        );
    }
}

#[test]
fn identical_source_reload_keeps_ime_under_anonymous_containers() {
    let source = r#"@fret(1)
extern draft: String
export component Main() {
    frame {
        frame {
            text_input(value <=> draft using .enter)
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let draft_path = store.path("draft");
    assert!(store.set(draft_path, "original".into()));
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", TRACK_CHANGES)
        .unwrap();
    let root = mount.root();
    let outer = tree.children(root)[0];
    let inner = tree.children(outer)[0];
    let editor = tree.children(inner)[0];
    mount.take_delta(&mut store);
    tree.set_focus(Some(editor));
    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "入力".into(),
            selection_utf16: Some(fret_core::Utf16Range::new(1, 2)),
        },
        Default::default(),
    );
    let marked = tree.marked_range_utf16(editor);
    assert!(marked.is_some());
    let draft = tree.text_edit(editor).unwrap().draft().to_owned();

    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(source).unwrap(),
    )
    .unwrap();

    assert_eq!(tree.children(root), [outer]);
    assert_eq!(tree.children(outer), [inner]);
    assert_eq!(tree.children(inner), [editor]);
    assert_eq!(tree.focused(), Some(editor));
    assert_eq!(tree.marked_range_utf16(editor), marked);
    assert_eq!(tree.text_edit(editor).unwrap().draft(), draft);
    assert!(mount.take_delta(&mut store).sessions_reset.is_empty());
    let _ = tree.dispatch(
        root,
        InputEvent::TextCommit("確定".into()),
        Default::default(),
    );
    assert_eq!(tree.marked_range_utf16(editor), None);
    assert_eq!(tree.text_edit(editor).unwrap().draft(), "original確定");
}

#[test]
fn runtime_flow_and_theme_refreshes_keep_unkeyed_sessions() {
    use fret_core::layout::{LayoutPass, ViewportMetrics};
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let show = store.key::<bool>("show");
    let _ = store.set_typed(show, false);
    let use_dark = store.key::<bool>("use_dark");
    let _ = store.set_typed(use_dark, false);
    let mut mount = parse_blueprint(
        r#"@fret(1)
extern readonly show: Bool
extern readonly use_dark: Bool
tokens Palette { surface: Color = #ffffff }
theme dark for Palette { surface = #000000 }
export component Main() {
    text_input(value: "original", bg: $Palette.surface) @theme(apply: use_dark ? dark : Palette)
    scroll_view &scroll(axis: .y, w: 100px, h: 20px) { frame(w: 10px, h: 120px) }
    if show { frame &optional }
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap()
    .mount(&mut tree, &mut store, "Main", TRACK_CHANGES)
    .unwrap();
    let root = mount.root();
    let [input, scroll, optional]: [_; 3] = tree.children(root).try_into().unwrap();
    assert_eq!(
        tree.style(optional).unwrap().display_mode,
        fret_core::layout::DisplayMode::None
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 80.0])));
    let bounds = tree.bounds(scroll).unwrap();
    let _ = tree.dispatch(
        root,
        fret_core::input::PointerPhase::Wheel([0.0, 10.0], Default::default()).at(
            fret_core::PointerId::Mouse,
            [bounds.x + 1.0, bounds.y + 1.0],
        ),
        Default::default(),
    );
    assert_eq!(tree.scroll_offset(scroll), [0.0, 10.0]);
    tree.set_focus(Some(input));
    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "草稿".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    let draft = tree.text_edit(input).unwrap().draft().to_owned();
    assert!(draft.contains("草稿"));
    mount.take_delta(&mut store);
    let _ = store.set_typed(show, true);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.style(optional).unwrap().display_mode,
        fret_core::layout::DisplayMode::Auto
    );
    assert!(store.set_typed(use_dark, true));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(input).unwrap().background, Color::BLACK);
    assert_eq!(tree.children(root)[..2], [input, scroll]);
    assert_eq!(tree.focused(), Some(input));
    assert_eq!(tree.text_edit(input).unwrap().draft(), draft);
    assert!(tree.marked_range_utf16(input).is_some());
    assert_eq!(tree.scroll_offset(scroll), [0.0, 10.0]);
    assert!(mount.take_delta(&mut store).sessions_reset.is_empty());
}

#[test]
fn unchanged_anonymous_leaf_preserves_focus_while_other_bindings_flush() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let value = store.key::<SmolStr>("value");
    let _ = store.set_typed(value, "before".into());
    let source = || {
        parse_blueprint(
            r#"@fret(1)
extern value: String
export component Main() { text_input(value: ""); text_input &destination(value <=> value) }"#,
        )
        .unwrap()
    };
    let mut mount = mount_blueprint(&mut tree, &mut store, source(), "Main", None).unwrap();
    let [old, next]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    tree.set_focus(Some(old));
    let _ = store.set_typed(value, "after".into());
    patch_blueprint(&mut tree, &mut store, &mut mount, source()).unwrap();
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.focused(), Some(old));
    assert_eq!(tree.text_edit(next).unwrap().draft(), "after");
}

#[test]
fn anonymous_mounts_own_state_computed_and_tokens_and_flush_independently() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let label = store.key::<SmolStr>("host.label");
    let _ = store.set_typed(label, "before".into());
    let source = |default, factor, themed| {
        parse_blueprint(&format!(
            r#"@fret(1)
extern readonly label: String = "host.label"
tokens Palette {{ tone: Int = 1 }}
theme plus for Palette {{ tone = 5 }}
export component Main() {{
    state count: Int = {default}
    computed total: Int = count * {factor}
    button &bump @theme(apply: {themed}) {{
        on click => set count = 10
        text(f"{{total + $Palette.tone}} {{label}}")
    }}
}}
"#
        ))
        .unwrap()
    };
    let [mut left, mut right, mut peer] = [(2, 2, "plus"), (3, 4, "Palette"), (2, 2, "Palette")]
        .map(|(default, factor, theme)| {
            mount_blueprint(
                &mut tree,
                &mut store,
                source(default, factor, theme),
                "Main",
                None,
            )
            .unwrap()
        });
    let [a, b, c] =
        [&left, &right, &peer].map(|mount| tree.children(mount.named_node("bump").unwrap())[0]);
    assert_eq!(tree.text_content(a).unwrap().as_str(), "9 before");
    assert_eq!(tree.text_content(b).unwrap().as_str(), "13 before");
    assert_eq!(tree.text_content(c).unwrap().as_str(), "5 before");
    assert!(tree.trigger(
        left.named_node("bump").unwrap(),
        &fret_core::EventKind::Click,
        ChangeSource::Programmatic
    ));
    let _ = store.set_typed(label, "after".into());
    assert!(
        store
            .publish_frame(&mut tree, [&mut left])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(tree.text_content(a).unwrap().as_str(), "25 after");
    assert_eq!(tree.text_content(b).unwrap().as_str(), "13 before");
    right.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.text_content(b).unwrap().as_str(), "13 after");
    peer.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.text_content(c).unwrap().as_str(), "5 after");
    let namespace = left.namespace().clone();
    left.unmount(&mut tree, &mut store);
    assert!(tree.kind(a).is_none());
    assert_eq!(
        right.flush(&mut tree, &mut store).unwrap(),
        FlushStats::default()
    );
    let fresh = mount_blueprint(
        &mut tree,
        &mut store,
        source(7, 4, "Palette"),
        "Main",
        Some(namespace),
    )
    .unwrap();
    assert_eq!(
        tree.text_content(tree.children(fresh.named_node("bump").unwrap())[0])
            .unwrap()
            .as_str(),
        "29 after"
    );
    peer.unmount(&mut tree, &mut store);
}

#[test]
fn extern_contracts_are_global_and_live_until_the_last_mount_releases_them() {
    use fret_core::UiAction;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let wrong = store.key::<bool>("score");
    let score = store.key::<i32>("score");
    let _ = store.set_typed(score, 7);
    let source = || {
        parse_blueprint(
            r#"
        @fret(1)

        extern readonly score: Int = "score"
        export component Main() { text(f"{score}") }
    "#,
        )
        .unwrap()
    };
    let [mut a, mut b] = std::array::from_fn::<_, 2, _>(|_| {
        mount_blueprint(&mut tree, &mut store, source(), "Main", None).unwrap()
    });
    let conflicting = parse_blueprint(
        r#"@fret(1)
extern score: Int = "score"; export component Main() { frame }"#,
    )
    .unwrap();
    assert!(mount_blueprint(&mut tree, &mut store, conflicting, "Main", None).is_err());
    assert!(
        parse_blueprint(
            r#"@fret(1)
extern readonly score: Int
export component Main() { text_input(value <=> score) }"#
        )
        .is_err()
    );
    let action = UiAction::SetPath {
        source: a.root(),
        surface: tree.surface_origin(a.root()),
        seat: fret_core::SeatId::PRIMARY,
        tx: fret_core::TransactionId(1),
        channel: None,
        path: score.id(),
        mode: EditMode::Absolute(UiValue::I64(32)),
        reason: fret_core::ChangeReason::Programmatic,
        phase: EditPhase::Commit,
        source_kind: ChangeSource::Programmatic,
    };
    tree.emit_action(action);
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    a.unmount(&mut tree, &mut store);
    assert!(store.try_key::<bool>("score").is_err());
    assert!(!store.set_typed(wrong, true));
    assert!(!store.set(score.id(), UiValue::Bool(false)));
    assert!(store.set_typed(score, 19));
    b.unmount(&mut tree, &mut store);
    assert!(store.try_key::<bool>("score").is_ok());
    assert!(store.set_typed(wrong, true));
}

#[test]
fn dropping_a_mount_releases_its_contracts_and_discards_queued_bindings() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let namespace = MountId("dropped".into());
    let score = store.key::<i64>("score");
    let visible = store.key::<bool>("visible");
    let label = store.key::<SmolStr>("label");
    let _ = store.set_typed(score, 7);
    let _ = store.set_typed(visible, true);
    let _ = store.set_typed(label, "before".into());
    let document = |initial| {
        parse_blueprint(&format!(
            r#"@fret(1)
extern readonly score: Int
extern readonly visible: Bool
extern label: String
tokens Palette {{ tone: Int = 1 }}
theme alternate for Palette {{ tone = 5 }}
export component Main() {{
    state count: Int = {initial}
    out total: Int = count * 2
    text_input &editor(value <=> label)
    text &base(f"{{$Palette.tone}}")
    if visible {{ text(f"{{$Palette.tone}}") @theme(apply: alternate) }}
}}
"#
        ))
        .unwrap()
    };
    let mount = mount_blueprint(
        &mut tree,
        &mut store,
        document(2),
        "Main",
        Some(namespace.clone()),
    )
    .unwrap();
    let stale = tree.children(mount.root())[0];
    assert_eq!(mount.output("total"), Some(&UiValue::I64(4)));
    let children = tree.children(mount.root());
    assert_eq!(tree.text_content(children[1]).unwrap().as_str(), "1");
    assert_eq!(tree.text_content(children[2]).unwrap().as_str(), "5");
    let mut peer = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(
            r#"@fret(1)
extern label: String
export component Main() { text(label) }"#,
        )
        .unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let live = tree.children(peer.root())[0];
    let action = fret_core::UiAction::SetPath {
        source: live,
        surface: tree.surface_origin(peer.root()),
        seat: fret_core::SeatId::PRIMARY,
        tx: fret_core::TransactionId(1),
        channel: None,
        path: score.id(),
        mode: EditMode::Absolute(UiValue::I64(8)),
        reason: fret_core::ChangeReason::Programmatic,
        phase: EditPhase::Commit,
        source_kind: ChangeSource::Programmatic,
    };
    tree.emit_action(action.clone());
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert!(store.set_typed(label, "after".into()));
    drop(mount);

    tree.emit_action(action.clone());
    assert_eq!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .next(),
        Some(action)
    );
    assert!(store.try_key::<bool>("score").is_ok());
    assert_eq!(store.get_typed(score), Some(7));
    peer.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(stale), Some(&NodeKind::Text("before".into())));
    assert_eq!(tree.text_content(live).unwrap().as_str(), "after");

    let fresh =
        mount_blueprint(&mut tree, &mut store, document(9), "Main", Some(namespace)).unwrap();
    assert_eq!(fresh.output("total"), Some(&UiValue::I64(18)));
    let fresh_editor = tree.children(fresh.root())[0];
    assert_eq!(tree.text_content(fresh_editor).unwrap().as_str(), "after");
}

#[test]
fn remove_tree_retires_mounts_and_preserves_other_trees() {
    let mut tree = UiTree::new();
    let mut other = UiTree::new();
    let mut store = DataStore::new();
    let namespace = MountId("retired".into());
    let score = store.key::<i64>("score");
    let _ = store.set_typed(score, 7);
    let document = || {
        parse_blueprint(
            r#"@fret(1)
extern readonly score: Int
export component Main() { state count: Int = 2; out initial: Int = count; text(f"{score + count}") }
"#,
        )
        .unwrap()
    };
    let mut retired = document()
        .compile(&[])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                namespace: Some(namespace.clone()),
                ..TRACK_CHANGES
            },
        )
        .unwrap();
    let mut live = mount_blueprint(&mut other, &mut store, document(), "Main", None).unwrap();
    assert_eq!(retired.output("initial"), Some(&UiValue::I64(2)));
    let stale = tree.children(retired.root())[0];
    let kept = other.children(live.root())[0];
    assert!(store.set_typed(score, 9));
    store.remove_tree(tree.id());

    assert_eq!(retired.active_prop(&store, stale, "value"), None);
    assert_eq!(retired.take_delta(&mut store), MountDelta::default());
    assert!(!retired.set_transition_value(
        &mut tree,
        &mut store,
        stale,
        "value",
        Some(UiValue::I64(10))
    ));
    assert!(retired.flush(&mut tree, &mut store).is_err());
    assert!(patch_blueprint(&mut tree, &mut store, &mut retired, document()).is_err());
    assert_eq!(store.flush(&mut tree), FlushStats::default());
    assert_eq!(tree.text_content(stale).unwrap().as_str(), "9");
    live.flush(&mut other, &mut store).unwrap();
    assert_eq!(other.text_content(kept).unwrap().as_str(), "11");
    assert!(store.try_key::<bool>("score").is_err());

    store.remove_tree(other.id());
    assert!(store.is_host_source(score.id()));
    assert!(store.try_key::<bool>("score").is_ok());
    let fresh =
        mount_blueprint(&mut other, &mut store, document(), "Main", Some(namespace)).unwrap();
    assert_eq!(fresh.output("initial"), Some(&UiValue::I64(2)));
}

#[test]
fn removing_the_last_binding_keeps_the_mount_and_its_structural_watches() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let visible = store.key::<bool>("visible");
    let label = store.key::<SmolStr>("label");
    let _ = store.set_typed(visible, true);
    let _ = store.set_typed(label, "present".into());
    let document = parse_blueprint(
        r#"@fret(1)
extern label: String
extern readonly visible: Bool
export component Main() { if visible { text(label) } }
"#,
    )
    .unwrap();
    let mut mount = mount_blueprint(&mut tree, &mut store, document, "Main", None).unwrap();
    assert_eq!(tree.children(mount.root()).len(), 1);
    assert!(store.set_typed(visible, false));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.children(mount.root()).iter().all(
        |&node| tree.style(node).unwrap().display_mode == fret_core::layout::DisplayMode::None
    ));
    assert!(store.try_key::<bool>("label").is_err());

    assert!(store.set_typed(visible, true));
    mount.flush(&mut tree, &mut store).unwrap();
    let node = tree.children(mount.root())[0];
    assert_eq!(tree.text_content(node).unwrap().as_str(), "present");
    assert!(tree.remove_subtree(node));
    store.flush(&mut tree);
    assert!(store.try_key::<bool>("label").is_err());
    assert!(store.set_typed(visible, false));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(store.set_typed(visible, true));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(mount.root()).len(), 1);
}

#[test]
fn a_mount_rejects_another_store_and_preserves_host_and_secret_origins() {
    use fret_data::PathPrivacy;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut wrong = DataStore::new();
    let scope = MountId("slot".into());
    let secret = store.path("slot.protected_value");
    let _ = store.set(secret, UiValue::I64(42));
    let _ = store.set_privacy(secret, PathPrivacy::Secret);
    assert_eq!(
        store.path_with_origin("slot.protected_value", PathOrigin::Local),
        secret
    );
    assert_eq!(store.origin(secret), Some(PathOrigin::Host));
    for declaration in [
        "state protected_value: Int = 10",
        "computed protected_value: Int = 1 + 2",
    ] {
        let blueprint = parse_blueprint(&format!(
            "@fret(1)\n{declaration}\nexport component Main() {{ frame }}"
        ))
        .unwrap();
        let mut mounted = mount_blueprint(
            &mut tree,
            &mut store,
            blueprint,
            "Main",
            Some(scope.clone()),
        )
        .unwrap();
        mounted.unmount(&mut tree, &mut store);
        assert_eq!(store.get(secret), Some(&UiValue::I64(42)));
        assert_eq!(store.privacy(secret), Some(PathPrivacy::Secret));
    }
    let source = || {
        parse_blueprint(
            r#"@fret(1)
computed derived: Int = 2 + 3; export component Main() { frame }"#,
        )
        .unwrap()
    };
    let mut mount = source()
        .compile(&[])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                namespace: Some(scope),
                ..TRACK_CHANGES
            },
        )
        .unwrap();
    assert!(mount.flush(&mut tree, &mut wrong).is_err());
    assert!(mount.set_themes(&mut tree, &mut wrong, []).is_err());
    assert!(patch_blueprint(&mut tree, &mut wrong, &mut mount, source()).is_err());
    assert_eq!(mount.unmount(&mut tree, &mut wrong), MountDelta::default());
    assert!(tree.kind(mount.root()).is_some());
    mount.unmount(&mut tree, &mut store);
    assert!(tree.is_empty());
    assert_eq!(store.get(secret), Some(&UiValue::I64(42)));
}

#[test]
fn local_if_toggles_and_computed_lifetimes_allocate_independently_of_other_paths() {
    let measure = |unrelated: usize| {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let visible = store.key::<bool>("visible");
        let _ = store.set_typed(visible, true);
        for i in 0..unrelated {
            let path = store.path(&format!("unrelated.longer-than-inline.path.{i}"));
            let _ = store.set(path, UiValue::I64(i as i64));
        }
        let document = || {
            parse_blueprint(
                r#"@fret(1)
extern readonly visible: Bool
computed enabled: Bool = visible
export component Main() { if enabled { frame &target } }
"#,
            )
            .unwrap()
        };
        let mount_bytes = allocation_counter::measure(|| {
            let mut mount =
                mount_blueprint(&mut tree, &mut store, document(), "Main", None).unwrap();
            assert_eq!(tree.children(mount.root()).len(), 1);
            mount.unmount(&mut tree, &mut store);
        })
        .bytes_total;
        let mut mount = mount_blueprint(&mut tree, &mut store, document(), "Main", None).unwrap();
        assert_eq!(tree.children(mount.root()).len(), 1);
        let toggle_bytes = allocation_counter::measure(|| {
            assert!(store.set_typed(visible, false));
            mount.flush(&mut tree, &mut store).unwrap();
        })
        .bytes_total;
        let target = mount.named_node("target").unwrap();
        assert_eq!(
            tree.style(target).unwrap().display_mode,
            fret_core::layout::DisplayMode::None
        );
        (toggle_bytes, mount_bytes)
    };
    let (toggle, mount) = measure(0);
    let (large_toggle, large_mount) = measure(20_000);
    eprintln!(
        "if toggle: {toggle} -> {large_toggle} bytes; computed mount/unmount: {mount} -> {large_mount} bytes"
    );
    assert!(
        large_toggle <= 2 * toggle,
        "if toggle: {toggle} -> {large_toggle}"
    );
    assert!(
        large_mount <= 2 * mount,
        "computed mount/unmount: {mount} -> {large_mount}"
    );
}

#[test]
fn authored_hud_can_pass_through_and_style_a_composite_press() {
    use fret_core::input::{PointerButton, PointerId, PointerPhase};
    use fret_core::layout::{LayoutPass, ViewportMetrics};
    use fret_render::{Color, Rect};
    let doc = |stop| {
        parse_blueprint(&format!(
            r##"@fret(1)
action wheel() = "hud.wheel"
action activate() = "hud.activate"
skin Trigger {{ when .active {{ bg: #336699 }} }}
export component Main() {{
    col &hud(w: 100px, h: 60px, hit: .passthrough) {{
        on wheel => emit wheel()
        row &trigger(skin: Trigger, w: 45px, h: 20px, stop_propagation: {stop}) {{
            on click => emit activate()
            frame &icon(w: 15px, h: 20px)
            text &label("Run", w: 30px, h: 20px)
        }}
    }}
}}
"##
        ))
        .unwrap()
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(&mut tree, &mut store, doc(true), "Main", None).unwrap();
    let root = mount.root();
    let trigger = tree.children(tree.children(root)[0])[0];
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 60.0])));
    assert_eq!(tree.bounds(trigger), Some(Rect::new(0.0, 0.0, 45.0, 20.0)));
    let pointer = PointerId::Mouse;
    let down = PointerPhase::Down(PointerButton::Primary);
    let up = PointerPhase::Up(PointerButton::Primary);
    let wheel = PointerPhase::Wheel([0.0, 16.0], Default::default());
    assert!(
        !tree
            .dispatch(root, down.at(pointer, [70.0, 15.0]), Default::default())
            .consumed
    );
    assert!(
        !tree
            .dispatch(root, up.at(pointer, [70.0, 15.0]), Default::default())
            .consumed
    );
    assert!(
        !tree
            .dispatch(root, wheel.at(pointer, [9.0, 10.0]), Default::default())
            .consumed
    );
    let _ = tree.dispatch(root, down.at(pointer, [9.0, 10.0]), Default::default());
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.style(trigger).unwrap().background,
        Color::from_srgb8(51, 102, 153, 255)
    );
    let _ = tree.dispatch(root, up.at(pointer, [24.0, 10.0]), Default::default());
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(trigger).unwrap().background, Color::TRANSPARENT);
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.as_slice(), [fret_core::UiAction::Trigger { source, action, .. }]
            if *source == trigger && store.action_interner().resolve(*action) == Some("hud.activate"))
    );
    patch_blueprint(&mut tree, &mut store, &mut mount, doc(false)).unwrap();
    assert!(
        tree.dispatch(root, wheel.at(pointer, [9.0, 10.0]), Default::default())
            .consumed
    );
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let hud = tree.children(root)[0];
    assert!(
        matches!(actions.as_slice(), [fret_core::UiAction::Trigger { source, action, .. }]
            if *source == hud && store.action_interner().resolve(*action) == Some("hud.wheel"))
    );
}
