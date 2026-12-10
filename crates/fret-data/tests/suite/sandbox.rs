use std::cell::Cell;

use fret_core::{
    ActionId, ChangeSource, EditMode, EditPhase, NodeKind, NodeStyle, PseudoState, UiAction,
    UiTree,
    layout::{Direction, Length},
    semantics::SemanticsFlags,
};
use fret_data::{
    ActionPermission, BlueprintDraft, BlueprintEntry, BlueprintNode, DataStore, MountId,
    NodeAddress, PatchOp, PathOrigin, PathPrivacy, PropExpr, SandboxLimit, SandboxLimits,
    SandboxPolicy, SandboxTags, SourceSpan, UiValue, ValidationKind,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint_with_policy},
    blueprint::parse_blueprint_with_file_id,
    i18n::{L10nRequest, Localizer},
    parse_blueprint,
    patch::{
        CustomTagSpec, MountDelta, MountOptions, MountedBlueprint, canonical_property,
        patch_blueprint,
    },
};
use fret_render::TextureId;

fn namespace() -> MountId {
    MountId("mod.editor".into())
}

fn policy() -> SandboxPolicy {
    SandboxPolicy::for_mount(namespace())
}

fn mount(
    source: &str,
    tree: &mut UiTree,
    store: &mut DataStore,
    policy: &SandboxPolicy,
) -> MountedBlueprint {
    BlueprintDraft::new(parse_blueprint(source).unwrap())
        .mount(tree, store, "Main", Some(namespace()), policy)
        .unwrap()
}

fn mount_tracking_changes(
    source: &str,
    tree: &mut UiTree,
    store: &mut DataStore,
    policy: &SandboxPolicy,
) -> MountedBlueprint {
    BlueprintDraft::new(parse_blueprint(source).unwrap())
        .mount_with_options(
            tree,
            store,
            "Main",
            MountOptions {
                namespace: Some(namespace()),
                track_changes: true,
                ..Default::default()
            },
            policy,
        )
        .unwrap()
}

fn confirm_pending_action(
    tree: &mut UiTree,
    store: &mut DataStore,
    mounted: &mut MountedBlueprint,
    prompt: &str,
    approved: bool,
) {
    let batch = store.publish_frame(tree, [mounted]).unwrap();
    assert!(batch.actions.is_empty());
    let [request] = batch.confirmations.try_into().unwrap();
    let [(_, message)] = request.actions() else {
        panic!("expected one prompt");
    };
    assert_eq!(message.as_str(), prompt);
    assert!(store.resolve_confirmation(tree, request, approved));
}

fn key(value: &str) -> NodeAddress {
    NodeAddress::Key(value.into())
}

fn state(path: &str, value: UiValue) -> PatchOp {
    PatchOp::SetLocalState {
        path: path.into(),
        value,
    }
}

fn computed(path: &str, expression: &str) -> PatchOp {
    PatchOp::SetComputed {
        path: path.into(),
        expression: expression.into(),
    }
}

fn rows(count: i64) -> UiValue {
    UiValue::List((0..count).map(UiValue::I64).collect())
}

fn element(source: &str) -> BlueprintNode {
    parse_blueprint(&format!("@fret(1)\ntemplate Main {{ {source} }}"))
        .unwrap()
        .declarations
        .remove(0)
        .children
        .remove(0)
}

#[test]
fn dotted_prefixes_keep_path_segments_privacy_and_action_namespaces_separate() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    policy
        .allow_read_prefix("host.page.")
        .allow_write_prefix("host.page.edit")
        .allow_read_prefix("mod")
        .allow_action_prefix("mod.other", ActionPermission::default())
        .allow_action_prefix("mod.editor.commands", ActionPermission::default());
    let secret = store.path("host.page.edit.secret");
    assert!(store.set_privacy(secret, PathPrivacy::Secret));
    for (source, kind) in [
        ("text { value: host.pages.title }", ValidationKind::ReadPath),
        ("text { value: mod.other.title }", ValidationKind::ReadPath),
        (
            "text_input { value <=> host.page.edit.secret }",
            ValidationKind::ReadPath,
        ),
        (
            "text_input { value <=> host.page.editor.title }",
            ValidationKind::WritePath,
        ),
        (
            r#"button { on click => emit ("mod.other.commands.save")() }"#,
            ValidationKind::Action,
        ),
        (
            r#"button { on click => emit ("mod.editor.commands_more.save")() }"#,
            ValidationKind::Action,
        ),
    ] {
        let error = BlueprintDraft::new(
            parse_blueprint(&format!("@fret(1)\ntemplate Main {{ {source} }}")).unwrap(),
        )
        .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
        .unwrap_err();
        assert_eq!(error[0].kind, kind, "{source}");
    }
    let path = store.path("host.page.edit.title");
    assert!(store.set(path, UiValue::Str("Editable".into())));
    let mounted = mount(
        r#"@fret(1)
template Main { text_input { value <=> host.page.edit.title } }"#,
        &mut tree,
        &mut store,
        &policy,
    );
    let input = tree.children(mounted.root())[0];
    assert_eq!(tree.kind(input), Some(&NodeKind::Text("Editable".into())));
}

