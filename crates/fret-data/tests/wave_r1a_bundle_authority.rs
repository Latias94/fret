#![cfg(feature = "source")]

use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, EventKind, UiAction, UiTree, ValueEdit,
};
use fret_data::{
    ActionPermission, BlueprintDraft, DataStore, MountId, SandboxLimit, SandboxPolicy, UiValue,
    ValidationKind, parse_blueprint,
    patch::{MountOptions, WriterAuthority},
    runtime::{BundleError, BundleMountOptions, FretBundle},
};

#[test]
fn bundle_vector_extern_projects_and_merges_each_width() {
    for (fields, original, updated, expected) in [
        (
            "",
            UiValue::Vec2([1.0, 2.0]),
            UiValue::Vec2([3.0, 4.0]),
            UiValue::Vec2([9.0, 4.0]),
        ),
        (
            "; z: Number",
            UiValue::Vec3([1.0, 2.0, 3.0]),
            UiValue::Vec3([3.0, 4.0, 5.0]),
            UiValue::Vec3([9.0, 4.0, 5.0]),
        ),
        (
            "; z: Number; w: Number",
            UiValue::Vec4([1.0, 2.0, 3.0, 4.0]),
            UiValue::Vec4([3.0, 4.0, 5.0, 6.0]),
            UiValue::Vec4([9.0, 4.0, 5.0, 6.0]),
        ),
    ] {
        let bundle = FretBundle::compile_single_module(&format!(
            "@fret(1)\nstruct Position {{ x: Number; y: Number{fields} }}\n\
             extern position: Position\nexport component Main() {{ row &axis(value <=> position.x) }}",
        ))
        .unwrap();
        let mut store = DataStore::new();
        let mut tree = UiTree::new();
        let path = store.path("position");
        assert!(store.set(path, original));
        let mount = bundle
            .mount(
                "Main",
                &mut tree,
                &mut store,
                BundleMountOptions {
                    extern_paths: &[path],
                    ..Default::default()
                },
            )
            .unwrap();
        let axis = mount.named_node("axis").unwrap();
        let local = mount.node_write_binding(axis, "value").unwrap().path;
        assert_eq!(store.public_value(local), Some(&UiValue::F64(1.0)));
        assert!(store.set(path, updated.clone()));
        assert_eq!(store.public_value(local), Some(&UiValue::F64(3.0)));
        assert!(!store.set(path, UiValue::Vec2([f32::NAN, 1.0])));
        assert!(tree.edit_bound_value(
            axis,
            "value",
            ValueEdit {
                mode: EditMode::Absolute(UiValue::F64(9.0)),
                phase: EditPhase::Commit,
                trigger: CommitPolicy::Change,
                source_kind: ChangeSource::Programmatic,
            }
        ));
        let frame = store.publish_frame(&mut tree, []).unwrap();
        let [action] = frame.actions.as_slice() else {
            panic!("{:?}", frame.actions)
        };
        assert!(matches!(action.action, UiAction::SetPath {
            path: target, channel: Some(fret_core::value::VectorChannel::X), ..
        } if target == path));
        assert_eq!(store.public_value(path), Some(&updated));
        assert!(store.set(local, UiValue::F64(9.0)));
        assert_eq!(store.public_value(path), Some(&expected));
    }
}

#[test]
fn nested_vector_writeback_reads_and_merges_the_current_container() {
    for (fields, component, before, after, expected) in [
        (
            "",
            "x",
            UiValue::Vec2([1.0, 2.0]),
            UiValue::Vec2([3.0, 4.0]),
            UiValue::Vec2([9.0, 4.0]),
        ),
        (
            "; z: Number",
            "z",
            UiValue::Vec3([0.0, 2.0, 1.0]),
            UiValue::Vec3([3.0, 4.0, 3.0]),
            UiValue::Vec3([3.0, 4.0, 9.0]),
        ),
        (
            "; z: Number; w: Number",
            "w",
            UiValue::Vec4([0.0, 2.0, 5.0, 1.0]),
            UiValue::Vec4([3.0, 4.0, 5.0, 3.0]),
            UiValue::Vec4([3.0, 4.0, 5.0, 9.0]),
        ),
    ] {
        let module = parse_blueprint(&format!(
            r#"@fret(1)
struct Position {{ x: Number; y: Number{fields} }}
struct Holder {{ position: Position; tag: String }}
extern holder: Holder
export component Main() {{ row &axis(value <=> holder.position.{component}) }}
"#
        ))
        .unwrap()
        .compile(&[])
        .unwrap();
        let container = |vector, tag: &str| {
            UiValue::from(std::collections::BTreeMap::from([
                ("position".into(), vector),
                ("tag".into(), UiValue::from(tag)),
            ]))
        };
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let holder = store.path("holder");
        assert!(store.set(holder, container(before, "before")));
        let mount = module
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let axis = mount.named_node("axis").unwrap();
        let projection = mount.write_binding(axis, "value").unwrap().path;
        assert_eq!(store.public_value(projection), Some(&UiValue::F64(1.0)));
        assert!(store.set(holder, container(after, "current")));
        assert_eq!(store.public_value(projection), Some(&UiValue::F64(3.0)));
        assert!(store.set(projection, 9.0.into()));
        assert_eq!(
            store.public_value(holder),
            Some(&container(expected, "current"))
        );
    }
}

