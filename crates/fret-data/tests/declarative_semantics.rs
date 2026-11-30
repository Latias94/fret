use fret_core::{
    NodeId, PseudoState, UiTree,
    semantics::{SemanticsFlags, SemanticsRole},
};
use fret_data::{
    DataStore, UiValue,
    blueprint::parse_blueprint,
    patch::{MountedBlueprint, mount_blueprint, patch_blueprint},
};
use smol_str::SmolStr;

fn mount(source: &str, tree: &mut UiTree, store: &mut DataStore) -> MountedBlueprint {
    mount_blueprint(tree, store, parse_blueprint(source).unwrap(), "Main", None).unwrap()
}

fn children<const N: usize>(tree: &UiTree, parent: NodeId) -> [NodeId; N] {
    tree.children(parent).try_into().unwrap()
}

#[test]
fn authored_modal_autofocus_skips_disabled_targets_and_accepts_explicit_override() {
    use fret_core::behaviors::{Layer, LayerKind};
    use fret_core::{NodeKind, NodeStyle};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let modal = mount(
        r#"
        template Main {
            button "Cancel"
            button "Disabled" disabled=#true autofocus=#true
            text_input "Title" autofocus=#true
        }
        "#,
        &mut tree,
        &mut store,
    );
    let dialog = modal.root();
    let [cancel, _, title] = children(&tree, dialog);
    tree.open_layer(surface, Layer::new(dialog, LayerKind::Modal))
        .unwrap();
    assert_eq!(tree.focused(), Some(title));
    assert!(tree.is_text_editing(title));
    assert!(tree.close_layer(dialog));
    tree.open_layer(
        surface,
        Layer::new(dialog, LayerKind::Modal).with(|layer| layer.initial_focus = Some(cancel)),
    )
    .unwrap();
    assert_eq!(tree.focused(), Some(cancel));
}

#[test]
fn links_stay_within_each_mount_template_instance_and_keyed_row() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let list = |keys: [i64; 2]| UiValue::List(keys.into_iter().map(UiValue::I64).collect());
    assert!(store.set(rows, list([1, 2])));
    let mut mounted = mount(
        r##"
        template Nested { button id=nested labelled-by="#caption"; }
        template Field {
            box id=field {
                box { text_input id=entry labelled-by="#caption" described-by="#hint"; }
                if "{show}" { text "Caption" id=caption; }
                text "Hint" id=hint
                use Nested
                slot default
            }
        }
        template Main {
            text "Outer caption" id=caption
            button id=outside labelled-by="#hint"
            use Field id=left show=#true { button id=projected labelled-by="#caption"; }
            use Field id=right show=#false
            for id=rows item=row in="{rows}" key=self {
                box id=row {
                    text_input id=entry labelled-by="#row-caption"
                    if "{row == 1}" { text "Row caption" id=row-caption; }
                }
            }
        }
        "##,
        &mut tree,
        &mut store,
    );
    let [outer_caption, outside, left, right, first, second] = children(&tree, mounted.root());
    let [left_box, caption, left_hint, left_nested, projected] = children(&tree, left);
    let [right_box, right_hint, right_nested] = children(&tree, right);
    let [left_entry] = children(&tree, left_box);
    let [right_entry] = children(&tree, right_box);
    let [first_entry, first_caption] = children(&tree, first);
    let [second_entry] = children(&tree, second);
    let other = mount(
        r##"template Main { button labelled-by="#caption"; }"##,
        &mut tree,
        &mut store,
    );
    let [other_entry] = children(&tree, other.root());

    let assert_links = |tree: &UiTree| {
        for (id, label, description) in [
            (outside, None, None),
            (left_entry, Some(caption), Some(left_hint)),
            (right_entry, None, Some(right_hint)),
            (left_nested, None, None),
            (right_nested, None, None),
            (projected, Some(outer_caption), None),
            (first_entry, Some(first_caption), None),
            (second_entry, None, None),
            (other_entry, None, None),
        ] {
            let semantics = tree.semantic_node(id).unwrap();
            assert_eq!(
                (semantics.labelled_by, semantics.described_by),
                (label, description)
            );
        }
    };
    assert_links(&tree);
    assert!(store.set(rows, list([2, 1])));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(&tree.children(mounted.root())[4..], &[second, first]);
    assert_links(&tree);
}