#[test]
fn asset_prefixes_authorize_canonical_paths_without_granting_schemes() {
    let root = AssetUri::new("@kit/assets/panel/main.fret").unwrap();
    let mut assets = MemoryAssetProvider::default();
    assets
        .insert(
            root.as_str(),
            AssetBytes::Static(
                br#"
        @fret(1)
        import "./parts/label.fret"
        template Main { sprite { texture: "./images/icon.png" } }
    "#,
            ),
        )
        .unwrap();
    assets
        .insert(
            "@kit/assets/panel/parts/label.fret",
            AssetBytes::Static(b"@fret(1)\nstyle (text) { width: 10px }"),
        )
        .unwrap();
    let mut policy = policy();
    policy
        .allow_asset_prefix("@kit/assets/panel/")
        .allow_asset_prefix("@kit/assets/./extra")
        .allow_asset_prefix("rt://preview");
    let LoadOutcome::Ready(blueprint) =
        load_blueprint_with_policy(&mut assets, &root, &policy).unwrap()
    else {
        panic!("expected the imported document");
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut draft = BlueprintDraft::new(blueprint);
    let mut mounted = draft
        .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
        .unwrap();
    let sprite = tree.children(mounted.root())[0];
    assert_eq!(
        mounted.asset_uri(&store, sprite, "texture"),
        Some("@kit/assets/panel/images/icon.png")
    );
    for uri in [
        "@kit/assets/panels/icon.png",
        "@kit/assets/extra/icon.png",
        "rt://preview/icon",
    ] {
        let errors = draft
            .apply(
                &mut tree,
                &mut store,
                &mut mounted,
                &policy,
                [PatchOp::UpsertNode {
                    parent: NodeAddress::Template("Main".into()),
                    node: element(&format!(r#"sprite {{ texture: "{uri}" }}"#)),
                }],
            )
            .unwrap_err();
        assert_eq!(errors[0].kind, ValidationKind::Asset, "{uri}");
        assert_eq!(tree.children(mounted.root()), [sprite]);
    }
}

#[test]
fn tightening_intersects_exact_and_prefix_grants_and_retains_prompts() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut original = policy();
    original
        .allow_read_prefix("host.panel")
        .allow_read_prefix("host.rows")
        .allow_write("host.panel.title")
        .allow_asset_prefix("art")
        .allow_action_prefix(
            "mod.editor.commands",
            ActionPermission {
                confirmation: Some("Save changes?".into()),
            },
        );
    let mut mounted = mount(
        r#"@fret(1)
template Main { box }"#,
        &mut tree,
        &mut store,
        &original,
    );
    let mut draft = BlueprintDraft::from_mounted(&mounted);
    let mut tighter = policy();
    tighter
        .allow_read("host.panel.title")
        .allow_read_prefix("host.rows.visible")
        .allow_write_prefix("host.panel")
        .allow_asset("art/icon.png")
        .allow_action("mod.editor.commands.save", ActionPermission::default());
    let parent = NodeAddress::Template("Main".into());
    let upsert = |source: &str| PatchOp::UpsertNode {
        parent: parent.clone(),
        node: element(source),
    };
    draft
        .apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &tighter,
            [
                upsert("text_input { value <=> host.panel.title }"),
                upsert("text { value: host.rows.visible.label }"),
                upsert(r#"sprite { texture: "art/icon.png" }"#),
                upsert(r#"button { on click => emit ("mod.editor.commands.save")() }"#),
            ],
        )
        .unwrap();
    let button = *tree.children(mounted.root()).last().unwrap();
    assert!(tree.trigger(
        button,
        &fret_core::EventKind::Click,
        ChangeSource::Programmatic
    ));
    confirm_pending_action(&mut tree, &mut store, &mut mounted, "Save changes?", true);
    let batch = store.publish_frame(&mut tree, [&mut mounted]).unwrap();
    let [action] = batch.actions.as_slice() else {
        panic!("expected one action");
    };
    let UiAction::Trigger { action, .. } = action.action else {
        panic!("expected a trigger");
    };
    assert_eq!(
        mounted.action_confirmation(&store, action),
        Some("Save changes?")
    );
    for (source, kind) in [
        (
            "text { value: host.panel.subtitle }",
            ValidationKind::ReadPath,
        ),
        (
            "text { value: host.rows.hidden.label }",
            ValidationKind::ReadPath,
        ),
        (
            r#"sprite { texture: "art/banner.png" }"#,
            ValidationKind::Asset,
        ),
        (
            r#"button { on click => emit ("mod.editor.commands.send")() }"#,
            ValidationKind::Action,
        ),
    ] {
        let error = draft
            .apply(
                &mut tree,
                &mut store,
                &mut mounted,
                &original,
                [upsert(source)],
            )
            .unwrap_err();
        assert_eq!(error[0].kind, kind, "{source}");
    }
    tighter.allow_action(
        "mod.editor.commands.save",
        ActionPermission {
            confirmation: Some("Confirm save".into()),
        },
    );
    draft
        .apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &tighter,
            [state("marker", UiValue::Bool(true))],
        )
        .unwrap();
    assert_eq!(
        mounted.action_confirmation(&store, action),
        Some("Confirm save")
    );
}

#[test]
fn registered_tags_supply_sandbox_capabilities_and_keep_them_on_patch() {
    use fret_core::layout::Overflow;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    let options = || MountOptions {
        namespace: Some(namespace()),
        ..Default::default()
    };
    let mut draft = BlueprintDraft::new(
        parse_blueprint(
            r#"@fret(1)
template Main { panel &panel }"#,
        )
        .unwrap(),
    );
    let panel = CustomTagSpec::new("panel", &[])
        .with_sandbox_tag(SandboxTags::BOX | SandboxTags::CUSTOM)
        .with_default_overflow(Overflow::Visible, Overflow::Scroll);
    let replacement = CustomTagSpec::new("viewport", &[]);
    let tags = [panel, replacement];
    for granted in [SandboxTags::BOX, SandboxTags::CUSTOM] {
        policy.allowed_tags = granted;
        let error = draft
            .mount_with_tags(&mut tree, &mut store, "Main", options(), &policy, &tags)
            .unwrap_err();
        assert_eq!(error[0].kind, ValidationKind::Tag);
    }
    policy.allowed_tags = SandboxTags::BOX | SandboxTags::CUSTOM;
    let mut mounted = draft
        .mount_with_tags(&mut tree, &mut store, "Main", options(), &policy, &tags)
        .unwrap();
    let root = tree.children(mounted.root())[0];
    let style = tree.style(root).unwrap();
    assert_eq!(style.overflow_x, Overflow::Visible);
    assert_eq!(style.overflow_y, Overflow::Scroll);
    draft
        .apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &policy,
            [PatchOp::UpsertNode {
                parent: NodeAddress::Template("Main".into()),
                node: element(r#"panel &panel { width: 30px; scroll-axis: "horizontal" }"#),
            }],
        )
        .unwrap();
    assert_eq!(tree.children(mounted.root()), [root]);
    let style = tree.style(root).unwrap();
    assert_eq!(style.overflow_x, Overflow::Scroll);
    assert_eq!(style.overflow_y, Overflow::Visible);
    let error = draft
        .apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &policy,
            [PatchOp::UpsertNode {
                parent: NodeAddress::Template("Main".into()),
                node: element("viewport &panel"),
            }],
        )
        .unwrap_err();
    assert_eq!(error[0].kind, ValidationKind::Tag);
    assert_eq!(tree.children(mounted.root()), [root]);
}

#[test]
fn style_and_keyframe_limits_cover_the_whole_draft_and_survive_tightening() {
    let source = r#"
        @fret(1)

        style (box) {
            width: 10px
        }
        layer base {
            style (text) {
                height: 10px
            }
        }
        theme optional {
            @tokens {
                style: 1
            }
            layer overrides {
                style (box) {
                    width: 14px
                }
            }
        }
        keyframes first {
            from {
                opacity: 0
            }
            to {
                opacity: 1
            }
        }
        keyframes second {
            from {
                opacity: 1
            }
        }
        template Main {
            box
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    policy.limits.max_style_rules = 3;
    policy.limits.max_keyframes = 3;
    let mut mounted = mount(source, &mut tree, &mut store, &policy);
    let mut draft = BlueprintDraft::from_mounted(&mounted);
    for (limit, change_limit) in [
        (
            SandboxLimit::StyleRules,
            (|limits: &mut SandboxLimits| limits.max_style_rules = 2) as fn(&mut SandboxLimits),
        ),
        (SandboxLimit::Keyframes, |limits: &mut SandboxLimits| {
            limits.max_keyframes = 2
        }),
    ] {
        let mut tightened = policy.clone();
        change_limit(&mut tightened.limits);
        let error = draft
            .apply(
                &mut tree,
                &mut store,
                &mut mounted,
                &tightened,
                [state("marker", UiValue::Bool(true))],
            )
            .unwrap_err();
        assert_eq!(error[0].kind, ValidationKind::Limit(limit));
        assert!(store.find_path("mod.editor.marker").is_none());
    }
    let style = parse_blueprint(
        r#"@fret(1)
style (sprite) { width: 13px }"#,
    )
    .unwrap()
    .declarations
    .remove(0);
    let error = draft
        .apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &SandboxPolicy::trusted(),
            [PatchOp::UpsertStyle { style }],
        )
        .unwrap_err();
    assert_eq!(
        error[0].kind,
        ValidationKind::Limit(SandboxLimit::StyleRules)
    );
}

#[test]
fn full_batch_rolls_back_derived_values_topology_focus_and_action_interning() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    policy.allow_action("mod.editor.confirm", ActionPermission::default());
    let mut mounted = mount_tracking_changes(
        r#"
        @fret(1)

        state count: Int = 2
        state rows: Value = null
        computed total: Value = count * 2
        template Main {
            button &stable {
                key: "stable"
                value: total
            }
            box { key: "container" }
            for row in (rows) key (row.self) {
                text {
                    value: row
                }
            }
        }
        "#,
        &mut tree,
        &mut store,
        &policy,
    );
    let mut draft = BlueprintDraft::from_mounted(&mounted);
    let before = draft.source().clone();
    let ids = tree.children(mounted.root()).to_vec();
    let count = store.find_path("mod.editor.count").unwrap();
    let revision = store.revision(count);
    tree.set_focus(Some(ids[0]));
    mounted.take_delta(&mut store);
    let node = element(r#"button &added { on click => emit ("confirm")() }"#);
    let failed = [
        state("count", UiValue::I64(5)),
        state("new_local", UiValue::I64(9)),
        PatchOp::UpsertNode {
            parent: key("container"),
            node,
        },
        PatchOp::RemoveNode {
            target: key("stable"),
        },
        state(
            "rows",
            UiValue::List([UiValue::I64(7), UiValue::I64(7)].into()),
        ),
    ];
    for _ in 0..2 {
        let errors = draft
            .apply(&mut tree, &mut store, &mut mounted, &policy, failed.clone())
            .unwrap_err();
        assert_eq!(errors[0].kind, ValidationKind::Blueprint);
        assert!(errors[0].message.contains("duplicate row key"));
        assert_eq!(draft.source(), &before);
        assert_eq!(tree.children(mounted.root()), ids);
        assert!(tree.children(ids[1]).is_empty());
        assert_eq!(tree.focused(), Some(ids[0]));
        assert_eq!(tree.kind(ids[0]), Some(&NodeKind::Text("4".into())));
        assert_eq!(store.revision(count), revision);
        assert_eq!(store.get(count), Some(&UiValue::I64(2)));
        assert!(store.find_path("mod.editor.new_local").is_none());
        assert!(store.action_interner().resolve(ActionId(0)).is_none());
        assert_eq!(mounted.take_delta(&mut store), MountDelta::default());
    }
    draft
        .apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &policy,
            [
                state("count", UiValue::I64(5)),
                computed("total", "count * 3"),
                state("rows", rows(2)),
                failed[2].clone(),
            ],
        )
        .unwrap();
    assert_eq!(tree.children(mounted.root()).len(), 4);
    assert_eq!(tree.children(ids[1]).len(), 1);
    assert_eq!(tree.children(mounted.root())[0], ids[0]);
    assert_eq!(tree.kind(ids[0]), Some(&NodeKind::Text("15".into())));
    assert_eq!(tree.focused(), Some(ids[0]));
}

#[test]
fn sealed_capabilities_cover_action_scopes_and_material_cascade() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    let foreign = store.path_with_origin("mod.other.value", PathOrigin::Local);
    let _ = store.set(foreign, UiValue::I64(13));
    policy.allow_read("mod.other.value");
    let host = store.path("host.title");
    let _ = store.set(host, UiValue::Str("public".into()));
    policy.allow_read("host.title");
    policy.allow_action(
        "mod.editor.accept",
        ActionPermission {
            confirmation: Some("Apply changes?".into()),
        },
    );
    for (source, kind) in [
        (
            r#"@fret(1)
template Main { viewport }"#,
            ValidationKind::Tag,
        ),
        (
            r#"@fret(1)
template Main { custom }"#,
            ValidationKind::Tag,
        ),
        (
            r#"@fret(1)
template Main { unknown_tag }"#,
            ValidationKind::Tag,
        ),
        (
            r#"@fret(1)
template Main { box { @material(3) } }"#,
            ValidationKind::Tag,
        ),
        (
            r"
@fret(1)

theme dark {
    style (box:focus) {
        material: 3
    }
}
template Main {
    box
}
",
            ValidationKind::Tag,
        ),
        (
            r#"
@fret(1)

template Main {
    if (false) {
        text {
            value: mod.other.value
        }
    }
}
"#,
            ValidationKind::ReadPath,
        ),
        (
            r#"@fret(1)
template Main { text_input { value <=> host.title } }"#,
            ValidationKind::WritePath,
        ),
        (
            r#"@fret(1)
template Main { text_area { value <=> host.title } }"#,
            ValidationKind::WritePath,
        ),
        (
            r#"@fret(1)
template Main { text_area { multiline: host.title } }"#,
            ValidationKind::Blueprint,
        ),
        (
            r#"@fret(1)
action mod_other_accept() = "mod.other.accept"; template Main { button { on click => emit mod_other_accept() } }"#,
            ValidationKind::Action,
        ),
    ] {
        let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
        let error = draft
            .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
            .unwrap_err();
        assert_eq!(error[0].kind, kind, "{source}");
    }

    policy.allow_write("host.title");
    let source = r#"
