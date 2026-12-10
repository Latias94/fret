use fret_compiler::Severity;
use fret_core::{
    ChangeSource, CommitPolicy, ContextLookup, EventKind, SeatId, UiAction, UiTree,
    layout::DisplayMode,
};
use fret_data::{
    DataStore, UiValue,
    omega::{OmegaBundle, OmegaLoadError, OmegaMountOptions},
};

fn bundle(source: &str) -> OmegaBundle {
    OmegaBundle::compile_single_module(source).unwrap_or_else(|error| panic!("{error:#?}"))
}

fn assert_error(source: &str, code: &str) {
    let Err(OmegaLoadError::Compile(diagnostics)) = OmegaBundle::compile_single_module(source)
    else {
        panic!("expected a source diagnostic for {source}");
    };
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error
                && diagnostic.code == code
                && diagnostic.span.is_some()),
        "{code}: {diagnostics:#?}"
    );
}

fn visible_children(tree: &UiTree, parent: fret_core::NodeId) -> Vec<fret_core::NodeId> {
    tree.children(parent)
        .iter()
        .copied()
        .filter(|&node| tree.style(node).unwrap().display_mode != DisplayMode::None)
        .collect()
}

fn text(tree: &UiTree, node: fret_core::NodeId) -> &str {
    tree.text_content(node).unwrap().as_str()
}

#[test]
fn root_override_survives_a_wrapper_default_for_the_same_property() {
    let bundle = bundle(
        r#"@fret(1)
component Leaf(...root: Props<Paint>) { row(...root) }
component Wrapper(default_opacity: Ratio = 0.25, ...root: Props<Paint>) {
    Leaf(opacity: default_opacity, ...root)
}
export component Main() {
    Wrapper &plain(default_opacity: 0.125)
    Wrapper &face(default_opacity: 0.125, opacity: 0.75)
}
"#,
    );
    let mut tree = UiTree::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut DataStore::new(), Default::default())
        .unwrap();
    assert_eq!(
        tree.style(mount.named_node("plain").unwrap())
            .unwrap()
            .opacity,
        0.125
    );
    assert_eq!(
        tree.style(mount.named_node("face").unwrap())
            .unwrap()
            .opacity,
        0.75
    );
}

#[test]
fn root_grants_reject_missing_and_duplicate_receivers_and_duplicate_bindings() {
    for (body, code) in [
        ("row(...root); row(...root)", "E411"),
        ("if flag { row(...root) } else { row }", "E411"),
        (
            "if flag { row(...root); row(...root) } else { row(...root) }",
            "E411",
        ),
        (
            "match flag { true => { row(...root) }; false => { row } }",
            "E411",
        ),
        ("row", "E_UNUSED_ROOT_SPREAD"),
        ("row(...root, ...root)", "E411"),
    ] {
        assert_error(
            &format!(
                "@fret(1)\nextern readonly flag: Bool\nexport component Main(...root: Props<Paint>) {{\n{body}\n}}"
            ),
            code,
        );
    }
    assert_error(
        r#"@fret(1)
component Leaf(...root: Props<Paint>) { row(...root) }
export component Main() { Leaf(opacity: 0.25, opacity: 0.75) }
"#,
        "E_DUPLICATE_PROP",
    );
}