#[test]
fn nullable_state_with_nonnull_initializer_accepts_null_through_local_api() {
    let module = parse_blueprint(
        r#"@fret(1)
export component Main() {
    state note: String? = "seed"
    state required: String = "keep"
    text &label(note ?? "empty")
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let instance = mount.root_instance();
    assert!(mount.set_local(&mut store, instance, "note", UiValue::Null));
    assert!(!mount.set_local(&mut store, instance, "required", UiValue::Null));
    assert!(!mount.set_local(&mut store, instance, "note", 1_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let label = mount.named_node("label").unwrap();
    assert_eq!(tree.text_content(label).unwrap().as_str(), "empty");
    assert!(mount.set_local_for(&mut store, "Main", instance, "note", "next".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.text_content(label).unwrap().as_str(), "next");
}

#[test]
fn root_reexports_are_selectable_entries_and_keep_their_public_names() {
    use fret_data::UiBlueprint;

    let files = [
        (
            "fret.toml",
            "[package]\nname = 'entry_test'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
        ),
        (
            "src/main.fret",
            r#"@fret(1)
export import { Foo, Bar as Other } from "./library.fret"
import { Hidden } from "./library.fret"
component Main() { Hidden() }
"#,
        ),
        (
            "src/library.fret",
            r#"@fret(1)
export component Foo() { text &label("Foo") }
export component Bar() { text &label("Bar") }
export component Hidden() { text("Hidden") }
"#,
        ),
    ];
    let module = UiBlueprint::from_package_files(
        "",
        files.map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())),
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    assert!(module.is_entry_template("Main"));
    assert!(!module.is_entry_template("Hidden"));
    assert!(!module.is_entry_template("Bar"));
    let entries = module
        .manifest_all()
        .unwrap()
        .templates
        .into_iter()
        .filter(|entry| module.is_entry_template(&entry.name))
        .map(|entry| entry.name)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        entries,
        ["Foo", "Main", "Other"].map(smol_str::SmolStr::new).into()
    );
    for (name, expected) in [("Foo", "Foo"), ("Other", "Bar")] {
        assert!(module.is_entry_template(name));
        let manifest = module.manifest(name).unwrap();
        assert_eq!(manifest.templates.len(), 1);
        assert_eq!(manifest.templates[0].name, name);
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = module
            .mount(&mut tree, &mut store, name, MountOptions::default())
            .unwrap();
        assert_eq!(
            tree.text_content(mount.named_node("label").unwrap())
                .unwrap()
                .as_str(),
            expected
        );
    }
}

#[test]
fn registered_row_writer_stays_scoped_across_bundle_structural_refresh() {
    let module = parse_blueprint(
        r#"@fret(1)
struct Row { id: Int; name: String }
extern readonly seed: List<Row>
extern readonly extra: Bool
export component Main() {
    state rows: List<Row> = seed
    row &source(value <=> rows)
    if extra { text &detail("Extra") }
    for item, index in rows key item.id {
        text_input(key: "editor", value <=> rows[index].name)
    }
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let seed = store.path("seed");
    let extra = store.path("extra");
    let rows = UiValue::from(vec![UiValue::from(std::collections::BTreeMap::from([
        ("id".into(), UiValue::I64(42)),
        ("name".into(), "before".into()),
    ]))]);
    assert!(store.set(seed, rows));
    assert!(store.set(extra, false.into()));
    let [mut primary, mut peer] = [(); 2].map(|_| {
        module
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap()
    });
    let host = primary
        .write_binding(primary.named_node("source").unwrap(), "value")
        .unwrap()
        .path;
    let baseline = store.get(host).cloned().unwrap();
    let [editor, peer_editor] =
        [&primary, &peer].map(|mount| tree.find_by_key(mount.root(), "editor").unwrap());
    let local = primary.write_binding(editor, "value").unwrap().path;
    let peer_local = peer.write_binding(peer_editor, "value").unwrap().path;
    assert_eq!(
        store.writer_authority(local),
        WriterAuthority::MountedLocalPath(local)
    );
    assert!(store.register_transactional_row_source(&primary, host));
    let writer = WriterAuthority::ProjectedHostPath { local, host };
    assert_eq!(store.writer_authority(local), writer);
    assert_eq!(
        store.writer_authority(peer_local),
        WriterAuthority::MountedLocalPath(peer_local)
    );

    assert!(store.set(extra, true.into()));
    store
        .flush_mounts(&mut tree, [&mut primary, &mut peer])
        .unwrap();
    assert!(primary.named_node("detail").is_some());
    assert_eq!(primary.write_binding(editor, "value").unwrap().path, local);
    assert_eq!(store.writer_authority(local), writer);
    assert!(tree.edit_bound_value(
        editor,
        "value",
        ValueEdit {
            mode: EditMode::Absolute("after".into()),
            phase: EditPhase::Commit,
            trigger: CommitPolicy::Change,
            source_kind: ChangeSource::Programmatic,
        }
    ));
    let batch = store
        .publish_frame(&mut tree, [&mut primary, &mut peer])
        .unwrap();
    let [action] = batch.actions.as_slice() else {
        panic!("{:?}", batch.actions)
    };
    assert_eq!(action.writer, Some(writer));
    assert!(matches!(action.action, UiAction::SetPath { path, .. } if path == local));
    assert_eq!(store.get(host), Some(&baseline));
}

#[test]
fn bundle_reload_cannot_restore_a_revoked_write_grant() {
    const EDITABLE: &str = r#"@fret(1)
extern title: String
export component Main() { text &label(value <=> title) }
"#;
    const READ_ONLY: &str = r#"@fret(1)
extern readonly title: String
export component Main() { text &label(title) }
"#;
    let editable = FretBundle::compile_single_module(EDITABLE).unwrap();
    let read_only = FretBundle::compile_single_module(READ_ONLY).unwrap();
    let namespace = MountId("mod.authority".into());
    let mut broad = SandboxPolicy::for_mount(namespace.clone());
    broad.allow_read("title").allow_write("title");
    let mut restricted = SandboxPolicy::for_mount(namespace.clone());
    restricted.allow_read("title");
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("title");
    assert!(store.set(path, UiValue::from("accepted")));
    let options = BundleMountOptions {
        extern_paths: &[path],
        sandbox: Some(&broad),
        namespace: Some(&namespace),
        ..Default::default()
    };
    let mut mount = editable
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let node = mount.named_node("label").unwrap();
    assert!(mount.node_write_binding(node, "value").is_some());
    mount
        .reload(
            &read_only,
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                sandbox: Some(&restricted),
                ..options
            },
        )
        .unwrap();
    let node = mount.named_node("label").unwrap();
    let root = mount.root();
    let children = tree.children(root).to_vec();
    assert!(mount.node_write_binding(node, "value").is_none());
    for sandbox in [None, Some(&broad)] {
        let error = mount
            .reload(
                &editable,
                "Main",
                &mut tree,
                &mut store,
                BundleMountOptions { sandbox, ..options },
            )
            .unwrap_err();
        assert!(
            matches!(&error, BundleError::Sandbox(issue) if issue.kind == ValidationKind::WritePath),
            "{error:?}"
        );
        assert_eq!(mount.root(), root);
        assert_eq!(mount.named_node("label"), Some(node));
        assert_eq!(tree.children(root), children);
        assert!(mount.node_write_binding(node, "value").is_none());
        assert_eq!(store.get(path), Some(&UiValue::from("accepted")));
    }
}

#[test]
fn bundle_candidate_counts_expanded_loop_rows_before_admission() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
export component Main() {
    for item in [1, 2, 3] key item { row }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let parent = tree.spawn(fret_core::NodeKind::Box, Default::default());
    let mut store = DataStore::new();
    let namespace = MountId("mod.budget".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.limits.max_nodes = 2;
    let error = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                parent: Some(parent),
                sandbox: Some(&policy),
                namespace: Some(&namespace),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(
        matches!(&error, BundleError::Sandbox(issue) if issue.kind == ValidationKind::Limit(SandboxLimit::Nodes)),
        "{error:?}"
    );
    assert!(tree.children(parent).is_empty());
}

#[test]
fn bundle_confirmation_defers_local_and_host_effects_together() {
    let source = parse_blueprint(
        r#"@fret(1)
action apply() = "apply"
export component Main() {
    state count: Int = 0
    out accepted: Int = count
    button &button {
        on click => { set count = count + 1; emit apply() }
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let namespace = MountId("mod.confirm".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.allow_action(
        "mod.confirm.apply",
        ActionPermission {
            confirmation: Some("Apply?".into()),
        },
    );
    let mut mount = BlueprintDraft::new(source)
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let node = mount.named_node("button").unwrap();
    assert!(tree.trigger(node, &EventKind::Click, ChangeSource::Programmatic));
    let publication = store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert!(publication.actions.is_empty());
    assert_eq!(mount.output("accepted"), Some(&UiValue::I64(0)));
    let [request] = &publication.confirmations[..] else {
        panic!("expected one confirmation")
    };
    let [(action, prompt)] = request.actions() else {
        panic!("expected one confirmed action")
    };
    assert_eq!(
        store.action_interner().resolve(*action),
        Some("mod.confirm.apply")
    );
    assert_eq!(prompt.as_str(), "Apply?");
    assert!(store.approve_confirmation(&tree, request.clone()));
    let publication = store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert!(publication.confirmations.is_empty());
    assert!(matches!(publication.actions.as_slice(), [item]
        if matches!(item.action, UiAction::Trigger { action: delivered, .. } if delivered == *action)));
    assert_eq!(mount.output("accepted"), Some(&UiValue::I64(1)));
}

#[test]
fn wrapped_control_root_self_part_satisfies_anatomy_and_keeps_part_contracts() {
    use fret_data::schema::{PartPlacement, PartSpec, TagSpec};

    const PARTS: &[PartSpec] = &[
        PartSpec {
            max_count: Some(1),
            ..PartSpec::required("trigger")
        },
        PartSpec {
            placement: PartPlacement::DescendantOf("item"),
            ..PartSpec::optional("indicator")
        },
    ];
    let tags = [TagSpec::new("checkbox", &[]).with_parts(PARTS)];

    let valid = parse_blueprint(
        r#"@fret(1)
export component BoxCheck() wraps headless::Checkbox {
    row &trigger(w: 24dp, h: 24dp) as export part trigger {
        text("Check")
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = fret_data::patch::mount_blueprint_with_tags(
        &mut tree, &mut store, valid, "BoxCheck", None, &tags,
    )
    .unwrap();
    let trigger = mount.named_node("trigger").unwrap();
    assert_eq!(mount.tag(trigger), Some("checkbox"));
    assert_eq!(mount.self_part(trigger), Some("trigger"));
    assert_eq!(mount.part(trigger), None);

    let missing = parse_blueprint(
        r#"@fret(1)
export component MissingCheck() wraps headless::Checkbox {
    row(w: 24dp, h: 24dp) { text("No trigger") }
}
"#,
    )
    .unwrap();
    assert!(missing.compile(&tags).is_err());

    let duplicate = parse_blueprint(
        r#"@fret(1)
export component DupCheck() wraps headless::Checkbox {
    row(w: 24dp, h: 24dp) as export part trigger {
        frame(w: 8dp, h: 8dp) as part trigger
    }
}
"#,
    )
    .unwrap();
    assert!(duplicate.compile(&tags).is_err());

    let misplaced = parse_blueprint(
        r#"@fret(1)
export component MisplacedCheck() wraps headless::Checkbox {
    row(w: 24dp, h: 24dp) as export part indicator {
        frame(w: 8dp, h: 8dp) as part trigger
    }
}
"#,
    )
    .unwrap();
    assert!(misplaced.compile(&tags).is_err());
}

#[test]
fn action_payload_serializes_nested_record_lists_as_named_objects() {
    let source =
        include_str!("../../../docs/ai-authoring-eval/tasks/wire-action-envelopes/reference.fret");
    let bp = parse_blueprint(source).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let markers = store.path("replay.markers");
    assert!(
        store.set(
            markers,
            UiValue::List(
                [UiValue::from(std::collections::BTreeMap::from([
                    (smol_str::SmolStr::new_static("key"), UiValue::from("$u64")),
                    (smol_str::SmolStr::new_static("tick"), UiValue::U64(7)),
                ]))]
                .into(),
            ),
        )
    );
    let mut mount =
        fret_data::patch::mount_blueprint(&mut tree, &mut store, bp, "MarkerBridge", None).unwrap();
    let trigger = mount.named_node("sync_index").unwrap();
    assert!(tree.trigger(
        trigger,
        &EventKind::named("press"),
        ChangeSource::Programmatic,
    ));
    let published = store.publish_frame(&mut tree, [&mut mount]).unwrap();
    let [action] = published.actions.as_slice() else {
        panic!("expected one published action, got {:?}", published.actions);
    };
    let UiAction::Trigger {
        payload: Some(UiValue::Object(root)),
        ..
    } = &action.action
    else {
        panic!("expected object payload, got {:?}", action.action);
    };
    let Some(UiValue::List(items)) = root.get("markers") else {
        panic!("expected markers list, got {root:?}");
    };
    let [UiValue::Object(first)] = items.as_ref() else {
        panic!("expected named object elements inside markers, got {items:?}");
    };
    assert_eq!(first.get("key"), Some(&UiValue::from("$u64")));
    assert_eq!(first.get("tick"), Some(&UiValue::U64(7)));
}