#[test]
fn links_follow_bindings_target_lifetimes_and_source_reload() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let label = store.key::<SmolStr>("label_ref");
    let show = store.key::<bool>("show_hint");
    assert!(store.set_typed(label, "#first".into()));
    let mut mounted = mount(
        r##"
        template Main {
            text_input id=entry labelled-by="{label_ref}" described-by="#hint"
            box id=wrap { text "First" id=first; }
            text "Second" id=second
            if "{show_hint}" id=hint-branch { text "Hint" id=hint; }
        }
        "##,
        &mut tree,
        &mut store,
    );
    let [entry, wrap, second] = children(&tree, mounted.root());
    let [first] = children(&tree, wrap);
    let links = |tree: &UiTree| {
        let semantics = tree.semantic_node(entry).unwrap();
        (semantics.labelled_by, semantics.described_by)
    };
    assert_eq!(links(&tree), (Some(first), None));

    assert!(store.set_typed(label, "#second".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(links(&tree), (Some(second), None));
    assert!(store.set_typed(show, true));
    mounted.flush(&mut tree, &mut store).unwrap();
    let [_, _, _, hint] = children(&tree, mounted.root());
    assert_eq!(links(&tree), (Some(second), Some(hint)));
    assert!(store.set_typed(show, false));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(links(&tree), (Some(second), None));
    assert!(tree.remove_subtree(second));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(links(&tree), (None, None));

    let replacement = parse_blueprint(
        r##"
        template Main {
            text_input id=entry described-by="#hint"
            text "New hint" id=hint
            box id=wrap { text "Ambiguous hint" id=hint; }
        }
        "##,
    )
    .unwrap();
    patch_blueprint(&mut tree, &mut store, &mut mounted, replacement).unwrap();
    let [retained, new_hint, duplicate] = children(&tree, mounted.root());
    assert_eq!(retained, entry);
    assert_ne!(new_hint, hint);
    assert_eq!(links(&tree), (None, None));
    assert!(tree.remove_subtree(duplicate));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(links(&tree), (None, Some(new_hint)));

    let replacement =
        parse_blueprint(r#"template Main { text_input id=entry; text "New hint" id=hint; }"#)
            .unwrap();
    patch_blueprint(&mut tree, &mut store, &mut mounted, replacement).unwrap();
    assert_eq!(tree.children(mounted.root()), &[entry, new_hint]);
    assert_eq!(links(&tree), (None, None));
}

#[test]
fn reactive_role_name_and_invalid_state_update_semantics_and_cascade() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let name = store.key::<SmolStr>("name");
    let role = store.key::<SmolStr>("sem_role");
    let invalid = store.key::<bool>("invalid");
    assert!(store.set_typed(name, "Decrease roughness".into()));
    assert!(store.set_typed(role, "spinbutton".into()));
    assert!(store.set_typed(invalid, true));
    let mut mounted = mount(
        r#"
        style "text_input:invalid" { border-width 2; }
        style "text_input:invalid:focus:selected" { border-width 4; }
        template Main { text_input id=entry role="{sem_role}" aria-label="{name}" aria-invalid="{invalid}"; }
        "#,
        &mut tree,
        &mut store,
    );
    let [entry] = children(&tree, mounted.root());
    let semantics = tree.semantic_node(entry).unwrap();
    assert_eq!(semantics.role, SemanticsRole::SpinButton);
    assert_eq!(semantics.label.as_deref(), Some("Decrease roughness"));
    assert!(semantics.flags.contains(SemanticsFlags::INVALID));
    assert_eq!(tree.style(entry).unwrap().border_width, 2.0);

    assert!(tree.set_focus_in(mounted.root(), entry));
    tree.set_pseudo_state(entry, PseudoState::SELECTED, true);
    mounted.flush(&mut tree, &mut store).unwrap();
    let selected_and_focused = PseudoState::SELECTED | PseudoState::FOCUSED;
    assert!(
        tree.pseudo_state(entry)
            .contains(selected_and_focused | PseudoState::INVALID)
    );
    assert_eq!(tree.style(entry).unwrap().border_width, 4.0);

    assert!(store.set_typed(name, "Adjust roughness".into()));
    assert!(store.set_typed(role, "textbox".into()));
    assert!(store.set_typed(invalid, false));
    let stats = mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!((stats.bindings_evaluated, stats.bindings_patched), (3, 3));
    let semantics = tree.semantic_node(entry).unwrap();
    assert_eq!(semantics.role, SemanticsRole::TextInput);
    assert_eq!(semantics.label.as_deref(), Some("Adjust roughness"));
    assert!(!semantics.flags.contains(SemanticsFlags::INVALID));
    assert!(tree.pseudo_state(entry).contains(selected_and_focused));
    assert!(!tree.pseudo_state(entry).contains(PseudoState::INVALID));
    assert_eq!(tree.style(entry).unwrap().border_width, 0.0);

    let mut runtime = tree.authored_semantics(entry).unwrap().clone();
    runtime.test_id = Some("roughness".into());
    tree.node_mut(entry)
        .and_then(|mut node| node.set_semantics(Some(runtime)))
        .unwrap();
    tree.set_pseudo_state(entry, PseudoState::INVALID, true);
    let replacement = parse_blueprint("template Main { text_input id=entry; }").unwrap();
    patch_blueprint(&mut tree, &mut store, &mut mounted, replacement).unwrap();
    let semantics = tree.authored_semantics(entry).unwrap();
    assert_eq!(semantics.role, SemanticsRole::Auto);
    assert_eq!(semantics.label, None);
    assert_eq!(semantics.test_id.as_deref(), Some("roughness"));
    assert!(tree.pseudo_state(entry).contains(PseudoState::INVALID));
}

#[test]
fn new_pseudo_selectors_match_focus_ancestry_and_independent_bits() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let disabled = store.key::<bool>("locked");
    let mut mounted = mount(
        r#"
        style "box:focus-within" { width 120; }
        style "text_input:disabled" { opacity 0.25; }
        style "text_input:read-only:indeterminate:open:exiting" { border-width 5; }
        template Main { box id=form disabled="{locked}" { text_input id=entry; }; }
        "#,
        &mut tree,
        &mut store,
    );
    let [form] = children(&tree, mounted.root());
    let [entry] = children(&tree, form);
    assert!(tree.set_focus_in(mounted.root(), entry));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.style(form).unwrap().width,
        fret_core::layout::Length::Px(120.0)
    );

    assert!(store.set_typed(disabled, true));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(entry).unwrap().opacity, 0.25);
    assert_eq!(
        tree.style(form).unwrap().width,
        fret_core::layout::Length::Auto
    );
    assert!(store.set_typed(disabled, false));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(entry).unwrap().opacity, 1.0);

    let bits = [
        PseudoState::READ_ONLY,
        PseudoState::INDETERMINATE,
        PseudoState::OPEN,
        PseudoState::EXITING,
    ];
    let all = bits
        .into_iter()
        .fold(PseudoState::empty(), |set, bit| set | bit);
    assert!(mounted.force_pseudo(&mut tree, &mut store, entry, Some(all)));
    assert_eq!(tree.style(entry).unwrap().border_width, 5.0);
    for bit in bits {
        assert!(mounted.force_pseudo(&mut tree, &mut store, entry, Some(all - bit)));
        assert_eq!(tree.style(entry).unwrap().border_width, 0.0);
    }
}

#[test]
fn a11y_style_rules_preserve_text_and_resolve_scoped_ids_and_local_state() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount(
        r##"
        state help "#error"
        style "text_input" { labelled-by "#facade"; aria-label "50%"; role text-input; }
        style "text_input:invalid" { described-by "{help}"; cursor not-allowed; }
        template Main {
            text "Caption" id=facade
            text "Bad value" id=error
            text_input id=entry
        }
        "##,
        &mut tree,
        &mut store,
    );
    let [label, error, input] = children(&tree, mount.root());
    let semantics = tree.semantic_node(input).unwrap();
    assert_eq!(semantics.labelled_by, Some(label));
    assert_eq!(semantics.label.as_deref(), Some("50%"));
    assert_eq!(semantics.described_by, None);
    assert_eq!(semantics.role, SemanticsRole::TextInput);
    tree.set_pseudo_state(input, PseudoState::INVALID, true);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.semantic_node(input).unwrap().described_by, Some(error));
    assert_eq!(
        tree.style(input).unwrap().cursor,
        Some(fret_core::CursorIcon::NotAllowed)
    );
}
