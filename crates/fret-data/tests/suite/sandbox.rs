use fret_compiler::{CompileOptions, CompileOutput, MemoryPackageFs, compile_package};
use fret_core::{ChangeSource, CommitPolicy, EditMode, EditPhase, UiTree, ValueEdit};
use fret_data::{
    BlueprintDraft, DataStore, MountId, PathPrivacy, SandboxPolicy,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint_with_policy},
    parse_blueprint,
    runtime::{BundleMountOptions, FretBundle, ModArchive, MountedBundle},
};
use fret_loader::{BundleRole, MountProfile};

const HOST: &str = r#"@fret(1)
extern public_title: String = "host.title"
extern readonly secret private_title: String = "host.secret"
action save() = "host.save"
export component Main() {
    col {
        text &editor(value <=> public_title)
        text &secret(private_title, w: 80dp, h: 20dp)
        row &card(opacity: 0.8) as export part card: Skin<Paint, Composite, Typography, Transform, Motion>
        row &private(opacity: 0.9) as part private: Skin<Paint>
    }
}
"#;

fn package(source: &str, target: &str) -> MemoryPackageFs {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", "[workspace]\nmembers = ['host', 'theme']\n");
    fs.insert_text("host/fret.toml", "[package]\nname = 'host'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[exports]\n'.' = 'src/main.fret'\n");
    fs.insert_text("host/src/main.fret", HOST);
    fs.insert_text("theme/fret.toml", format!("[package]\nname = 'theme'\nversion = '1.0.0'\nrole = 'mod'\nentry = 'src/main.fret'\n[mod]\ntarget = 'host'\ntarget_version = '{target}'\n"));
    fs.insert_text("theme/src/main.fret", format!("@fret(1)\n{source}"));
    fs
}

fn compile_mod(source: &str) -> CompileOutput {
    compile_package(
        &package(source, ">=1.0, <2.0"),
        "theme",
        None,
        &CompileOptions {
            pack_mod: true,
            ..Default::default()
        },
    )
}

fn archive(source: &str, profile: &MountProfile) -> ModArchive {
    let output = compile_mod(source);
    let bytes = output
        .fretpak
        .unwrap_or_else(|| panic!("{:#?}", output.diagnostics));
    ModArchive::from_fretpak(&bytes, profile).unwrap()
}

fn mount_host(tree: &mut UiTree, store: &mut DataStore, profile: MountProfile) -> MountedBundle {
    let title = store.path("host.title");
    let secret = store.path("host.secret");
    assert!(store.set(title, "Trusted HUD".into()));
    assert!(store.set(secret, "Private profile".into()));
    assert!(store.set_privacy(secret, PathPrivacy::Secret));
    let bundle = FretBundle::compile_package(
        &package("", ">=1.0, <2.0"),
        "host",
        None,
        &CompileOptions::default(),
    )
    .unwrap();
    bundle
        .mount(
            "Main",
            tree,
            store,
            BundleMountOptions {
                package: Some("host"),
                extern_paths: &[title, secret],
                actions: &["host.save"],
                profile,
                ..Default::default()
            },
        )
        .unwrap()
}

fn authoring_policy() -> SandboxPolicy {
    SandboxPolicy::for_mount(MountId("mod.editor".into()))
}

#[test]
fn app_and_mod_share_a_tree_with_separate_authority() {
    let profile = MountProfile::default();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut host = mount_host(&mut tree, &mut store, profile);
    let card = host.named_node("card").unwrap();
    let private = host.named_node("private").unwrap();
    let editor = host.named_node("editor").unwrap();
    let secret = host.named_node("secret").unwrap();
    let before = host.pool_watermark();
    let overlay = archive(
        "@mod override Main { part card { opacity: 0.35 } }",
        &profile,
    );
    assert_eq!(overlay.bundle().header().role, BundleRole::Mod);
    assert!(overlay.bundle().host_bus().is_none());
    let id = host
        .mount_mod(&overlay, &mut tree, &mut store)
        .unwrap()
        .id
        .unwrap();
    host.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(card).unwrap().opacity, 0.35);
    assert_eq!(tree.style(private).unwrap().opacity, 0.9);
    assert_eq!(tree.text_content(editor).unwrap().as_str(), "Trusted HUD");
    assert_eq!(tree.text_content(secret).unwrap().as_str(), "••••");
    assert!(
        store
            .public_value(store.find_path("host.secret").unwrap())
            .is_none()
    );
    assert!(tree.edit_bound_value(
        editor,
        "value",
        ValueEdit {
            mode: EditMode::Absolute("Local edit".into()),
            phase: EditPhase::Commit,
            trigger: CommitPolicy::Change,
            source_kind: ChangeSource::Keyboard,
        }
    ));
    assert_eq!(store.publish_frame(&mut tree, []).unwrap().actions.len(), 1);

    host.unmount_mod(id, &mut tree).unwrap();
    host.flush(&mut tree, &mut store).unwrap();
    assert_eq!(host.pool_watermark(), before);
    assert_eq!(host.named_node("card"), Some(card));
    assert_eq!(tree.style(card).unwrap().opacity, 0.8);
}

#[test]
fn mod_role_rejects_even_unreferenced_host_declarations() {
    for declaration in [
        "extern value: String = \"host.title\"",
        "extern readonly secret value: String = \"host.secret\"",
        "action send() = \"host.save\"",
        "state mood: Int = 1",
        "computed score: Int = 1",
        "context name: String = \"default\"",
        "component Unused() { row }",
        "component Unused() { host_slot(key: \"overlay\") }",
        "keymap Empty {}",
    ] {
        let output = compile_mod(&format!(
            "{declaration}\n@mod override Main {{ part card {{ opacity: 0.5 }} }}"
        ));
        assert!(output.fretpak.is_none(), "{declaration}");
        assert!(
            output.diagnostics.iter().any(|item| item.code == "E507"),
            "{declaration}: {:?}",
            output.diagnostics
        );
    }
}