@fret(1)

action accept()
template Main {
    text_input {
        value <=> host.title
    }
    button {
        on click => emit accept()
    }
}
"#;
    let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
    assert_eq!(
        draft
            .mount(
                &mut tree,
                &mut store,
                "Main",
                Some(MountId("mod.other".into())),
                &policy,
            )
            .unwrap_err()[0]
            .kind,
        ValidationKind::Namespace
    );
    let mut mounted = mount(source, &mut tree, &mut store, &policy);
    let ids = tree.children(mounted.root()).to_vec();
    assert!(
        !tree
            .semantic_flags(ids[0])
            .contains(SemanticsFlags::CONFIRM_REQUIRED)
    );
    assert!(tree.trigger(
        ids[1],
        &fret_core::EventKind::Click,
        ChangeSource::Programmatic
    ));
    confirm_pending_action(&mut tree, &mut store, &mut mounted, "Apply changes?", true);
    let batch = store.publish_frame(&mut tree, [&mut mounted]).unwrap();
    let [action] = batch.actions.as_slice() else {
        panic!("expected one action");
    };
    let UiAction::Trigger { action, .. } = action.action else {
        panic!("expected one trigger");
    };
    assert_eq!(
        store.action_interner().resolve(action),
        Some("mod.editor.accept")
    );
    assert_eq!(
        mounted.action_confirmation(&store, action),
        Some("Apply changes?")
    );

    assert!(
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mounted,
            parse_blueprint(
                r#"@fret(1)
template Main { viewport }"#
            )
            .unwrap(),
        )
        .is_err()
    );
    let style = parse_blueprint("@fret(1)\nstyle (text_input, button) { material: 7 }")
        .unwrap()
        .declarations
        .remove(0);
    assert_eq!(
        BlueprintDraft::from_mounted(&mounted)
            .apply(
                &mut tree,
                &mut store,
                &mut mounted,
                &SandboxPolicy::trusted(),
                [PatchOp::UpsertStyle { style }],
            )
            .unwrap_err()[0]
            .kind,
        ValidationKind::Tag
    );
    assert_eq!(tree.children(mounted.root()), ids);
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(
            r#"@fret(1)
template Main { text_input { value <=> host.title } button }"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(mounted.root()), ids);
    assert!(!tree.trigger(
        ids[1],
        &fret_core::EventKind::Click,
        ChangeSource::Programmatic
    ));
    assert!(
        !tree
            .semantic_flags(ids[1])
            .contains(SemanticsFlags::CONFIRM_REQUIRED)
    );
}

#[test]
fn material_requires_custom_capability_after_composition() {
    let restricted = policy();
    let mut allowed = restricted.clone();
    allowed.allowed_tags = allowed.allowed_tags | SandboxTags::CUSTOM;
    for source in [
        r#"@fret(1)
template Main { box { @material(7) } }"#,
        r#"
@fret(1)

template Wrapper {
    forward root: Props<Paint>
    box ...root
}
template Main {
    Wrapper { root { material: 7 } }
}
"#,
        r#"
@fret(1)

template Wrapper {
    slot default
}
template Main {
    Wrapper() {
        box { @material(7) }
    }
}
"#,
    ] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
        let errors = draft
            .mount(
                &mut tree,
                &mut store,
                "Main",
                Some(namespace()),
                &restricted,
            )
            .expect_err(source);
        assert_eq!(errors[0].kind, ValidationKind::Tag, "{source}");
        assert!(
            errors[0].message.contains("material capability"),
            "{source}"
        );
        assert!(tree.is_empty(), "{source}");

        let mounted = draft
            .mount(&mut tree, &mut store, "Main", Some(namespace()), &allowed)
            .unwrap();
        let [node] = tree.children(mounted.root()) else {
            panic!("expected one element: {source}");
        };
        assert!(
            matches!(tree.kind(*node), Some(NodeKind::Custom { .. })),
            "{source}"
        );
    }
}

#[test]
fn text_area_uses_the_sandbox_text_capability() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    let source = r#"
@fret(1)

template Main {
    text_area {
        label: "notes"
    }
    text_area {
        text: "alias"
    }
}
"#;
    let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
    policy.allowed_tags = SandboxTags::BOX;
    let error = draft
        .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
        .unwrap_err();
    assert_eq!(error[0].kind, ValidationKind::Tag);

    policy.allowed_tags = SandboxTags::TEXT;
    let mounted = mount(source, &mut tree, &mut store, &policy);
    let fields = tree.children(mounted.root());
    assert_eq!(tree.kind(fields[0]), Some(&NodeKind::Text("notes".into())));
    assert_eq!(tree.kind(fields[1]), Some(&NodeKind::Text("alias".into())));
}

#[test]
fn secret_values_are_redacted_and_lose_live_declarative_visibility() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    let path = store.path("host.secret");
    let _ = store.set(path, UiValue::Str("initial".into()));
    policy.allow_read("host.secret");
    let source = r#"@fret(1)
template Main { text { value: host.secret } }"#;
    let mut mounted = mount(source, &mut tree, &mut store, &policy);
    let id = tree.children(mounted.root())[0];
    assert_eq!(tree.kind(id), Some(&NodeKind::Text("initial".into())));
    assert!(store.set_privacy(path, PathPrivacy::Secret));
    assert!(store.set(path, UiValue::Str("private value".into())));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(id), Some(&NodeKind::Text("".into())));
    assert_eq!(
        store.get(path).and_then(UiValue::as_str),
        Some("private value")
    );
    assert!(!format!("{store:?}").contains("private value"));
    assert_eq!(
        store.inspect_paths(50).find(|(id, _, _)| *id == path),
        Some((path, "host.secret", None))
    );
    let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
    assert_eq!(
        draft
            .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
            .unwrap_err()[0]
            .kind,
        ValidationKind::ReadPath
    );
    for index in 0..100 {
        store.path(&format!("entry.{index}"));
    }
    assert_eq!(store.inspect_paths(6).count(), 6);
    assert!(
        store
            .inspect_paths(usize::MAX)
            .any(|(_, name, _)| name == "entry.99")
    );
}

#[test]
fn all_source_limits_and_stream_budget_reject_at_boundary() {
    type LimitCase = (SandboxLimit, fn(&mut SandboxLimits), &'static str);
    let cases: [LimitCase; 7] = [
        (
            SandboxLimit::Nodes,
            |l| l.max_nodes = 5,
            r#"@fret(1)
template Main { box &first; box &second { width: 1px } }"#,
        ),
        (
            SandboxLimit::Nodes,
            |l| l.max_nodes = 2,
            r#"@fret(1)
template Main { box { text } }"#,
        ),
        (
            SandboxLimit::Depth,
            |l| l.max_depth = 2,
            r#"@fret(1)
template Main { box { text } }"#,
        ),
        (
            SandboxLimit::Bindings,
            |l| l.max_bindings = 0,
            "@fret(1)\nstate number: Int = 1; template Main { text { value: number } }",
        ),
        (
            SandboxLimit::Computed,
            |l| l.max_computed = 0,
            r#"@fret(1)
computed total: Value = 2; template Main { text }"#,
        ),
        (
            SandboxLimit::ExprOps,
            |l| l.max_expr_ops = 2,
            "@fret(1)\nstate number: Int = 1; template Main { text { value: number + 2 } }",
        ),
        (
            SandboxLimit::StringBytes,
            |l| l.max_string_bytes = 8,
            r#"@fret(1)
template Main { text { value: "123456789" } }"#,
        ),
    ];
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    for (kind, configure, source) in cases {
        let mut policy = policy();
        configure(&mut policy.limits);
        let errors = BlueprintDraft::new(parse_blueprint(source).unwrap())
            .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
            .unwrap_err();
        assert_eq!(errors[0].kind, ValidationKind::Limit(kind), "{source}");
    }
    let mut policy = policy();
    policy.limits.max_patch_ops_per_batch = 2;
    let mut mounted = mount(
        r#"@fret(1)
template Main { box }"#,
        &mut tree,
        &mut store,
        &policy,
    );
    let consumed = Cell::new(0);
    let stream = (0..20).map(|value| {
        consumed.set(consumed.get() + 1);
        state("counter", UiValue::I64(value))
    });
    let mut draft = BlueprintDraft::from_mounted(&mounted);
    let before = draft.source().clone();
    let errors = draft
        .apply(&mut tree, &mut store, &mut mounted, &policy, stream)
        .unwrap_err();
    assert_eq!(
        errors[0].kind,
        ValidationKind::Limit(SandboxLimit::PatchOpsPerBatch)
    );
    assert_eq!(consumed.get(), 3);
    assert_eq!(draft.source(), &before);
    assert!(store.find_path("mod.editor.counter").is_none());
}

#[test]
fn host_updates_enforce_loop_size_expansion_and_binding_limits() {
    for limit in [
        SandboxLimit::ForItems,
        SandboxLimit::Nodes,
        SandboxLimit::Bindings,
    ] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut policy = policy();
        policy.allow_read("host.rows");
        match limit {
            SandboxLimit::ForItems => policy.limits.max_for_items = 2,
            SandboxLimit::Nodes => policy.limits.max_nodes = 8,
            SandboxLimit::Bindings => policy.limits.max_bindings = 3,
            _ => unreachable!(),
        }
        let path = store.path("host.rows");
        let _ = store.set(path, rows(1));
        let mut mounted = mount_tracking_changes(
            r#"
@fret(1)

template Main {
    for row in (host.rows) key (row.self) {
        text {
            value: row
        }
    }
}
"#,
            &mut tree,
            &mut store,
            &policy,
        );
        let id = tree.children(mounted.root())[0];
        mounted.take_delta(&mut store);
        let _ = store.set(path, rows(5));
        let error = mounted.flush(&mut tree, &mut store).unwrap_err();
        assert!(error.message.starts_with(&format!("{limit:?} limit")));
        assert_eq!(tree.children(mounted.root()), &[id]);
        assert_eq!(mounted.take_delta(&mut store), MountDelta::default());
        let _ = store.set(path, rows(2));
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.children(mounted.root()).len(), 2);
        assert_eq!(tree.children(mounted.root())[0], id);
    }
}

