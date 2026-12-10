use fret_core::{ChangeSource, CommitPolicy, EditMode, EditPhase, UiAction, UiTree, ValueEdit};
use fret_data::{
    DataStore, PathOrigin, UiValue,
    omega::{MountedOmegaBundle, OmegaBundle, OmegaMountOptions},
};
use fret_loader::{EXTERN_FLAG_READONLY, EntryPortKind, ExternSlotDesc, blake3_64};

fn bundle(source: &str) -> OmegaBundle {
    OmegaBundle::compile_single_module(source).unwrap_or_else(|error| panic!("{error:#?}"))
}

fn externs(bundle: &OmegaBundle) -> Vec<ExternSlotDesc> {
    let bus = bundle.host_bus().unwrap();
    (0..bus.header.extern_count as usize)
        .map(|index| bus.extern_slot(index).unwrap())
        .collect()
}

fn assert_externs(bundle: &OmegaBundle, expected: &[(&str, u16)]) {
    let actual: Vec<_> = externs(bundle)
        .iter()
        .map(|desc| (desc.key_hash, desc.flags))
        .collect();
    let expected: Vec<_> = expected
        .iter()
        .map(|(path, flags)| (blake3_64(path.as_bytes()), *flags))
        .collect();
    assert_eq!(actual, expected);
}

fn output<'a>(mount: &'a MountedOmegaBundle, name: &str) -> &'a UiValue {
    let port = mount
        .entry_ports()
        .iter()
        .find(|port| {
            port.port_kind == EntryPortKind::Out
                && port.port_name_hash == blake3_64(name.as_bytes())
        })
        .unwrap();
    mount.output(port.port_id).unwrap()
}

fn edit(value: UiValue, trigger: CommitPolicy) -> ValueEdit {
    ValueEdit {
        mode: EditMode::Absolute(value),
        phase: EditPhase::Commit,
        trigger,
        source_kind: ChangeSource::Keyboard,
    }
}

#[test]
fn overridden_root_reads_have_no_effect_on_the_mounted_property() {
    let bundle = bundle(
        r#"@fret(1)
extern readonly default_alpha: Ratio = "hidden.inner"
extern readonly label_alpha: Ratio = "model.label"
component Field(...root: Props<Paint>) { row(opacity: default_alpha, ...root) }
component Wrapper(...root: Props<Paint>) { Field(...root) }
export component Main() {
    Field &fixed(opacity: 0.5)
    Wrapper &bound(opacity: label_alpha)
    Wrapper &other(opacity: 0.75)
}
"#,
    );
    // The host bus declares both externs. Effective per-node dependencies are
    // observable through the retained properties after the caller spread wins.
    assert_externs(
        &bundle,
        &[
            ("hidden.inner", EXTERN_FLAG_READONLY),
            ("model.label", EXTERN_FLAG_READONLY),
        ],
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let hidden = store.path("hidden.inner");
    let label = store.path("model.label");
    assert!(store.set(hidden, 0.25.into()));
    assert!(store.set(label, 0.625.into()));
    let paths = [hidden, label];
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &paths,
                ..Default::default()
            },
        )
        .unwrap();
    let nodes = ["fixed", "bound", "other"].map(|name| mount.named_node(name).unwrap());
    let opacity = |tree: &UiTree| nodes.map(|node| tree.style(node).unwrap().opacity);
    assert_eq!(opacity(&tree), [0.5, 0.625, 0.75]);
    assert!(store.set(hidden, 1.0.into()));
    tree.clear_dirty();
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(opacity(&tree), [0.5, 0.625, 0.75]);
    assert!(nodes.iter().all(|node| !tree.dirty_nodes().contains(node)));
    assert!(store.set(label, 0.125.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(opacity(&tree), [0.5, 0.125, 0.75]);
}

#[test]
fn forwarding_keeps_the_callers_and_components_writable_externs_distinct() {
    let bundle = bundle(
        r#"@fret(1)
extern caller: String = "model.caller"
extern nested: String = "model.nested"
component Field(inout! value: String) {
    col {
        text_input(value <=> value)
        col { text_input(value <=> nested) }
    }
}
component Wrapper(inout! value: String) { Field(value <=> value) }
export component Main() { Wrapper &fields(value <=> caller) }
"#,
    );
    assert_externs(&bundle, &[("model.caller", 0), ("model.nested", 0)]);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let caller = store.path("model.caller");
    let nested = store.path("model.nested");
    assert!(store.set(caller, "Caller".into()));
    assert!(store.set(nested, "Nested".into()));
    let mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[caller, nested],
                ..Default::default()
            },
        )
        .unwrap();
    let [first, container]: [_; 2] = tree
        .children(mount.named_node("fields").unwrap())
        .try_into()
        .unwrap();
    let [second]: [_; 1] = tree.children(container).try_into().unwrap();
    assert_eq!(
        mount.node_write_binding(first, "value").unwrap().path,
        caller
    );
    assert_eq!(
        mount.node_write_binding(second, "value").unwrap().path,
        nested
    );
    assert_eq!(tree.text_content(first).unwrap().as_str(), "Caller");
    assert_eq!(tree.text_content(second).unwrap().as_str(), "Nested");
}