#[test]
fn mod_cannot_attach_private_parts_or_request_ungranted_capabilities() {
    for (part, property) in [
        ("private", "opacity: 0.4"),
        ("card", "w: 32dp"),
        ("card", "a11y_hidden: true"),
        ("card", "hit: .none"),
    ] {
        let output = compile_mod(&format!(
            "@mod override Main {{ part {part} {{ {property} }} }}"
        ));
        assert!(output.fretpak.is_none(), "{part}: {property}");
        assert!(
            output.diagnostics.iter().any(|item| item.code == "E412"),
            "{:?}",
            output.diagnostics
        );
    }
}

#[test]
fn mod_motion_cannot_emit_host_events_or_cues() {
    for directive in [
        r#"@cue(haptic: "selection")"#,
        r#"@focus(scope: .trap)"#,
        r#"@animation(frames: pulse, track: "danger", duration: 100ms, reduced_motion: .keep)"#,
        r#"@animation(frames: pulse, track: "danger", duration: 100ms, iterations: .infinite)"#,
    ] {
        let output = compile_mod(&format!(
            r#"
keyframes pulse {{ from {{ opacity: 0.5 }} to {{ opacity: 0.8 }} }}
@mod override Main {{ part card {{ {directive} }} }}
"#
        ));
        assert!(output.fretpak.is_none(), "{directive}");
        assert!(!output.diagnostics.is_empty());
    }
    let output = compile_mod("keyframes pulse { to { opacity: 0.8; emit save() } }");
    assert!(output.fretpak.is_none());
    assert!(output.diagnostics.iter().any(|item| item.code == "E504"));
}

#[test]
fn mod_profile_rechecks_compositing_before_publishing() {
    let generous = MountProfile::default();
    let output = compile_mod("@mod override Main { part card { backdrop_blur: 12dp } }");
    let bytes = output
        .fretpak
        .unwrap_or_else(|| panic!("{:?}", output.diagnostics));
    let candidate = ModArchive::from_fretpak(&bytes, &generous).unwrap();
    let tight = MountProfile {
        max_mod_blur_radius_dp: 8.0,
        ..generous
    };
    assert!(ModArchive::from_fretpak(&bytes, &tight).is_err());
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut host = mount_host(&mut tree, &mut store, tight);
    let prior = archive(
        "@mod override Main { part card { opacity: 0.5 } }",
        &generous,
    );
    host.mount_mod(&prior, &mut tree, &mut store).unwrap();
    let before = host.pool_watermark();
    let card = host.named_node("card").unwrap();
    assert!(host.mount_mod(&candidate, &mut tree, &mut store).is_err());
    host.flush(&mut tree, &mut store).unwrap();
    assert_eq!(host.pool_watermark(), before);
    assert_eq!(tree.style(card).unwrap().opacity, 0.5);
    assert_eq!(tree.style(card).unwrap().backdrop_blur, 0.0);
}

#[test]
fn restricted_source_loader_enforces_path_boundaries_and_parse_limits() {
    const SOURCE: &[u8] = b"@fret(1)\nexport component Main() { col { row { text(\"hello\") } } }";
    let mut assets = MemoryAssetProvider::default();
    let page = AssetUri::new("pages/editor/main.fret").unwrap();
    let sibling = AssetUri::new("pages/editors/main.fret").unwrap();
    assets
        .insert(page.as_str(), AssetBytes::Static(SOURCE))
        .unwrap();
    assets
        .insert(sibling.as_str(), AssetBytes::Static(SOURCE))
        .unwrap();
    let mut policy = authoring_policy();
    policy.allow_asset_prefix("pages/editor/");
    assert!(matches!(
        load_blueprint_with_policy(&mut assets, &page, &policy).unwrap(),
        LoadOutcome::Ready(_)
    ));
    let denied = load_blueprint_with_policy(&mut assets, &sibling, &policy).unwrap_err();
    assert!(denied.message.contains(sibling.as_str()));
    policy.limits.max_depth = 2;
    let too_deep = load_blueprint_with_policy(&mut assets, &page, &policy).unwrap_err();
    assert!(too_deep.message.contains("depth"), "{too_deep}");
}

#[test]
fn restricted_source_mount_admits_the_app_entry_and_rejects_unknown_entries() {
    let source = parse_blueprint("@fret(1)\nexport component Main() { row &panel }").unwrap();
    let draft = BlueprintDraft::new(source);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let parent = tree.spawn(fret_core::NodeKind::Box, Default::default());
    let mut mount = draft
        .mount(
            &mut tree,
            &mut store,
            "Main",
            Some(MountId("mod.editor".into())),
            &authoring_policy(),
        )
        .unwrap();
    assert!(mount.named_node("panel").is_some());
    mount.unmount(&mut tree, &mut store);
    let error = draft
        .mount(
            &mut tree,
            &mut store,
            "Missing",
            Some(MountId("mod.editor".into())),
            &authoring_policy(),
        )
        .unwrap_err();
    assert!(
        error.iter().any(|issue| issue.message.contains("entry")),
        "{error:?}"
    );
    assert!(tree.children(parent).is_empty());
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

    let mut p1 = authoring_policy();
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
    let mut p2 = authoring_policy();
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
    let mut unproved = authoring_policy();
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