#[test]
fn empty_loop_bodies_still_spend_the_expansion_budget() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    policy.limits.max_nodes = 10;
    policy.allow_read("rows");
    let path = store.path("rows");
    let mut mounted = mount_tracking_changes(
        r#"
            @fret(1)

            template Main {
                for outer in (rows) key (outer.self) {
                    for inner in (rows) key (inner.self) {
                    }
                }
            }
            "#,
        &mut tree,
        &mut store,
        &policy,
    );
    let _ = store.set(path, rows(2));
    mounted.flush(&mut tree, &mut store).unwrap();
    let _ = store.set(path, rows(3));
    let error = mounted.flush(&mut tree, &mut store).unwrap_err();
    assert!(error.message.starts_with("Nodes limit"));
    assert!(tree.children(mounted.root()).is_empty());
    assert_eq!(mounted.take_delta(&mut store), MountDelta::default());
}

#[test]
fn evaluated_state_strings_respect_the_byte_limit() {
    let mut policy = policy();
    policy.limits.max_string_bytes = 16;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = r#"
        @fret(1)

        state a: String = "éé"
        state b: Value = f"{a}{a}"
        state c: Value = f"{b}{b}"
        template Main {
            text {
                value: c
            }
        }
    "#;
    let mut oversized = parse_blueprint(source).unwrap();
    oversized.declarations.extend(
        parse_blueprint(
            r#"@fret(1)
state d: Value = f"{c}{c}""#,
        )
        .unwrap()
        .declarations,
    );
    let errors = BlueprintDraft::new(oversized)
        .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
        .unwrap_err();
    assert_eq!(
        errors[0].kind,
        ValidationKind::Limit(SandboxLimit::StringBytes)
    );
    assert!(store.find_path("mod.editor.a").is_none());

    policy.allow_read("host.label");
    let path = store.path("host.label");
    let _ = store.set(path, UiValue::Str("12345678901234567".into()));
    let errors = BlueprintDraft::new(
        parse_blueprint(
            r#"@fret(1)
state label: Value = host.label; template Main { text { value: label } }"#,
        )
        .unwrap(),
    )
    .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
    .unwrap_err();
    assert_eq!(
        errors[0].kind,
        ValidationKind::Limit(SandboxLimit::StringBytes)
    );
    assert!(store.find_path("mod.editor.label").is_none());

    let mounted = mount(source, &mut tree, &mut store, &policy);
    assert_eq!(
        tree.kind(tree.children(mounted.root())[0]),
        Some(&NodeKind::Text("éééééééé".into()))
    );
}

struct Message(&'static str);
impl Localizer for Message {
    fn revision(&self) -> u64 {
        0
    }
    fn locale(&self) -> &str {
        "en"
    }
    fn direction(&self) -> Direction {
        Direction::Ltr
    }
    fn format(&self, _: &L10nRequest<'_>, out: &mut String) -> bool {
        out.push_str(self.0);
        true
    }
}

#[test]
fn reactive_string_limits_preserve_values_and_reject_oversized_patch_outputs() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    policy.limits.max_string_bytes = 24;
    policy.allow_read("host.label");
    let input = store.path("host.label");
    let _ = store.set(input, UiValue::Str("ok".into()));
    store.set_localizer(Some(Box::new(Message("short"))));
    let mut mounted = mount_tracking_changes(
        r#"
@fret(1)

computed title: Value = t("title")
template Main {
    text {
        value: f"[{host.label}]"
    }
    text {
        value: title
    }
}
"#,
        &mut tree,
        &mut store,
        &policy,
    );
    let [label, title] = tree.children(mounted.root()).try_into().unwrap();
    let path = store.find_path("mod.editor.title").unwrap();
    let revision = store.revision(path);
    mounted.take_delta(&mut store);
    let _ = store.set(input, UiValue::Str("123456789012345678901234".into()));
    store.set_localizer(Some(Box::new(Message("1234567890123456789012345"))));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(store.revision(path), revision);
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("[ok]".into())));
    assert_eq!(tree.kind(title), Some(&NodeKind::Text("short".into())));
    assert_eq!(mounted.take_delta(&mut store), MountDelta::default());

    let mut draft = BlueprintDraft::from_mounted(&mounted);
    let before = draft.source().clone();
    let result = draft.apply(
        &mut tree,
        &mut store,
        &mut mounted,
        &policy,
        [
            state("probe", UiValue::I64(1)),
            computed("title", r#"t("new")"#),
        ],
    );
    assert_eq!(
        result.unwrap_err()[0].kind,
        ValidationKind::Limit(SandboxLimit::StringBytes)
    );
    assert_eq!(draft.source(), &before);
    assert!(store.find_path("mod.editor.probe").is_none());
    assert_eq!(store.revision(path), revision);

    let _ = store.set(input, UiValue::Str("next".into()));
    store.set_localizer(Some(Box::new(Message("new"))));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("[next]".into())));
    assert_eq!(tree.kind(title), Some(&NodeKind::Text("new".into())));
}

#[test]
fn textures_require_an_authorized_source_value() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    let path = store.path("host.texture");
    let texture = UiValue::Texture(TextureId(7));
    let _ = store.set(path, texture.clone());
    let source = parse_blueprint(
        r#"@fret(1)
template Main { sprite { key: "icon"; atlas: host.texture } }"#,
    )
    .unwrap();
    let mut raw = source.clone();
    let prop = &mut std::sync::Arc::make_mut(&mut raw.declarations[0].children[0].entries)[1];
    prop.value = PropExpr::Literal(texture.clone());
    let prop = prop.clone();
    policy.allow_read("host.texture");
    let errors = BlueprintDraft::new(raw)
        .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
        .unwrap_err();
    assert_eq!(errors[0].kind, ValidationKind::Asset);

    let mut draft = BlueprintDraft::new(source);
    let mut mounted = draft
        .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
        .unwrap();
    let id = tree.children(mounted.root())[0];
    let batch = [
        PatchOp::UpdateProps {
            target: key("icon"),
            props: vec![prop],
        },
        state("list", UiValue::List([texture.clone()].into())),
    ];
    for op in batch {
        assert_eq!(
            draft
                .apply(&mut tree, &mut store, &mut mounted, &policy, [op])
                .unwrap_err()[0]
                .kind,
            ValidationKind::Asset,
        );
        assert_eq!(
            mounted.active_prop(&store, id, "texture"),
            Some(texture.clone())
        );
        assert!(matches!(
            tree.kind(id),
            Some(NodeKind::Sprite {
                texture: TextureId(7),
                ..
            })
        ));
        assert!(store.find_path("mod.editor.list").is_none());
    }
}

#[test]
fn cue_assets_require_explicit_capabilities_before_mounting() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    policy.allow_read("audio/inline.ogg");
    let source = r#"
        @fret(1)

        style (button:hover) {
            @cue(hover, "audio/style.ogg")
        }
        template Main {
            button {
                cue-click: "audio/inline.ogg"
            }
        }
    "#;
    let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
    for asset in ["audio/style.ogg", "audio/inline.ogg"] {
        let errors = draft
            .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
            .unwrap_err();
        assert_eq!(errors[0].kind, ValidationKind::Asset);
        assert!(errors[0].message.contains(asset));
        policy.allow_asset(asset);
    }
    let mounted = draft
        .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
        .unwrap();
    let id = tree.children(mounted.root())[0];
    assert_eq!(
        mounted.style_declarations(id, "cue-click").next().unwrap()[0].as_str(),
        Some("audio/inline.ogg")
    );
}

