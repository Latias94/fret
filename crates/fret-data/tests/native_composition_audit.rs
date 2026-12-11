use fret_compiler::Severity;
use fret_core::{
    ChangeSource, CommitPolicy, ContextLookup, EventKind, SeatId, UiAction, UiTree,
    layout::DisplayMode,
};
use fret_data::{
    DataStore, UiValue,
    runtime::{BundleError, BundleMountOptions, FretBundle},
};

fn bundle(source: &str) -> FretBundle {
    FretBundle::compile_single_module(source).unwrap_or_else(|error| panic!("{error:#?}"))
}

fn assert_error(source: &str, code: &str) {
    let Err(BundleError::Compile(diagnostics)) = FretBundle::compile_single_module(source) else {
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

#[test]
fn forward_output_selects_the_initial_branch_and_tracks_later_changes() {
    let bundle = bundle(
        r#"@fret(1)
extern readonly allowed: Bool
component Provider(input: Bool) {
    out ready: Bool = input
    row
}
export component Main() {
    col {
        if &provider.ready { text &badge("Ready") } else { text &waiting("Waiting") }
        Provider &provider(input: allowed)
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let allowed = store.path("allowed");
    assert!(store.set(allowed, true.into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[allowed],
                ..Default::default()
            },
        )
        .unwrap();
    let provider = mount.named_node("provider").unwrap();
    assert!(mount.named_node("badge").is_some());
    assert!(mount.named_node("waiting").is_none());
    assert!(store.set(allowed, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(mount.named_node("badge").is_none());
    assert!(mount.named_node("waiting").is_some());
    assert_eq!(mount.named_node("provider"), Some(provider));
}

#[test]
fn stable_if_and_match_choices_do_not_allocate_a_structural_candidate() {
    let bundle = bundle(
        r#"@fret(1)
extern readonly count: Int
computed positive: Bool = count > 0
component Provider(input: Int) {
    out ready: Bool = input > 0
    row
}
export component Main() {
    col {
        Provider &provider(input: count)
        if &provider.ready { text &yes("Yes") }
        match positive { true => { text &positive("Positive") }; _ => { text &other("Other") } }
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let count = store.path("count");
    assert!(store.set(count, 1_i64.into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[count],
                ..Default::default()
            },
        )
        .unwrap();
    let yes = mount.named_node("yes").unwrap();
    let positive = mount.named_node("positive").unwrap();
    mount.flush(&mut tree, &mut store).unwrap();
    for value in [2, 3] {
        assert!(store.set(count, UiValue::I64(value)));
        let allocations =
            allocation_counter::measure(|| mount.flush(&mut tree, &mut store).unwrap());
        assert_eq!(allocations.bytes_total, 0, "{allocations:?}");
        assert_eq!(mount.named_node("yes"), Some(yes));
        assert_eq!(mount.named_node("positive"), Some(positive));
    }
    assert!(store.set(count, 0_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(mount.named_node("yes").is_none());
    assert!(mount.named_node("positive").is_none());
    assert!(mount.named_node("other").is_some());
}

#[test]
fn structural_rtl_and_a_faulting_match_use_the_actual_inputs() {
    let bundle = bundle(
        r#"@fret(1)
extern readonly items: List<Int>
export component Main() {
    col {
        if $view.is_rtl { text &rtl("Right to left") } else { text &ltr("Left to right") }
        match items[0] { 7 => { text &seven("Seven") }; _ => { text &fallback("Other") } }
    }
}
"#,
    );
    let mut tree = UiTree::new();
    tree.set_root_language(fret_core::Direction::Rtl, None);
    let mut store = DataStore::new();
    let items = store.path("items");
    assert!(store.set(items, UiValue::from(vec![UiValue::I64(7)])));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[items],
                ..Default::default()
            },
        )
        .unwrap();
    assert!(mount.named_node("rtl").is_some());
    assert!(mount.named_node("seven").is_some());
    assert!(store.set(items, UiValue::List(Default::default())));
    tree.set_root_language(fret_core::Direction::Ltr, None);
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(mount.named_node("ltr").is_some());
    assert!(mount.named_node("rtl").is_none());
    assert!(mount.named_node("seven").is_none());
    assert!(mount.named_node("fallback").is_none());
    assert!(store.set(items, UiValue::from(vec![UiValue::I64(8)])));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(mount.named_node("fallback").is_some());
}

#[test]
fn caller_overrides_reach_each_keyed_export_through_forwarding() {
    let bundle = bundle(
        r#"@fret(1)
component Items() {
    col {
        for name in ["first", "second"] key name {
            row(key: name) as export part item: Skin<Paint>
        }
    }
}
component Forwarded() { Items() { export part surface = item } }
export component Main() {
    Forwarded() { override part surface { opacity: 0.25 } }
}
"#,
    );
    let mut tree = UiTree::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut DataStore::new(), Default::default())
        .unwrap();
    for key in ["first", "second"] {
        let row = tree.find_by_key(mount.root(), key).unwrap();
        assert_eq!(tree.style(row).unwrap().opacity, 0.25);
    }
}

#[test]
fn forwarded_controller_root_is_a_part_only_when_selected_by_its_owner() {
    use fret_data::{patch::TagSpec, schema::PartSpec};

    const PARTS: &[PartSpec] = &[
        PartSpec::required("trigger").with_max_count(1),
        PartSpec::required("entry").with_max_count(1),
    ];
    let tags = [
        TagSpec::new("audit_control", &[]).with_parts(PARTS),
        TagSpec::new("audit_button", &[]).with_parts(&[]),
    ];
    let bundle = bundle(
        r#"@fret(1)
component Press(id: String) wraps headless::AuditButton {
    row(key: id) as export part trigger: Skin<Paint>
}
component Confirmation() {
    row { Press(id: "confirm") as export part trigger = trigger }
}
export component Main() {
    audit_control {
        row &trigger as part trigger
        Confirmation() { override part trigger { opacity: 0.25 } }
        Press &entry(id: "entry") as export part entry = trigger
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut DataStore::new(),
            BundleMountOptions {
                tags: &tags,
                ..Default::default()
            },
        )
        .unwrap();
    let confirm = tree.find_by_key(mount.root(), "confirm").unwrap();
    assert_eq!(mount.live_tag(confirm), Some("audit_button"));
    assert_eq!(tree.style(confirm).unwrap().opacity, 0.25);
    assert_eq!(mount.live_part(confirm), None);
    assert_eq!(
        mount.live_part(mount.named_node("trigger").unwrap()),
        Some("trigger")
    );
    assert_eq!(
        mount.live_part(mount.named_node("entry").unwrap()),
        Some("entry")
    );
}

#[test]
fn component_call_projects_lexical_seat_and_decorator_owner() {
    let bundle = bundle(
        r#"@fret(1)
component Primary() { button { text("Save") } }
component Decorator() { audit_decorator }
component Scope() { col { slot } }
export component Main() {
    Scope @input_seat(.player) {
        Primary &save
        Decorator &hint @attach_to(&save, route: .context)
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let tags = [fret_data::patch::TagSpec::new("audit_decorator", &[])
        .with_root_part(fret_data::schema::PartRole::Decorator, &["context"])];
    let mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut DataStore::new(),
            BundleMountOptions {
                input_roles: &[("player".into(), SeatId::PRIMARY)],
                tags: &tags,
                ..Default::default()
            },
        )
        .unwrap();
    let primary = mount.named_node("save").unwrap();
    let decorator = mount.named_node("hint").unwrap();
    assert_eq!(mount.input_role(primary), Some("player"));
    assert_eq!(mount.input_role(decorator), Some("player"));
    assert_eq!(
        mount.decorator_attachments(),
        &[fret_data::patch::DecoratorAttachment {
            decorator,
            primary,
            route: Some("context".into()),
        }],
    );
}

#[test]
fn attached_trigger_counts_once_in_the_decorator_anatomy() {
    use fret_data::schema::{ControlAttachErrorKind, PartPlacement, PartRole, PartSpec};
    use fret_data::{parse_blueprint, patch::TagSpec, runtime::BundleError};

    const SOURCE: &str = r#"@fret(1)
component Decorator() {
    audit_decorator { text("Hint") as export part content }
}
export component Main() {
    button &save
    Decorator &hint @attach_to(&save, route: .context)
}
"#;
    const PARTS: &[PartSpec] = &[
        PartSpec::required("trigger")
            .with_max_count(1)
            .with_placement(PartPlacement::DirectChild)
            .with_role(PartRole::Decorator)
            .with_routes(&["context"]),
        PartSpec::required("content"),
    ];
    let tags = [TagSpec::new("audit_decorator", &[]).with_parts(PARTS)];
    parse_blueprint(SOURCE).unwrap().compile(&tags).unwrap();
    let options = BundleMountOptions {
        tags: &tags,
        ..Default::default()
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = bundle(SOURCE)
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let primary = mount.named_node("save").unwrap();
    let decorator = mount.named_node("hint").unwrap();
    let before = mount.decorator_attachments().to_vec();
    assert!(
        matches!(&before[..], [edge] if edge.primary == primary && edge.decorator == decorator)
    );
    for (invalid, expected) in [
        (
            SOURCE.replace(" @attach_to(&save, route: .context)", ""),
            ControlAttachErrorKind::Missing {
                minimum: 1,
                actual: 0,
            },
        ),
        (
            SOURCE.replace(
                "text(\"Hint\") as export part content",
                "text(\"Hint\") as export part content; box as export part trigger",
            ),
            ControlAttachErrorKind::Duplicate {
                maximum: 1,
                actual: 2,
            },
        ),
    ] {
        let error = mount
            .reload(&bundle(&invalid), "Main", &mut tree, &mut store, options)
            .unwrap_err();
        assert!(
            matches!(error, BundleError::ControlPart(part)
            if part.part == "trigger" && part.kind == expected),
            "{error:?}"
        );
        assert_eq!(mount.decorator_attachments(), before);
    }
}

fn text(tree: &UiTree, node: fret_core::NodeId) -> &str {
    tree.text_content(node).unwrap().as_str()
}

#[test]
fn registered_anatomy_checks_definite_source_and_active_bundle_parts() {
    use fret_data::schema::{ControlAttachErrorKind, PartPlacement, PartSpec};
    use fret_data::{parse_blueprint, patch::TagSpec, runtime::BundleError};

    const PARTS: &[PartSpec] = &[PartSpec::required("trigger")
        .with_max_count(1)
        .with_placement(PartPlacement::DirectChild)];
    let tags = [TagSpec::new("audit_control", &[]).with_parts(PARTS)];
    for (body, kind) in [
        (
            "",
            ControlAttachErrorKind::Missing {
                minimum: 1,
                actual: 0,
            },
        ),
        (
            "button as part trigger; button as part trigger",
            ControlAttachErrorKind::Duplicate {
                maximum: 1,
                actual: 2,
            },
        ),
        (
            "col { button as part trigger }",
            ControlAttachErrorKind::Misplaced(PartPlacement::DirectChild),
        ),
    ] {
        let source = format!("@fret(1)\nexport component Main() {{ audit_control {{ {body} }} }}");
        let error = parse_blueprint(&source)
            .unwrap()
            .compile(&tags)
            .unwrap_err();
        assert_eq!(error.control_attachment().unwrap().kind, kind);
    }

    let valid = bundle(
        r#"@fret(1)
export component Main() {
    audit_control &control { button &trigger as part trigger }
}
"#,
    );
    let invalid = bundle(
        r#"@fret(1)
export component Main() {
    audit_control &control { if false { button &trigger as part trigger } }
}
"#,
    );
    let options = BundleMountOptions {
        tags: &tags,
        ..Default::default()
    };
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let mut mount = valid.mount("Main", &mut tree, &mut store, options).unwrap();
    let trigger = mount.named_node("trigger").unwrap();
    let error = mount
        .reload(&invalid, "Main", &mut tree, &mut store, options)
        .unwrap_err();
    assert!(
        matches!(error, BundleError::ControlPart(part) if matches!(part.kind, ControlAttachErrorKind::Missing { .. }))
    );
    assert_eq!(mount.named_node("trigger"), Some(trigger));
    assert!(tree.kind(trigger).is_some());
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
    let options = BundleMountOptions {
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
            BundleMountOptions {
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
            BundleMountOptions {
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
            BundleMountOptions {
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
        BundleMountOptions {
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

#[test]
fn self_backed_inout_through_slot_fill_survives_structural_reload_without_flickering_null() {
    let source = r#"@fret(1)
extern locked: Bool

struct Item {
    id: RowKey
    disabled: Bool = false
}

component Field() {
    col {
        slot(invalid: false)
    }
}

component Inner(inout open: Bool? = null, items: List<Item>) {
    col(key: "ctrl", open <=>? open) {
        for item in items key item.id {
            row(disabled: item.disabled)
        }
    }
}

component Outer(inout open: Bool? = null, items: List<Item>) {
    Field() {
        fill(invalid) {
            Inner(open <=>? open, items: items)
        }
    }
}

export component Main() {
    Outer(items: [{ id: 1u64 }, { id: 2u64, disabled: locked }])
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let locked = store.path("locked");
    assert!(store.set(locked, false.into()));
    let mut mount = bundle(source)
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[locked],
                capture_properties: true,
                ..Default::default()
            },
        )
        .unwrap();
    let mut stack = vec![mount.root()];
    let mut ctrl = None;
    while let Some(id) = stack.pop() {
        if tree.key(id) == Some("ctrl") {
            ctrl = Some(id);
            break;
        }
        stack.extend_from_slice(tree.children(id));
    }
    let ctrl = ctrl.unwrap();
    let open_path = mount.node_write_binding(ctrl, "open").unwrap().path;
    assert!(store.set(open_path, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        mount.active_property(&store, ctrl, "open"),
        Some(&UiValue::Bool(true))
    );

    assert!(store.set(locked, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        mount.active_property(&store, ctrl, "open"),
        Some(&UiValue::Bool(true)),
        "self-backed inout value must not flicker to null on the structural reload frame"
    );
}

#[test]
fn unbacked_optional_inout_omits_primitive_binding_when_unprovided_and_forwards_when_supplied() {
    let source = r#"@fret(1)
extern shown: Bool

component Inner(inout open: Bool) {
    col(key: "ctrl", open <=>? open)
}

component Outer(inout open: Bool) {
    Inner(open <=>? open)
}

export component Uncontrolled() {
    Outer()
}

export component ReadOnly() {
    Outer(open: true)
}

export component Controlled() {
    Outer(open <=> shown)
}
"#;
    let compiled = bundle(source);
    let find_ctrl = |tree: &UiTree, root: fret_core::NodeId| {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if tree.key(id) == Some("ctrl") {
                return id;
            }
            stack.extend_from_slice(tree.children(id));
        }
        panic!("missing ctrl node");
    };

    // 1. Omitted: neither writeback nor active property should be bound.
    {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let shown = store.path("shown");
        assert!(store.set(shown, false.into()));
        let mount = compiled
            .mount(
                "Uncontrolled",
                &mut tree,
                &mut store,
                BundleMountOptions {
                    extern_paths: &[shown],
                    capture_properties: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let ctrl = find_ctrl(&tree, mount.root());
        assert!(mount.node_write_binding(ctrl, "open").is_none());
        assert!(mount.active_property(&store, ctrl, "open").is_none());
    }

    // 2. Read-only: property is projected without a writeback channel.
    {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let shown = store.path("shown");
        assert!(store.set(shown, false.into()));
        let mount = compiled
            .mount(
                "ReadOnly",
                &mut tree,
                &mut store,
                BundleMountOptions {
                    extern_paths: &[shown],
                    capture_properties: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let ctrl = find_ctrl(&tree, mount.root());
        assert!(mount.node_write_binding(ctrl, "open").is_none());
        assert_eq!(
            mount.active_property(&store, ctrl, "open"),
            Some(&UiValue::Bool(true))
        );
    }

    // 3. Two-way: both writeback and active property bind to `shown`.
    {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let shown = store.path("shown");
        assert!(store.set(shown, false.into()));
        let mut mount = compiled
            .mount(
                "Controlled",
                &mut tree,
                &mut store,
                BundleMountOptions {
                    extern_paths: &[shown],
                    capture_properties: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let ctrl = find_ctrl(&tree, mount.root());
        assert_eq!(mount.node_write_binding(ctrl, "open").unwrap().path, shown);
        assert_eq!(
            mount.active_property(&store, ctrl, "open"),
            Some(&UiValue::Bool(false))
        );
        assert!(store.set(shown, true.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            mount.active_property(&store, ctrl, "open"),
            Some(&UiValue::Bool(true))
        );
    }
}