#[test]
fn argument_forwarding_projects_only_the_winning_write_direction() {
    let bundle = bundle(
        r#"@fret(1)
extern readonly fixed: String = "document.fixed"
extern name: String = "document.name"
extern passed: String = "document.passed"
extern readonly preview: String = "document.preview"
extern readonly unused: String = "document.unused"
component Field(inout value: String = "Default") { text_input(value <=>? value) }
component Wrapper(inout value: String) {
    state original: String = "Wrapper default"
    Field(value <=>? value ?? original)
}
component Passthrough(inout! value: String) { Field(value <=> value) }
component Override(value: String) { Field(value: fixed) }
export component Main() {
    Wrapper &defaulted()
    Wrapper &read_only(value: "ok")
    Wrapper &bound(value <=> name using .enter)
    Field &preview(value: preview)
    Passthrough &passed(value <=> passed)
    Field &literal(value: "ok")
    Override &fixed(value: unused)
}
"#,
    );
    assert_externs(
        &bundle,
        &[
            ("document.fixed", EXTERN_FLAG_READONLY),
            ("document.name", 0),
            ("document.passed", 0),
            ("document.preview", EXTERN_FLAG_READONLY),
            ("document.unused", EXTERN_FLAG_READONLY),
        ],
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let paths = ["fixed", "name", "passed", "preview", "unused"].map(|name| {
        let path = store.path(&format!("document.{name}"));
        assert!(store.set(path, name.into()));
        path
    });
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &paths,
                ..Default::default()
            },
        )
        .unwrap();
    for (handle, caption, expected) in [
        ("defaulted", "Wrapper default", None),
        ("read_only", "ok", None),
        ("bound", "name", Some((paths[1], CommitPolicy::Enter))),
        ("preview", "preview", None),
        ("passed", "passed", Some((paths[2], CommitPolicy::Change))),
        ("literal", "ok", None),
        ("fixed", "fixed", None),
    ] {
        let node = mount.named_node(handle).unwrap();
        assert_eq!(tree.text_content(node).unwrap().as_str(), caption);
        let route = mount.node_write_binding(node, "value");
        if handle == "defaulted" {
            let route = route.expect("the fallback supplies local writable state");
            assert_eq!(store.origin(route.path), Some(PathOrigin::Local));
            assert_eq!(route.commit, CommitPolicy::Change);
        } else {
            assert_eq!(route.map(|route| (route.path, route.commit)), expected);
        }
    }
    let local = mount.named_node("defaulted").unwrap();
    assert!(tree.edit_bound_value(local, "value", edit("draft".into(), CommitPolicy::Change)));
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.text_content(local).unwrap().as_str(), "draft");
}

#[test]
fn caller_slots_keep_the_explicit_host_write_even_in_a_hidden_branch() {
    let bundle = bundle(
        r#"@fret(1)
context field: String = ""
extern name: String = "model.name"
extern readonly visible: Bool
component Leaf() {
    consume inout field as target
    text_input(value <=>? target)
}
component Shell(inout! target: String) {
    provide field <=> target
    col { slot editor }
}
export component Main() {
    state target: String = "local"
    if visible { Shell &shell(target <=> name) { fill editor { Leaf() } } }
}
"#,
    );
    assert_externs(
        &bundle,
        &[("model.name", 0), ("visible", EXTERN_FLAG_READONLY)],
    );
    let name_slot = externs(&bundle)[0].slot_id.try_into().unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let name = store.path("model.name");
    let visible = store.path("visible");
    assert!(store.set(name, "Original".into()));
    assert!(store.set(visible, false.into()));
    let paths = [name, visible];
    let options = OmegaMountOptions {
        extern_paths: &paths,
        ..Default::default()
    };
    let mut mount = bundle
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.writeback_channel(name_slot), Some(name));
    let shell = mount.named_node("shell").unwrap();
    assert!(!tree.eligibility(shell).is_painted());
    assert!(store.set(visible, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mount.named_node("shell"), Some(shell));
    let [editor]: [_; 1] = tree.children(shell).try_into().unwrap();
    assert_eq!(
        mount.node_write_binding(editor, "value").unwrap().path,
        name
    );
    assert_eq!(tree.text_content(editor).unwrap().as_str(), "Original");
}