#[test]
fn source_span_edits_preserve_pseudo_preview_and_children() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let policy = policy();
    let source = r#"
        @fret(1)

        style (text) {
            color: #ffffff
        }
        style (text:hover) {
            color: #ff0000
        }
        template Main {
            box &shell {
                key: "shell"
                text &preview {
                    key: "preview"
                    value: "initial"
                }
            }
        }
    "#;
    let mut mounted = mount(source, &mut tree, &mut store, &policy);
    let shell = tree.children(mounted.root())[0];
    let id = tree.children(shell)[0];
    let span = mounted.source_span(id).unwrap();
    let native = [
        tree.spawn(NodeKind::Box, NodeStyle::default()),
        tree.spawn(NodeKind::Box, NodeStyle::default()),
    ];
    for child in native {
        tree.append_child(shell, child).unwrap();
    }
    let mut draft = BlueprintDraft::from_mounted(&mounted);
    let mut stale = draft.clone();
    let authored: Vec<_> = draft
        .source()
        .declarations("style")
        .map(|rule| rule.children[0].span)
        .collect();
    assert_eq!(mounted.property_source(id, "color"), Some(authored[0]));
    assert!(mounted.force_pseudo(&mut tree, &mut store, id, Some(PseudoState::HOVERED)));
    assert_eq!(mounted.property_source(id, "color"), Some(authored[1]));
    assert!(!tree.pseudo_state(id).contains(PseudoState::HOVERED));
    let prop_span = SourceSpan { len: 2, ..span };
    draft
        .apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &policy,
            [PatchOp::UpdateProps {
                target: NodeAddress::SourceSpan(span),
                props: vec![BlueprintEntry {
                    name: Some("value".into()),
                    value: PropExpr::Literal(UiValue::Str("edited".into())),
                    annotation: None,
                    span: prop_span,
                }],
            }],
        )
        .unwrap();
    assert_eq!(tree.children(shell), &[id, native[0], native[1]]);
    assert_eq!(tree.kind(id), Some(&NodeKind::Text("edited".into())));
    assert_eq!(mounted.property_source(id, "value"), Some(prop_span));
    assert_eq!(mounted.property_source(id, "color"), Some(authored[1]));
    assert!(mounted.force_pseudo(&mut tree, &mut store, id, None));
    assert_eq!(mounted.property_source(id, "color"), Some(authored[0]));
    let remove = PatchOp::RemoveNode {
        target: key("shell"),
    };
    assert_eq!(
        stale
            .apply(
                &mut tree,
                &mut store,
                &mut mounted,
                &policy,
                [remove.clone()]
            )
            .unwrap_err()[0]
            .kind,
        ValidationKind::StaleDraft
    );
    draft
        .apply(&mut tree, &mut store, &mut mounted, &policy, [remove])
        .unwrap();
    assert!(tree.children(mounted.root()).is_empty());
    for child in native {
        assert!(tree.kind(child).is_none());
    }
}

#[test]
fn successful_style_and_state_edits_stay_within_their_mount() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    let peer = MountId("ai.peer".into());
    policy.allow_namespace(peer.clone());
    let source = parse_blueprint_with_file_id(
        r#"
        @fret(1)

        state count: Int = 1
        computed total: Value = count
        style (text) {
            width: 10px
        }
        template Main {
            text &stable {
                value: total
            }
        }
    "#,
        17,
    )
    .unwrap();
    let mut draft = BlueprintDraft::new(source);
    let mut left = draft
        .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
        .unwrap();
    let right = draft
        .mount(&mut tree, &mut store, "Main", Some(peer), &policy)
        .unwrap();
    let [left_node, right_node] = [left.root(), right.root()].map(|root| tree.children(root)[0]);
    let style = parse_blueprint(
        r#"@fret(1)
style (text) { width: 24px }"#,
    )
    .unwrap()
    .declarations
    .remove(0);
    draft
        .apply(
            &mut tree,
            &mut store,
            &mut left,
            &policy,
            [
                state("count", UiValue::I64(8)),
                computed("total", "count * 2"),
                PatchOp::UpsertStyle { style },
            ],
        )
        .unwrap();
    assert_eq!(
        left.active_prop(&store, left_node, "width"),
        Some(UiValue::Length(Length::Px(24.0)))
    );
    assert_eq!(
        right.active_prop(&store, right_node, "width"),
        Some(UiValue::Length(Length::Px(10.0)))
    );
    assert_eq!(tree.kind(left_node), Some(&NodeKind::Text("16".into())));
    assert_eq!(tree.kind(right_node), Some(&NodeKind::Text("1".into())));
    assert_eq!(draft.source().declarations("style").count(), 1);
    assert_eq!(
        draft
            .source()
            .declarations("state")
            .next()
            .unwrap()
            .span
            .file_id,
        17
    );
}

#[test]
fn prop_edits_replace_aliases_and_clear_replaced_write_bindings() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let policy = policy();
    let mut mounted = mount(
        r#"
@fret(1)

state local: String = "original"
template Main {
    text_input {
        key: "field"
        label <=> local
        bg: #000000
    }
}
"#,
        &mut tree,
        &mut store,
        &policy,
    );
    let id = tree.children(mounted.root())[0];
    let value = UiValue::Str("probe".into());
    let path = store.find_path("mod.editor.local").unwrap();
    assert!(tree.edit_semantic_value(
        mounted.root(),
        id,
        fret_core::semantics::SemanticsActions::SET_VALUE,
        value.clone()
    ));
    let actions: Vec<_> = tree.drain_actions().collect();
    assert!(
        matches!(actions.as_slice(), [UiAction::SetPath { source, path: target,
        mode: EditMode::Absolute(actual), phase: EditPhase::Commit,
        source_kind: ChangeSource::Programmatic, surface, channel: None, .. }]
        if *source == id && *target == path && *surface == tree.surface_origin(mounted.root()) && *actual == value)
    );
    let edits = parse_blueprint(
        r#"
@fret(1)

template Main {
    text_input {
        value: "updated"
        background: #ff0000
    }
}
"#,
    )
    .unwrap();
    let mut draft = BlueprintDraft::from_mounted(&mounted);
    draft
        .apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &policy,
            [PatchOp::UpdateProps {
                target: key("field"),
                props: edits.declarations[0].children[0].entries.to_vec(),
            }],
        )
        .unwrap();
    assert_eq!(canonical_property("text_input", "bind:label"), "value");
    assert_eq!(canonical_property("box", "label"), "label");
    assert!(!tree.edit_semantic_value(
        mounted.root(),
        id,
        fret_core::semantics::SemanticsActions::SET_VALUE,
        value
    ));
    assert!(tree.drain_actions().next().is_none());
    assert_eq!(tree.kind(id), Some(&NodeKind::Text("updated".into())));
    assert_eq!(
        tree.style(id).unwrap().background,
        fret_render::Color::from_srgb8(255, 0, 0, 255)
    );
    let entries = &draft
        .source()
        .declarations("template")
        .next()
        .unwrap()
        .children[0]
        .entries;
    assert_eq!(entries.len(), 3);
}

#[test]
fn deterministic_random_stream_matches_state_model_after_each_batch() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let policy = policy();
    let mut mounted = mount(
        r#"
@fret(1)

state value: Int = 0
computed total: Value = value*2
template Main {
    text &stable {
        value: total
        width: 0px
    }
}
"#,
        &mut tree,
        &mut store,
        &policy,
    );
    let id = tree.children(mounted.root())[0];
    let span = mounted.source_span(id).unwrap();
    let path = store.find_path("mod.editor.value").unwrap();
    let mut draft = BlueprintDraft::from_mounted(&mounted);
    let mut seed = 369_u64;
    let mut model = 0;
    for _ in 0..160 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let value = ((seed >> 32) % 10_000) as i64;
        let cycle = seed.is_multiple_of(5);
        let before = draft.source().clone();
        let revision = store.revision(path);
        let result = draft.apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &policy,
            [
                state("value", UiValue::I64(value)),
                PatchOp::UpdateProps {
                    target: NodeAddress::SourceSpan(span),
                    props: vec![BlueprintEntry {
                        name: Some("width".into()),
                        value: PropExpr::Literal(UiValue::I64(value)),
                        annotation: None,
                        span,
                    }],
                },
                computed("total", if cycle { "total+1" } else { "value*2" }),
            ],
        );
        if cycle {
            assert_eq!(result.unwrap_err()[0].kind, ValidationKind::Blueprint);
            assert_eq!(draft.source(), &before);
            assert_eq!(store.revision(path), revision);
        } else {
            result.unwrap();
            model = value;
        }
        assert_eq!(store.get(path), Some(&UiValue::I64(model)));
        assert_eq!(
            mounted.active_prop(&store, id, "width"),
            Some(UiValue::I64(model))
        );
        assert_eq!(tree.children(mounted.root()), &[id]);
        assert_eq!(
            tree.kind(id),
            Some(&NodeKind::Text((model * 2).to_string().into()))
        );
    }
}

