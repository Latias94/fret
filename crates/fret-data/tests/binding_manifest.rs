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
fn overridden_bindings_are_absent_from_manifest_permissions() {
    let source = r#"
        template Field { text_input bind:value="{hidden.inner}" ...rest; }
        template Wrapper { use Field bind:value="{hidden.wrapper}" ...rest; }
        template Main {
            text_input bind:value="{hidden.direct}" label="Literal"
            use Wrapper value="{model.label}"
            use Wrapper bind:value="{hidden.caller}" value="Literal"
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
        template Field {
            text_input value="Default" ...rest
            box { text_input bind:value="{model.nested}" ...rest; }
        }
        template Wrapper { use Field value="Wrapper" ...rest; }
        template Main { use Wrapper bind:value="{model.caller}"; }
    "#;
    for manifest in manifests(source) {
        assert_eq!(
            names(&manifest.read_paths),
            ["model.caller", "model.nested"]
        );
        assert_eq!(
            names(&manifest.write_paths),
            ["model.caller", "model.nested"]
        );
    }
}

#[test]
fn parameter_manifest_records_only_the_winning_argument_and_binding_direction() {
    let source = r#"
        template Field {
            param value: string = "Default"
            text_input value="{value}" ...rest
        }
        template Wrapper { use Field bind:value="{old.inner}" ...rest; }
        template Passthrough { param value; use Field value="{value}" ...rest; }
        template Override { param value; use Field value="{value}" value="{document.fixed}" ...rest; }
        template Main {
            use Field bind:value="{old.direct}" value="ok"
            use Wrapper bind:value="{old.caller}" value="ok"
            use Wrapper value="{old.replaced}" bind:value="{document.name}" commit=enter
            use Field value="{document.preview}"
            use Passthrough bind:value="{document.passed}"
            use Passthrough bind:value="{old.passed}" value="ok"
            use Override bind:value="{document.unused}"
        }
    "#;
    for manifest in manifests(source) {
        let mut reads = names(&manifest.read_paths);
        reads.sort_unstable();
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
        let mut writes = names(&manifest.write_paths);
        writes.sort_unstable();
        assert_eq!(writes, ["document.name", "document.passed"]);
    }

    let blueprint = parse_blueprint(source).unwrap();
    let all = blueprint
        .clone()
        .compile(&[])
        .unwrap()
        .manifest_all()
        .unwrap();
    for paths in [&all.read_paths, &all.write_paths] {
        // The standalone Wrapper can use its own default, but its overridden
        // caller arguments are never active.
        assert!(!names(paths).iter().any(|name| {
            matches!(
                *name,
                "old.direct" | "old.caller" | "old.replaced" | "old.passed"
            )
        }));
    }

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
        template Leaf { param target: string = ""; text_input bind:value="{target}"; }
        template Shell { param target: string = ""; slot editor field="{target}"; }
        template Main {
            state field: string = "local"
            if "false" {
                use Shell target="{model.name}" {
                    slot editor { use Leaf target="{field}"; }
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
            r#"target="{model.name}""#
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
        template Leaf { param target: string = ""; text_input bind:value="{target}"; }
        template Shell { param source: string = ""; slot editor field="{source}"; }
        template Owner {
            state draft: string = "local"
            use Shell source="{draft}" {
                slot editor { use Leaf target="{field}"; }
            }
        }
        template Main { use Owner; }
    "#;
    for manifest in manifests(source) {
        assert_eq!(names(&manifest.write_paths), ["draft"]);
        let [write] = &manifest.write_paths[..] else {
            unreachable!()
        };
        assert!(write.instance_local);
        assert_eq!(
            &source[write.span.start..write.span.start + write.span.len],
            r#"source="{draft}""#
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
        extern "model.position" vec3
        extern "model.position.x" float
        template Field {
            param target: vec3
            text_input bind:value="{target[0]}"
            text_input bind:value="{target.y}"
            text "{target[2] + 1}"
        }
        template Main {
            use Field target="{model.position}"
            text_input bind:value="{model.position.x}"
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
