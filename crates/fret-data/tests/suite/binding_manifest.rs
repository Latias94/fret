use fret_core::UiTree;
use fret_data::blueprint::{BlueprintManifest, ManifestEntry, parse_blueprint};
use fret_data::expr::VectorChannel;
use fret_data::{BlueprintDraft, DataStore, MountId, SandboxPolicy, ValidationKind};

fn names(paths: &[ManifestEntry]) -> Vec<&str> {
    paths.iter().map(|path| path.name.as_str()).collect()
}

fn manifests(source: &str) -> [BlueprintManifest; 2] {
    let source = parse_blueprint(source).unwrap();
    [
        source.extract_manifest().unwrap(),
        source.compile(&[]).unwrap().manifest("Main").unwrap(),
    ]
}

#[test]
fn overridden_root_reads_are_absent_from_manifest_permissions() {
    let source = r#"
        @fret(1)

        template Field {
            forward root: Props<Paint>
            box ...root {
                opacity: hidden.inner
            }
        }
        template Wrapper {
            forward root: Props<Paint>
            Field ...root
        }
        template Main {
            Field { root { opacity: 0.5 } }
            Wrapper { root { opacity: model.label } }
            Wrapper { root { opacity: 0.75 } }
        }
    "#;
    for manifest in manifests(source) {
        assert_eq!(names(&manifest.read_paths), ["model.label"]);
        assert!(
            manifest.write_paths.is_empty(),
            "{:?}",
            manifest.write_paths
        );
    }

    let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
    let namespace = MountId("mod.editor".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.allow_read("model.label");
    draft
        .mount(
            &mut UiTree::new(),
            &mut DataStore::new(),
            "Main",
            Some(namespace),
            &policy,
        )
        .unwrap();
}

#[test]
fn forwarding_keeps_the_winners_scope_and_stops_at_the_component_boundary() {
    let source = r#"
        @fret(1)

        template Field {
            param inout! value: String
            text_input {
                value <=> value
            }
            box {
                text_input {
                    value <=> model.nested
                }
            }
        }
        template Wrapper {
            param inout! value: String
            Field(value <=> value)
        }
        template Main {
            Wrapper(value <=> model.caller)
        }
    "#;
    for manifest in manifests(source) {
        for paths in [&manifest.read_paths, &manifest.write_paths] {
            let mut names = names(paths);
            names.sort_unstable();
            assert_eq!(names, ["model.caller", "model.nested"]);
        }
    }
}

#[test]
fn parameter_manifest_records_only_the_winning_argument_and_binding_direction() {
    let source = r#"
        @fret(1)

        template Field {
            param inout value: String = "Default"
            text_input {
                default-value: "Default"
                value <=>? value
            }
        }
        template Wrapper {
            param inout value: String? = null
            state original: String = "Wrapper default"
            Field(value <=>? (value ?? original))
        }
        template Passthrough {
            param inout! value: String
            Field(value <=> value)
        }
        template Override {
            param inout value: String
            Field(value: document.fixed)
        }
        template Main {
            Wrapper(value: "ok")
            Wrapper(value <=> document.name using enter)
            Field(value: document.preview)
            Passthrough(value <=> document.passed)
            Field(value: "ok")
            Override(value: document.unused)
        }
    "#;
    for manifest in manifests(source) {
        let external_names = |paths: &[ManifestEntry]| {
            let mut names: Vec<_> = paths
                .iter()
                .filter(|entry| !entry.instance_local)
                .map(|entry| entry.name.clone())
                .collect();
            names.sort_unstable();
            names
        };
        let reads = external_names(&manifest.read_paths);
        assert_eq!(
            reads,
            [
                "document.fixed",
                "document.name",
                "document.passed",
                "document.preview",
                "document.unused",
            ]
        );
        let writes = external_names(&manifest.write_paths);
        assert_eq!(writes, ["document.name", "document.passed"]);
    }

    let blueprint = parse_blueprint(source).unwrap();
    let all = blueprint
        .clone()
        .compile(&[])
        .unwrap()
        .manifest_all()
        .unwrap();
    assert!(
        all.write_paths
            .iter()
            .any(|path| path.name == "original" && path.instance_local)
    );

    let namespace = MountId("mod.editor".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    for path in [
        "document.fixed",
        "document.name",
        "document.passed",
        "document.preview",
        "document.unused",
    ] {
        policy.allow_read(path);
    }
    policy.allow_write("document.name");
    policy.allow_write("document.passed");
    BlueprintDraft::new(blueprint)
        .mount(
            &mut UiTree::new(),
            &mut DataStore::new(),
            "Main",
            Some(namespace),
            &policy,
        )
        .unwrap();
}

#[test]
fn caller_slots_record_the_write_source_even_in_a_hidden_branch() {
    let source = r#"
@fret(1)

extern name: String = "model.name"
template Leaf {
    param inout target: String = ""
    text_input {
        value <=> target
    }
}
template Shell {
    param inout target: String = ""
    slot editor(field: target)
}
template Main {
    state field: String = "local"
    if (false) {
        Shell(target <=> name) {
            slot editor {
                Leaf(target <=> field)
            }
        }
    }
}
    "#;
    for manifest in manifests(source) {
        let [write] = manifest.write_paths.as_slice() else {
            panic!("expected one projected write: {:?}", manifest.write_paths);
        };
        assert_eq!(write.name, "model.name");
        assert!(!write.instance_local);
        assert_eq!(
            &source[write.span.start..write.span.start + write.span.len],
            "name"
        );
    }

    let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
    let namespace = MountId("mod.editor".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.allow_read("model.name");
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let errors = draft
        .mount(
            &mut tree,
            &mut store,
            "Main",
            Some(namespace.clone()),
            &policy,
        )
        .unwrap_err();
    assert_eq!(errors[0].kind, ValidationKind::WritePath);
    assert!(tree.is_empty());

    policy.allow_write("model.name");
    draft
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
}

#[test]
fn template_state_keeps_its_origin_through_arguments_and_slot_exports() {
    let source = r#"
@fret(1)

template Leaf {
    param inout target: String = ""
    text_input {
        value <=> target
    }
}
template Shell {
    param inout source: String = ""
    slot editor(field: source)
}
template Owner {
    state draft: String = "local"
    Shell(source <=> draft) {
        slot editor {
            Leaf(target <=> field)
        }
    }
}
template Main {
    Owner()
}
    "#;
    for manifest in manifests(source) {
        assert_eq!(names(&manifest.write_paths), ["draft"]);
        let [write] = &manifest.write_paths[..] else {
            unreachable!()
        };
        assert!(write.instance_local);
        assert_eq!(
            &source[write.span.start..write.span.start + write.span.len],
            "draft"
        );
        assert!(
            manifest
                .read_paths
                .iter()
                .any(|entry| entry.name == "draft" && entry.instance_local)
        );
    }

    let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
    let namespace = MountId("mod.editor".into());
    draft
        .mount(
            &mut UiTree::new(),
            &mut DataStore::new(),
            "Main",
            Some(namespace.clone()),
            &SandboxPolicy::for_mount(namespace),
        )
        .unwrap();
}

#[test]
fn distinct_channel_writes_keep_the_callers_canonical_base_path() {
    let source = r#"
        @fret(1)

        extern model_position: Vec3 = "model.position"
        extern model_position_x: Number = "model.position.x"
        template Field {
            param inout target: Vec3
            text_input {
                value <=> target[0]
            }
            text_input {
                value <=> target.y
            }
            text {
                value: (target[2] ?? 0.0) + 1
            }
        }
        template Main {
            Field(target <=> model_position)
            text_input {
                value <=> model_position_x
            }
        }
    "#;
    for manifest in manifests(source) {
        let targets: Vec<_> = manifest
            .write_paths
            .iter()
            .map(|path| (path.name.as_str(), path.channel))
            .collect();
        assert_eq!(
            targets,
            [
                ("model.position", Some(VectorChannel::X)),
                ("model.position", Some(VectorChannel::Y)),
                ("model.position.x", None),
            ]
        );
        for channel in [VectorChannel::X, VectorChannel::Y, VectorChannel::Z] {
            assert!(
                manifest
                    .read_paths
                    .iter()
                    .any(|path| { path.name == "model.position" && path.channel == Some(channel) })
            );
        }
    }
}

#[test]
fn output_references_keep_their_host_dependencies_without_requesting_a_host_handle() {
    let source = r#"@fret(1)
extern title: String = "model.title"
template Child {
    out caption: String = title
}
template Main {
    Child &summary
    text { value: &summary.caption }
}
"#;
    for manifest in manifests(source) {
        assert!(
            manifest
                .read_paths
                .iter()
                .any(|path| path.name == "model.title")
        );
        assert!(
            manifest
                .read_paths
                .iter()
                .all(|path| path.name != "&summary.caption")
        );
        assert!(manifest.write_paths.is_empty());
    }
}