#[test]
fn empty_themes_do_not_multiply_interned_token_paths() {
    use std::fmt::Write;
    let mut source = String::from("@fret(1)\n@tokens {\n");
    for i in 0..1_000 {
        writeln!(source, "    t{i}: {i};").unwrap();
    }
    source.push_str("}\n");
    for i in 0..1_000 {
        writeln!(source, "theme t{i} {{ }}").unwrap();
    }
    source.push_str(r#"template Main { text @theme(apply: t999) { value: $(t998) } }"#);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let before = store.path("probe.before");
    let mounted = mount(&source, &mut tree, &mut store, &policy());
    let after = store.path("probe.after");
    assert_eq!(
        tree.kind(tree.children(mounted.root())[0]),
        Some(&NodeKind::Text("998".into()))
    );
    assert!(
        after.0 - before.0 <= 1_008,
        "{} interned paths",
        after.0 - before.0
    );
}

#[test]
fn an_uncalled_decoy_cannot_hide_entry_point_reads_or_writes() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    for (binding, kind) in [
        (":", ValidationKind::ReadPath),
        ("<=>", ValidationKind::WritePath),
    ] {
        let source = format!(
            r#"
@fret(1)

extern host_secret: String = "secret.field"
template Main {{
    param shadow: String = "0"
    if (false) {{
        text_input {{
            value {binding} host_secret
        }}
    }}
}}
template Decoy {{
    Main(shadow: "0")
}}
        "#
        );
        let document = parse_blueprint(&source).unwrap();
        let manifest = document.extract_manifest().unwrap();
        assert!(
            manifest
                .read_paths
                .iter()
                .any(|entry| entry.name == "secret.field")
        );
        if binding == "<=>" {
            assert!(
                manifest
                    .write_paths
                    .iter()
                    .any(|entry| entry.name == "secret.field")
            );
        }
        let mut policy = policy();
        if binding == "<=>" {
            policy.allow_read("secret.field");
        }
        let draft = BlueprintDraft::new(document);
        assert_eq!(
            draft
                .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
                .unwrap_err()[0]
                .kind,
            kind
        );
        assert!(tree.is_empty());
        assert!(store.find_path("secret.field").is_none());
    }
}

#[test]
fn edge_cascade_accounts_for_shorthand_fanout_and_nested_operations() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    policy.allow_read("pad");
    policy.limits.max_bindings = 5;
    let draft = BlueprintDraft::new(
        parse_blueprint(
            r#"@fret(1)
template Main { box { padding: pad } }"#,
        )
        .unwrap(),
    );
    assert_eq!(
        draft
            .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
            .unwrap_err()[0]
            .kind,
        ValidationKind::Limit(SandboxLimit::Bindings)
    );
    policy.limits.max_bindings = 16_000;
    policy.limits.max_nodes = 8_000;
    let source = format!(
        "@fret(1)\nstyle (box) {{ {} }} template Main {{ box; }}",
        "margin-start: pad;".repeat(2_000)
    );
    let draft = BlueprintDraft::new(parse_blueprint(&source).unwrap());
    assert!(matches!(
        draft
            .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
            .unwrap_err()[0]
            .kind,
        ValidationKind::Limit(SandboxLimit::Depth | SandboxLimit::ExprOps)
    ));
    assert!(tree.is_empty());
}

#[test]
fn granted_texture_uris_need_only_asset_permission() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    policy.allow_asset("art/icon.png");
    let texture = store.key::<TextureId>("$asset::art/icon.png");
    let _ = store.set_typed(texture, TextureId(19));
    let mounted = mount(
        r#"@fret(1)
template Main { sprite { atlas: "art/icon.png" } }"#,
        &mut tree,
        &mut store,
        &policy,
    );
    let id = tree.children(mounted.root())[0];
    assert!(matches!(
        tree.kind(id),
        Some(NodeKind::Sprite {
            texture: TextureId(19),
            ..
        })
    ));
}

#[test]
fn an_asset_grant_does_not_grant_a_same_named_action() {
    let source = parse_blueprint(
        r#"@fret(1)
action accept(String) = "accept"
template Main {
    button { on click => emit accept("ready") }
    sprite { atlas: "accept" }
}"#,
    )
    .unwrap();
    let mut policy = policy();
    policy.allow_asset("accept");
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let draft = BlueprintDraft::new(source);
    assert_eq!(
        draft
            .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
            .unwrap_err()[0]
            .kind,
        ValidationKind::Action
    );
    policy.allow_action(
        "mod.editor.accept",
        ActionPermission {
            confirmation: Some("Apply changes?".into()),
        },
    );
    let mut mounted = draft
        .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
        .unwrap();
    let button = tree.children(mounted.root())[0];
    assert!(tree.trigger(
        button,
        &fret_core::EventKind::Click,
        ChangeSource::Programmatic
    ));
    confirm_pending_action(&mut tree, &mut store, &mut mounted, "Apply changes?", false);
    assert!(
        store
            .publish_frame(&mut tree, [&mut mounted])
            .unwrap()
            .actions
            .is_empty()
    );
    assert!(tree.trigger(
        button,
        &fret_core::EventKind::Click,
        ChangeSource::Programmatic
    ));
    confirm_pending_action(&mut tree, &mut store, &mut mounted, "Apply changes?", true);
    let batch = store.publish_frame(&mut tree, [&mut mounted]).unwrap();
    let [action] = batch.actions.as_slice() else {
        panic!("expected one trigger");
    };
    assert!(
        matches!(action.action, UiAction::Trigger { source, action, payload: Some(ref payload), .. }
            if source == button && store.action_interner().resolve(action) == Some("mod.editor.accept")
            && payload.as_str() == Some("ready"))
    );
}

#[test]
fn action_routing_rejects_oversized_strings_from_sandboxed_editors() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("host.label");
    let mut policy = policy();
    policy.allow_read("host.label");
    policy.allow_write("host.label");
    policy.limits.max_string_bytes = 48;
    let mounted = mount(
        r#"@fret(1)
template Main { text_input { value <=> host.label } }"#,
        &mut tree,
        &mut store,
        &policy,
    );
    let source = tree.children(mounted.root())[0];
    for (size, allowed) in [(48, true), (49, false)] {
        let action = UiAction::SetPath {
            source,
            surface: tree.surface_origin(mounted.root()),
            seat: fret_core::SeatId::PRIMARY,
            tx: fret_core::TransactionId(1),
            channel: None,
            path,
            mode: EditMode::Absolute(UiValue::Str("x".repeat(size).into())),
            reason: fret_core::ChangeReason::Programmatic,
            phase: EditPhase::Commit,
            source_kind: ChangeSource::Programmatic,
        };
        tree.emit_action(action);
        assert_eq!(
            !store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty(),
            allowed
        );
    }
}

#[test]
fn a_literal_winner_revokes_the_sandbox_write_target() {
    use fret_core::semantics::SemanticsActions;

    for (name, declaration) in [
        ("draft", r#"state draft: String = "original""#),
        ("host.draft", ""),
    ] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut policy = policy();
        policy.allow_read("host.draft");
        policy.allow_write("host.draft");
        policy.limits.max_string_bytes = 24;
        let source = format!(
            "@fret(1)\n{declaration}\ntemplate Main {{ text_input {{ value <=> {name} }} }}"
        );
        let mut mounted = mount(&source, &mut tree, &mut store, &policy);
        let host = name == "host.draft";
        let path = store.path(if host { name } else { "mod.editor.draft" });
        let input = tree.children(mounted.root())[0];
        assert!(mounted.write_binding(input, "value").is_some());
        let target = NodeAddress::SourceSpan(mounted.source_span(input).unwrap());
        BlueprintDraft::from_mounted(&mounted)
            .apply(
                &mut tree,
                &mut store,
                &mut mounted,
                &policy,
                [PatchOp::UpdateProps {
                    target,
                    props: element(r#"text_input { value: "static" }"#)
                        .entries
                        .to_vec(),
                }],
            )
            .unwrap();
        assert_eq!(tree.kind(input), Some(&NodeKind::Text("static".into())));
        assert!(mounted.write_binding(input, "value").is_none());
        assert!(!tree.edit_semantic_value(
            mounted.root(),
            input,
            SemanticsActions::SET_VALUE,
            "change".into()
        ));
        assert!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        assert_eq!(
            store.get(path).and_then(UiValue::as_str),
            (!host).then_some("original")
        );
    }
}

#[test]
fn system_theme_registration_is_rejected_in_untrusted_mounts() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = r#"
        @fret(1)

        theme night @theme(palette: "dark") {
            @tokens {
                accent: #ffffff
            }
        }
        template Main {
            box &root
        }
    "#;
    let errors = BlueprintDraft::new(parse_blueprint(source).unwrap())
        .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy())
        .unwrap_err();
    assert_eq!(errors[0].kind, ValidationKind::Blueprint);
    assert!(
        errors[0]
            .message
            .contains("system theme selection is host-owned")
    );
    assert!(tree.is_empty());
}