#[test]
fn component_state_keeps_its_origin_through_arguments_and_projected_context() {
    let bundle = bundle(
        r#"@fret(1)
context field: String = "fallback"
component Leaf() {
    consume inout field as target
    text_input(value <=>? target)
}
component Shell(inout! target: String) {
    provide field <=> target
    col { slot editor }
}
component Owner() {
    state draft: String = "local"
    col {
        Shell(target <=> draft) { fill editor { Leaf() } }
        text(draft)
    }
}
export component Main() {
    Owner &first()
    Owner &second()
}
"#,
    );
    assert_externs(&bundle, &[]);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = bundle
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    let [shell, first_draft]: [_; 2] = tree
        .children(mount.named_node("first").unwrap())
        .try_into()
        .unwrap();
    let [_, second_draft]: [_; 2] = tree
        .children(mount.named_node("second").unwrap())
        .try_into()
        .unwrap();
    let [editor]: [_; 1] = tree.children(shell).try_into().unwrap();
    assert_eq!(tree.text_content(editor).unwrap().as_str(), "local");
    let route = mount.node_write_binding(editor, "value").unwrap();
    assert_eq!(store.origin(route.path), Some(PathOrigin::Local));
    assert!(tree.edit_bound_value(editor, "value", edit("edited".into(), CommitPolicy::Change)));
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.text_content(first_draft).unwrap().as_str(), "edited");
    assert_eq!(tree.text_content(second_draft).unwrap().as_str(), "local");
}

#[test]
fn distinct_field_writes_keep_the_callers_canonical_base_path() {
    let bundle = bundle(
        r#"@fret(1)
struct Position { x: Number; y: Number; z: Number }
extern position: Position = "model.position"
extern scalar_x: Number = "model.position.x"
component Field(inout! target: Position) {
    col {
        slider(value <=> target.x)
        slider(value <=> target.y)
        text(f"{target.z}")
    }
}
export component Main() {
    Field &fields(target <=> position)
    slider &independent(value <=> scalar_x)
}
"#,
    );
    assert_externs(&bundle, &[("model.position", 0), ("model.position.x", 0)]);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let position = store.path("model.position");
    let scalar_x = store.path("model.position.x");
    let vector =
        |x, y, z| UiValue::List([UiValue::F64(x), UiValue::F64(y), UiValue::F64(z)].into());
    assert!(store.set(position, vector(1.0, 2.0, 3.0)));
    assert!(store.set(scalar_x, 4.0.into()));
    let mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[position, scalar_x],
                ..Default::default()
            },
        )
        .unwrap();
    let [x, y, z]: [_; 3] = tree
        .children(mount.named_node("fields").unwrap())
        .try_into()
        .unwrap();
    let independent = mount.named_node("independent").unwrap();
    assert_eq!(tree.text_content(z).unwrap().as_str(), "3");
    for (editor, target, expected) in [
        (x, position, vector(9.0, 2.0, 3.0)),
        (y, position, vector(1.0, 9.0, 3.0)),
        (independent, scalar_x, UiValue::F64(9.0)),
    ] {
        assert!(tree.edit_bound_value(editor, "value", edit(9.0.into(), CommitPolicy::Change)));
        let published = store.publish_frame(&mut tree, []).unwrap();
        let actions: Vec<_> = published.into_actions().collect();
        let [
            UiAction::SetPath {
                path,
                mode: EditMode::Absolute(value),
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected one host edit: {actions:?}");
        };
        assert_eq!((*path, value), (target, &expected));
    }
}

#[test]
fn output_references_keep_their_host_dependencies_without_requesting_a_host_handle() {
    let bundle = bundle(
        r#"@fret(1)
extern readonly title: String = "model.title"
component Child() { out caption: String = title; row }
export component Main() {
    Child &summary()
    out caption: String = &summary.caption
    text &label(&summary.caption)
}
"#,
    );
    assert_externs(&bundle, &[("model.title", EXTERN_FLAG_READONLY)]);
    let slot = externs(&bundle)[0].slot_id.try_into().unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let title = store.path("model.title");
    assert!(store.set(title, "Original".into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[title],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(mount.extern_path(slot), Some(title));
    assert_eq!(mount.writeback_channel(slot), None);
    let label = mount.named_node("label").unwrap();
    for caption in ["Original", "Updated"] {
        let _ = store.set(title, caption.into());
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(output(&mount, "caption"), &UiValue::from(caption));
        assert_eq!(tree.text_content(label).unwrap().as_str(), caption);
    }
}