#[test]
fn slot_projection_distinguishes_conditional_fill_empty_fill_and_fallback() {
    let source = r#"@fret(1)
extern readonly shown: Bool
component Receiver() {
    col {
        slot body { text("fallback") }
        slot other
    }
}
export component Main() {
    Receiver &receiver() { fill body { if shown { text("visible") } } }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let shown = store.path("shown");
    assert!(store.set(shown, false.into()));
    let options = OmegaMountOptions {
        extern_paths: &[shown],
        ..Default::default()
    };
    let mut mount = bundle(source)
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let receiver = mount.named_node("receiver").unwrap();
    assert!(visible_children(&tree, receiver).is_empty());
    assert!(store.set(shown, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let [visible]: [_; 1] = visible_children(&tree, receiver).try_into().unwrap();
    assert_eq!(text(&tree, visible), "visible");
    let empty = bundle(&source.replace(
        "fill body { if shown { text(\"visible\") } }",
        "fill body {}",
    ));
    mount
        .reload(&empty, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.named_node("receiver"), Some(receiver));
    assert!(visible_children(&tree, receiver).is_empty());
    let fallback = bundle(&source.replace(" { fill body { if shown { text(\"visible\") } } }", ""));
    mount
        .reload(&fallback, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.named_node("receiver"), Some(receiver));
    let [label]: [_; 1] = visible_children(&tree, receiver).try_into().unwrap();
    assert_eq!(text(&tree, label), "fallback");
}

#[test]
fn component_output_cannot_control_its_own_projection() {
    let source = r#"@fret(1)
component Receiver(active: Bool) {
    out projected: Bool = active
    col { if active { slot body } }
}
export component Main() {
    computed visible: Bool = &receiver.projected
    Receiver &receiver(active: visible) { fill body { text("Body") } }
}
"#;
    bundle(&source.replace("active: visible", "active: true"));
    assert_error(source, "E216");
}

#[test]
fn fragment_slots_project_zero_or_many_roots_from_component_branches() {
    let bundle = bundle(
        r#"@fret(1)
extern readonly shown: Bool
component Projected() { if shown { text("one"); text("two") } }
component Receiver() { col { slot body } }
export component Main() { Receiver &receiver() { fill body { Projected() } } }
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let shown = store.path("shown");
    assert!(store.set(shown, false.into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[shown],
                ..Default::default()
            },
        )
        .unwrap();
    let receiver = mount.named_node("receiver").unwrap();
    assert!(visible_children(&tree, receiver).is_empty());
    assert!(store.set(shown, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let visible = visible_children(&tree, receiver);
    assert_eq!(
        visible
            .iter()
            .map(|&id| text(&tree, id))
            .collect::<Vec<_>>(),
        ["one", "two"]
    );
    assert!(store.set(shown, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(visible_children(&tree, receiver).is_empty());
}

#[test]
fn duplicate_event_handlers_fail_before_mount() {
    let source = r#"@fret(1)
export component Main() {
    state count: Int = 0
    button { on click => set count = 1; on click => set count = 2 }
}
"#;
    bundle(&source.replace("; on click => set count = 2", ""));
    assert_error(source, "E207");
}

#[test]
fn anchored_slot_requires_one_root_and_keeps_the_callers_handler() {
    let source = r#"@fret(1)
action activate()
component Receiver() {
    row { slot trigger(anchor: true, part: trigger, handle: &anchor) }
}
export component Main() {
    Receiver &owner() { fill trigger { button &face { on click => emit activate() } } }
}
"#;
    let bundle = bundle(source);
    for fill in ["", "row; row", "if false { row }"] {
        assert_error(
            &source.replace("button &face { on click => emit activate() }", fill),
            "E410",
        );
    }
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                actions: &["activate"],
                ..Default::default()
            },
        )
        .unwrap();
    let owner = mount.named_node("owner").unwrap();
    let [face]: [_; 1] = tree.children(owner).try_into().unwrap();
    assert_eq!(mount.part(face), Some("trigger"));
    assert!(!tree.trigger(owner, &EventKind::Click, ChangeSource::Programmatic));
    assert!(tree.trigger(face, &EventKind::Click, ChangeSource::Programmatic));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, .. }] if store.action_interner().resolve(*action) == Some("activate"))
    );
}

#[test]
fn relay_keeps_supply_scope_and_retained_handle_identity() {
    let source = |supply: &str| {
        format!(
            r#"@fret(1)
component Leaf() {{ col {{ slot body(message: "exported") {{ text("fallback") }} }} }}
component Wrapper() {{
    Leaf() {{ fill body(message: supplied, relay: true) {{ slot body(message: supplied) {{ text("fallback") }} }} }}
}}
export component Main() {{
    state lexical: String = "caller"
    Wrapper &owner() {supply}
}}
"#
        )
    };
    let supplied = r#"{ fill body(message: renamed) { text &content(f"{lexical} {renamed}") } }"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = bundle(&source(supplied))
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    let owner = mount.named_node("owner").unwrap();
    let [content]: [_; 1] = tree.children(owner).try_into().unwrap();
    assert_eq!(text(&tree, content), "caller exported");
    for (supply, expected) in [
        (supplied, Some("caller exported")),
        ("{ fill body(message: _) {} }", None),
        ("", Some("fallback")),
    ] {
        mount
            .reload(
                &bundle(&source(supply)),
                "Main",
                &mut tree,
                &mut store,
                Default::default(),
            )
            .unwrap();
        assert_eq!(mount.named_node("owner"), Some(owner));
        let children = visible_children(&tree, owner);
        match expected {
            Some(expected) => {
                let [child]: [_; 1] = children.try_into().unwrap();
                assert_eq!(text(&tree, child), expected);
                if supply == supplied {
                    assert_eq!(child, content);
                }
            }
            None => assert!(children.is_empty()),
        }
    }
}

#[test]
fn root_grants_check_narrowed_terminal_properties_across_wrappers() {
    let source = r#"@fret(1)
extern readonly alpha: Ratio
component Leaf(...root: Props<Paint>) { row(...root) }
component Wrapper(...root: Props<Paint>) { Leaf(...root) }
export component Main() { Wrapper(opacity: alpha) }
"#;
    bundle(source);
    assert_error(
        &source.replace("Wrapper(opacity: alpha)", "Wrapper(w: 50px)"),
        "E412",
    );
    assert_error(
        &source
            .replace(
                "Wrapper(...root: Props<Paint>)",
                "Wrapper(...root: Props<Layout, Paint>)",
            )
            .replace("Wrapper(opacity: alpha)", "Wrapper(w: 50px)"),
        "E412",
    );
}

#[test]
fn component_call_context_reconciles_null_mask_and_missing_on_the_same_owner() {
    let source = |context| {
        format!(
            r#"@fret(1)
state value: String? = null
component Last() {{ col {{ button {{ text("Child") }} }} }}
component Wrapper() {{ Last() }}
export component Main() {{ Wrapper &owner() {{ {context} }} }}
"#
        )
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let initial = source("command_context { entity: value }");
    let mut mount = bundle(&initial)
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    let owner = mount.named_node("owner").unwrap();
    let [child]: [_; 1] = tree.children(owner).try_into().unwrap();
    for (authored, expected) in [
        (
            "command_context { entity: value }",
            ContextLookup::Found(&UiValue::Null),
        ),
        ("command_context { mask entity }", ContextLookup::Masked),
        ("", ContextLookup::Missing),
    ] {
        mount
            .reload(
                &bundle(&source(authored)),
                "Main",
                &mut tree,
                &mut store,
                Default::default(),
            )
            .unwrap();
        assert_eq!(mount.named_node("owner"), Some(owner));
        assert_eq!(tree.children(owner), &[child]);
        let context = tree
            .capture_command_context(mount.root(), SeatId::PRIMARY, Some(child))
            .unwrap();
        assert_eq!(context.slot("entity"), expected);
    }
    for body in ["", "row; row"] {
        let invalid = initial.replace("col { button { text(\"Child\") } }", body);
        assert_error(&invalid, "E412");
    }
}

#[test]
fn inout_parameters_forward_the_lexical_write_route_and_commit_policy() {
    let bundle = bundle(
        r#"@fret(1)
extern target: String
component Leaf(inout! value: String) { text_input(value <=> value) }
component Middle(inout! value: String) { Leaf(value <=> value) }
component Wrapper(inout! value: String) {
    state target: String = "shadow"
    Middle(value <=> value)
}
export component Main() { Wrapper &editor(value <=> target using .enter) }
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let target = store.path("target");
    assert!(store.set(target, "caller".into()));
    let mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[target],
                ..Default::default()
            },
        )
        .unwrap();
    let editor = mount.named_node("editor").unwrap();
    let route = mount.node_write_binding(editor, "value").unwrap();
    assert_eq!(route.commit, CommitPolicy::Enter);
    assert_eq!(route.path, target);
    assert_eq!(text(&tree, editor), "caller");
}

#[test]
fn required_inout_needs_a_route_after_supply_resolution() {
    let prelude = r#"@fret(1)
extern target: Number?
component Receiver(inout! value: Number?) { slider(value <=> value) }
"#;
    for (invalid, code) in [
        (
            prelude.replace("value: Number?", "value: Number? = null")
                + "export component Main() { Receiver() }",
            "E414",
        ),
        (
            prelude.to_owned() + "export component Main() { Receiver(value: null) }",
            "E407",
        ),
        (
            prelude.to_owned()
                + "component Wrapper(inout input: Number? = null) { Receiver(value <=>? input) }\nexport component Main() { Wrapper() }",
            "E407",
        ),
        (
            prelude.to_owned()
                + "component Wrapper(inout input: Number? = null) { Receiver(value <=>? input ?? null) }\nexport component Main() { Wrapper() }",
            "E407",
        ),
    ] {
        assert_error(&invalid, code);
    }
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let target = store.path("target");
    assert!(store.set(target, UiValue::F64(1.0)));
    assert!(store.set(target, UiValue::Null));
    let mount = bundle(
        &(prelude.to_owned() + "export component Main() { Receiver &editor(value <=> target) }"),
    )
    .mount(
        "Main",
        &mut tree,
        &mut store,
        OmegaMountOptions {
            extern_paths: &[target],
            ..Default::default()
        },
    )
    .unwrap();
    let editor = mount.named_node("editor").unwrap();
    assert_eq!(
        mount.node_write_binding(editor, "value").unwrap().path,
        target
    );
    assert_eq!(store.get(target), Some(&UiValue::Null));
}