#[test]
fn an_unmounted_blueprint_cannot_reclaim_its_namespace_or_recreate_its_tree() {
    use fret_data::store::FlushStats;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let policy = policy();
    let source = r#"
        @fret(1)

        state ready: Bool = true
        computed visible: Value = ready == true
        @tokens {
            show: true
        }
        theme alternate {
            @tokens {
                show: false
            }
        }
        template Main {
            if (ready) {
                text {
                    value: "state"
                }
            }
            if (visible) {
                text {
                    value: "computed"
                }
            }
            if ($(show)) {
                text {
                    value: "token"
                }
            }
        }
    "#;
    let mut mounted = mount_tracking_changes(source, &mut tree, &mut store, &policy);
    assert_eq!(tree.children(mounted.root()).len(), 3);
    mounted.take_delta(&mut store);
    let mut draft = BlueprintDraft::from_mounted(&mounted);
    assert!(mounted.unmount(&mut tree, &mut store).removed.len() >= 3);
    assert!(tree.is_empty());
    assert_eq!(
        mounted.flush(&mut tree, &mut store).unwrap(),
        FlushStats::default()
    );
    assert!(tree.is_empty());
    assert!(
        mounted
            .set_themes(&mut tree, &mut store, ["alternate".into()])
            .is_err()
    );
    assert!(
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mounted,
            parse_blueprint(source).unwrap()
        )
        .is_err()
    );
    let issue = draft
        .apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &policy,
            [state("ready", UiValue::Bool(false))],
        )
        .unwrap_err();
    assert_eq!(issue[0].kind, ValidationKind::Unmounted);
    assert_eq!(draft.source(), &parse_blueprint(source).unwrap());
    assert!(tree.is_empty());

    let fresh = mount(source, &mut tree, &mut store, &policy);
    let live = tree.children(fresh.root()).to_vec();
    assert_eq!(live.len(), 3);
    assert_eq!(
        mounted.flush(&mut tree, &mut store).unwrap(),
        FlushStats::default()
    );
    assert_eq!(tree.children(fresh.root()), live);
    assert_eq!(mounted.take_delta(&mut store), MountDelta::default());
}

#[test]
fn draft_mount_without_tracking_unmounts_without_a_delta() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(
        r#"@fret(1)
template Main { box }"#,
        &mut tree,
        &mut store,
        &policy(),
    );
    assert_eq!(tree.children(mounted.root()).len(), 1);
    assert_eq!(mounted.take_delta(&mut store), MountDelta::default());
    assert_eq!(
        mounted.unmount(&mut tree, &mut store),
        MountDelta::default()
    );
    assert!(tree.is_empty());
}

#[test]
fn nested_strings_are_bounded_in_action_queue_and_direct_store_routing() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    policy.limits.max_string_bytes = 32;
    policy.allow_read("host.edit");
    policy.allow_write("host.edit");
    let path = store.path("host.edit");
    let mounted = mount(
        r#"@fret(1)
template Main { box &sender }"#,
        &mut tree,
        &mut store,
        &policy,
    );
    let source = tree.children(mounted.root())[0];
    for (bytes, value_is_long) in [(32, false), (33, false), (33, true)] {
        let long = "x".repeat(bytes);
        let (key, value) = if value_is_long {
            (
                "entry".into(),
                UiValue::List([UiValue::Str(long.into())].into()),
            )
        } else {
            (long.into(), UiValue::Bool(true))
        };
        let action = UiAction::SetPath {
            source,
            surface: tree.surface_origin(mounted.root()),
            seat: fret_core::SeatId::PRIMARY,
            tx: fret_core::TransactionId(1),
            channel: None,
            path,
            mode: EditMode::Absolute(UiValue::List(
                [UiValue::Object(
                    std::collections::BTreeMap::from([(key, value)]).into(),
                )]
                .into(),
            )),
            reason: fret_core::ChangeReason::Programmatic,
            phase: EditPhase::Commit,
            source_kind: ChangeSource::Programmatic,
        };
        assert_eq!(tree.try_emit_action(action), bytes == 32);
        assert_eq!(
            store.publish_frame(&mut tree, []).unwrap().actions.len(),
            usize::from(bytes == 32)
        );
    }
}

#[test]
fn sandbox_allows_template_node_cue_and_transition_directives() {
    let source = r#"@fret(1)
template Main {
    box {
        @cue(click, "ui/click", haptic: "light")
        @transition(bg, 120ms, "ease-out")
        text("Ready")
    }
}"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    policy.allow_asset("ui/click");
    let mounted = mount(source, &mut tree, &mut store, &policy);
    assert_eq!(tree.children(mounted.root()).len(), 1);
}

#[test]
fn sandbox_mounts_virtual_adapter_loops_while_rejecting_host_slot() {
    use fret_data::patch::{
        CustomTagSpec, MountOptions, VirtualAdapterSnapshot, VirtualAdapters, VirtualRowSize,
    };
    use fret_data::schema::{AdapterDescriptor, AdapterTopology, TagDescriptor};

    fn trace_descriptor() -> TagDescriptor {
        let mut descriptor =
            CustomTagSpec::new("unused", &[]).descriptor("sandbox", 1, "sandbox.virtual");
        descriptor.key = "trace_viewport".into();
        descriptor.adapters.push(AdapterDescriptor {
            id: "rows".into(),
            viewport: "root".into(),
            topology: AdapterTopology::Fixed,
            capacity: 4,
            dimensions: 1,
            row_type: Some("String".into()),
            cell_type: None,
            writable_fields: Default::default(),
            reset: "sandbox.reset".into(),
            lease: "sandbox.lease".into(),
        });
        descriptor
    }

    let tags = [CustomTagSpec::new("trace_viewport", &[])
        .with_sandbox_tag(SandboxTags::BOX)
        .with_authoring_descriptor(trace_descriptor)];
    let source = r#"@fret(1)
template Main {
    box &viewport {
        key: "viewport"
        for row, idx @virtual(adapter: "rows", capacity: 4, overscan: 1) {
            text(f"{idx}: {row}")
        }
    }
}"#;
    let mut adapters = VirtualAdapters::default();
    adapters
        .insert(
            "rows",
            VirtualAdapterSnapshot::new(
                1,
                1,
                ["A", "B", "C", "D"]
                    .into_iter()
                    .enumerate()
                    .map(|(i, label)| (fret_data::ValueKey::U64(i as u64), UiValue::from(label)))
                    .collect(),
                0..2,
                VirtualRowSize::Fixed(24.0),
            )
            .unwrap(),
        )
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = BlueprintDraft::new(parse_blueprint(source).unwrap())
        .mount_with_tags(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                namespace: Some(namespace()),
                virtual_adapters: Some(adapters),
                ..Default::default()
            },
            &policy(),
            &tags,
        )
        .unwrap();
    let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
    assert_eq!(tree.children(viewport).len(), 3);

    let forbidden = r#"@fret(1)
template Main {
    host_slot { key: "content" }
}"#;
    let issues = BlueprintDraft::new(parse_blueprint(forbidden).unwrap())
        .mount_with_tags(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                namespace: Some(namespace()),
                ..Default::default()
            },
            &policy(),
            &tags,
        )
        .unwrap_err();
    assert_eq!(issues[0].kind, ValidationKind::Tag);
}

#[test]
fn tokens_and_unreachable_imported_templates_do_not_consume_node_budget() {
    use fret_data::asset::{
        AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint_with_policy,
    };

    let mut token_lines = String::from("@fret(1)\n@tokens {\n");
    for i in 0..120 {
        token_lines.push_str(&format!("    export palette.c{i}: Color = #112233\n"));
    }
    token_lines.push_str("}\n");

    let mut huge_boxes = String::new();
    for i in 0..80 {
        huge_boxes.push_str(&format!(
            "        box &b{i} {{ width: 4px; height: 4px }}\n"
        ));
    }
    let lib_source = format!(
        r#"@fret(1)
export template Small {{
    box {{ width: 12px; height: 12px }}
}}
export template HugeUnused {{
    col {{
{huge_boxes}        host_slot {{ id: "forbidden" }}
    }}
}}
"#
    );

    let main_ok = r#"@fret(1)
import { Small } from "lib.fret"
import "tokens.fret" as tok

template Main {
    col {
        bg: $(tok::palette.c0)
        Small
    }
}
"#;

    let main_calls_huge = r#"@fret(1)
import { HugeUnused } from "lib.fret"
import "tokens.fret" as tok

template Main {
    col {
        bg: $(tok::palette.c0)
        HugeUnused
    }
}
"#;

    let mut policy = policy();
    policy.limits.max_nodes = 40;
    policy.allow_asset("main.fret");
    policy.allow_asset("lib.fret");
    policy.allow_asset("tokens.fret");

    let load = |main_code: &str| {
        let mut provider = MemoryAssetProvider::default();
        provider
            .insert("main.fret", AssetBytes::Shared(main_code.as_bytes().into()))
            .unwrap();
        provider
            .insert("lib.fret", AssetBytes::Shared(lib_source.as_bytes().into()))
            .unwrap();
        provider
            .insert(
                "tokens.fret",
                AssetBytes::Shared(token_lines.as_bytes().into()),
            )
            .unwrap();
        let uri = AssetUri::new("main.fret").unwrap();
        match load_blueprint_with_policy(&mut provider, &uri, &policy).unwrap() {
            LoadOutcome::Ready(bp) => bp,
            _ => panic!("expected synchronous load"),
        }
    };

    // Mounting Main with 120 tokens + 80-node unreachable imported HugeUnused succeeds within max_nodes = 40.
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = BlueprintDraft::new(load(main_ok))
        .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
        .expect("tokens and unreachable imported templates must not consume node budget");
    assert_eq!(tree.children(mounted.root()).len(), 1);

    // Calling HugeUnused makes it reachable, so sandbox rejects it immediately.
    let mut tree2 = UiTree::new();
    let mut store2 = DataStore::new();
    let issues = BlueprintDraft::new(load(main_calls_huge))
        .mount(&mut tree2, &mut store2, "Main", Some(namespace()), &policy)
        .unwrap_err();
    assert!(
        matches!(
            issues[0].kind,
            ValidationKind::Limit(SandboxLimit::Nodes) | ValidationKind::Tag
        ),
        "unexpected issue: {:?}",
        issues[0]
    );

    // Unused template authored in the entry file itself (file_id == 0) is still strictly bounded.
    let main_local_unused = format!(
        "@fret(1)\ntemplate Main {{ box }}\ntemplate LocalUnused {{ col {{\n{huge_boxes}    }} }}\n"
    );
    let mut tree3 = UiTree::new();
    let mut store3 = DataStore::new();
    let local_issues = BlueprintDraft::new(parse_blueprint(&main_local_unused).unwrap())
        .mount(&mut tree3, &mut store3, "Main", Some(namespace()), &policy)
        .unwrap_err();
    assert_eq!(
        local_issues[0].kind,
        ValidationKind::Limit(SandboxLimit::Nodes)
    );
}

#[test]
fn tightened_sandbox_monotonically_intersects_attribute_owners_and_gpu_surface() {
    use fret_data::{GpuSurfaceBounds, PatchOp};
    use std::num::NonZeroU32;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut base = policy();
    base.limits.max_attribute_owners = 4;
    base.gpu_surface = None;
    let source = r#"
@fret(1)
@style-facts { mood: String }
template Main {
    col {
        key: "root"
        box @fact(mood, "calm") { key: "a" }
    }
}
"#;
    let mut draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
    let mut mounted = draft
        .mount(&mut tree, &mut store, "Main", Some(namespace()), &base)
        .unwrap();

    // Passing a policy with gpu_surface = Some(...) during apply must NOT grant offscreen layers
    // to a sandbox that was mounted with gpu_surface = None.
    let mut escalate = base.clone();
    escalate.gpu_surface = Some(GpuSurfaceBounds {
        attachment_extent: [500, 500],
        max_scale: 2.0,
        max_samples_per_pixel: NonZeroU32::MIN,
    });
    let err = draft
        .apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &escalate,
            [PatchOp::UpdateProps {
                target: NodeAddress::Key("a".into()),
                props: vec![BlueprintEntry {
                    name: Some("isolate-layer".into()),
                    value: PropExpr::Literal(UiValue::Bool(true)),
                    annotation: None,
                    span: SourceSpan::default(),
                }],
            }],
        )
        .unwrap_err();
    assert_eq!(err[0].kind, ValidationKind::GpuBoundsUnproved);

    // Lowering max_attribute_owners on apply must be enforced monotonically.
    let mut tighter = base.clone();
    tighter.limits.max_attribute_owners = 0;
    let err = draft
        .apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &tighter,
            [PatchOp::UpdateProps {
                target: NodeAddress::Key("a".into()),
                props: vec![BlueprintEntry {
                    name: Some("opacity".into()),
                    value: PropExpr::Literal(UiValue::F64(0.5)),
                    annotation: None,
                    span: SourceSpan::default(),
                }],
            }],
        )
        .unwrap_err();
    assert_eq!(
        err[0].kind,
        ValidationKind::Limit(SandboxLimit::AttributeOwners)
    );
}

#[test]
fn metadata_declarations_enforce_upper_bound_against_token_flood() {
    let mut tokens = String::from("@fret(1)\n@tokens {\n");
    for i in 0..17_000 {
        tokens.push_str(&format!("    t{i}: 1\n"));
    }
    tokens.push_str("}\ntemplate Main { box }\n");
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut policy = policy();
    policy.limits.max_nodes = 16;
    let draft = BlueprintDraft::new(parse_blueprint(&tokens).unwrap());
    let err = draft
        .mount(&mut tree, &mut store, "Main", Some(namespace()), &policy)
        .unwrap_err();
    assert_eq!(err[0].kind, ValidationKind::Limit(SandboxLimit::Nodes));
}

#[test]
fn mount_profile_tightened_is_monotonic_and_never_weakens_sandbox_to_trusted() {
    use fret_data::{GpuSurfaceBounds, MountProfile};
    use std::num::NonZeroU32;

    let trusted = MountProfile::trusted();
    assert!(trusted.is_trusted());
    assert!(trusted.sandbox_policy().is_none());
    assert!(trusted.tightened(&MountProfile::Trusted).is_trusted());

    // Passing SandboxPolicy::trusted() into MountProfile::sandboxed must STILL force sandboxed mode.
    let forced = MountProfile::sandboxed(SandboxPolicy::trusted());
    assert!(!forced.is_trusted());
    assert!(forced.sandbox_policy().is_some());

    let mut p1 = policy();
    p1.limits.max_nodes = 100;
    p1.limits.max_attribute_owners = 16;
    p1.gpu_surface = Some(GpuSurfaceBounds {
        attachment_extent: [1280, 720],
        max_scale: 1.5,
        max_samples_per_pixel: NonZeroU32::new(2).unwrap(),
    });
    let s1 = MountProfile::sandboxed(p1.clone());

    // Trusted -> Sandboxed tightens; Sandboxed -> Trusted NEVER weakens.
    assert!(!trusted.tightened(&s1).is_trusted());
    let still_sandboxed = s1.tightened(&trusted);
    assert!(!still_sandboxed.is_trusted());
    assert_eq!(
        still_sandboxed.sandbox_policy().unwrap().limits.max_nodes,
        100
    );

    // Sandboxed intersect Sandboxed narrows limits and widens worst-case gpu_surface envelope.
    let mut p2 = policy();
    p2.limits.max_nodes = 250;
    p2.limits.max_attribute_owners = 8;
    p2.gpu_surface = Some(GpuSurfaceBounds {
        attachment_extent: [1920, 600],
        max_scale: 2.0,
        max_samples_per_pixel: NonZeroU32::new(4).unwrap(),
    });
    let s2 = MountProfile::sandboxed(p2);
    let combined = s1.tightened(&s2);
    let combined_policy = combined.sandbox_policy().unwrap();
    assert_eq!(combined_policy.limits.max_nodes, 100);
    assert_eq!(combined_policy.limits.max_attribute_owners, 8);
    let bounds = combined_policy.gpu_surface.unwrap();
    assert_eq!(bounds.attachment_extent, [1920, 720]);
    assert_eq!(bounds.max_scale, 2.0);
    assert_eq!(bounds.max_samples_per_pixel, NonZeroU32::new(4).unwrap());

    // Unproved gpu_surface (None) stays None even when combined with Some(_).
    let mut unproved = policy();
    unproved.gpu_surface = None;
    let s_unproved = MountProfile::sandboxed(unproved);
    assert!(
        s_unproved
            .tightened(&s1)
            .sandbox_policy()
            .unwrap()
            .gpu_surface
            .is_none()
    );
}

#[test]
fn same_ui_tree_mounts_trusted_first_party_and_sandboxed_mod_side_by_side() {
    use fret_data::MountProfile;
    use std::sync::Arc;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let first_party_src = r#"
        @fret(1)
        template FirstParty {
            box {
                host_slot { key: "mod_host" }
                text("Trusted HUD")
            }
        }
    "#;
    let mod_src = r#"
        @fret(1)
        template ModPanel {
            box {
                key: "panel"
                text("Community Mod")
            }
        }
    "#;

    let first_party_draft = BlueprintDraft::new(parse_blueprint(first_party_src).unwrap());
    let first_party = first_party_draft
        .mount_with_profile(
            &mut tree,
            &mut store,
            "FirstParty",
            MountOptions::default(),
            &MountProfile::Trusted,
            &[],
        )
        .unwrap();
    assert!(first_party.mount_profile().is_trusted());
    assert!(first_party.sandbox_policy().is_none());

    let mod_policy = policy();
    let mut mod_draft = BlueprintDraft::new(parse_blueprint(mod_src).unwrap());
    let mut mod_mount = mod_draft
        .mount_with_profile(
            &mut tree,
            &mut store,
            "ModPanel",
            MountOptions {
                namespace: Some(namespace()),
                ..MountOptions::default()
            },
            &MountProfile::sandboxed(mod_policy),
            &[],
        )
        .unwrap();
    assert!(!mod_mount.mount_profile().is_trusted());
    assert!(mod_mount.sandbox_policy().is_some());

    // Applying with MountProfile::Trusted on a sandboxed mod MUST NOT disable sandbox tag checks.
    let err = mod_draft
        .apply_with_profile(
            &mut tree,
            &mut store,
            &mut mod_mount,
            &MountProfile::Trusted,
            [PatchOp::UpsertNode {
                parent: NodeAddress::Key("panel".into()),
                node: BlueprintNode {
                    tag: "host_slot".into(),
                    entries: Arc::from([BlueprintEntry {
                        name: Some("key".into()),
                        value: PropExpr::Literal(UiValue::Str("escape".into())),
                        annotation: None,
                        span: SourceSpan::default(),
                    }]),
                    children: Vec::new(),
                    span: SourceSpan::default(),
                    exported: false,
                    has_block: false,
                },
            }],
        )
        .unwrap_err();
    assert_eq!(err[0].kind, ValidationKind::Tag);
}
