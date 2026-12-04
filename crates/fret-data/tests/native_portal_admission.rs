use fret_core::behaviors::{PortalClip, PortalModal};
use fret_core::layout::{LayoutPass, RootSizing, ViewportMetrics};
use fret_core::{ActionId, ChangeSource, EventKind, SeatId, UiAction, UiTree, UiValue};
use fret_data::patch::{
    CustomTagSpec, MountOptions, mount_blueprint, mount_blueprint_with_tags, patch_blueprint,
};
use fret_data::schema::{ControlPortSpec, DirectiveDescriptor, PortKind, PortPhase, TagDescriptor};
use fret_data::{DataStore, parse_native_blueprint};
use fret_render::Rect;

const PANEL: &str = r#"@fret(1)
template Main {
    box &panel @portal-host(modal: local, space: local, clip: panel) {
        key: "panel"
        width: 100px
        height: 70px
        box &canvas { key: "canvas"; width: 90px; height: 60px; }
    }
    box &plain @portal(to: &panel) { key: "plain"; width: 10px; height: 10px; }
    box &overlay @portal(to: &panel) @anchor-to("canvas-hit") {
        key: "overlay"
        width: 15px
        height: 10px
    }
}
"#;

#[test]
fn local_portal_and_registered_domain_hit_publish_on_the_mount_surface() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_native_blueprint(PANEL).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let layout = |tree: &mut UiTree| {
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([200.0, 150.0]))
                .for_root(root, RootSizing::Surface),
        );
    };
    let panel = tree.find_by_key(root, "panel").unwrap();
    let canvas = tree.find_by_key(root, "canvas").unwrap();
    let plain = tree.find_by_key(root, "plain").unwrap();
    let overlay = tree.find_by_key(root, "overlay").unwrap();
    assert_eq!(tree.layer_surface(plain), Some(root));
    assert_eq!(tree.layer_surface(overlay), None);
    layout(&mut tree);
    let host = tree
        .capture_portal_host(root, panel, PortalClip::Panel, PortalModal::Local)
        .unwrap();
    let anchor = Rect::new(20.0, 12.0, 10.0, 8.0);
    let hit = tree
        .register_domain_hit(host, canvas, UiValue::U64(u64::MAX), 3, anchor)
        .unwrap();
    mount.set_portal_domain_hit("canvas-hit", Some(hit.hit()));
    mount.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree);
    assert_eq!(tree.layer_surface(overlay), Some(root));
    assert_eq!(tree.parent(overlay), Some(root));
    assert_eq!(
        tree.layer_placement(overlay).unwrap().bounds,
        Rect::new(20.0, 20.0, 15.0, 10.0)
    );
    let context = tree
        .layer_command_context(overlay, SeatId::PRIMARY)
        .unwrap();
    assert_eq!(context.target(), canvas);
    assert_eq!(context.domain_hit().unwrap().panel_rect(), Some(anchor));
    drop(hit);
    layout(&mut tree);
    assert_eq!(tree.layer_surface(overlay), None);
    assert_eq!(tree.layer_surface(plain), Some(root));
}

#[test]
fn native_domain_opener_captures_the_presentation_seat_and_reopens_on_rebind() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let opening_seat = SeatId(1);
    let next_seat = SeatId(2);
    let source = PANEL.replace("key: \"overlay\"", "key: \"overlay\"; layer: \"modal\"");
    let module = parse_native_blueprint(&source)
        .unwrap()
        .compile(&[])
        .unwrap();
    let mut mount = module
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                presentation_seat: opening_seat,
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([200.0, 150.0])).for_root(root, RootSizing::Surface),
    );
    let panel = tree.find_by_key(root, "panel").unwrap();
    let canvas = tree.find_by_key(root, "canvas").unwrap();
    let overlay = tree.find_by_key(root, "overlay").unwrap();
    let host = tree
        .capture_portal_host(root, panel, PortalClip::Panel, PortalModal::Local)
        .unwrap();
    let anchor = Rect::new(20.0, 12.0, 10.0, 8.0);
    let key = UiValue::U64(u64::MAX);
    let registration = tree
        .register_domain_hit(host, canvas, key.clone(), 3, anchor)
        .unwrap();
    mount.set_portal_domain_hit("canvas-hit", Some(registration.hit()));
    mount.flush(&mut tree, &mut store).unwrap();
    let opening = tree
        .layer_command_context(overlay, opening_seat)
        .unwrap()
        .clone();
    assert!(opening.is_valid_in(&tree));
    assert_eq!(opening.seat(), opening_seat);
    assert_eq!(opening.target(), canvas);
    assert_eq!(
        opening.domain_hit().unwrap().target(),
        Some((key.clone(), 3))
    );
    assert_eq!(opening.domain_hit().unwrap().panel_rect(), Some(anchor));
    let primary = tree
        .layer_command_context(overlay, SeatId::PRIMARY)
        .unwrap();
    assert!(primary.is_valid_in(&tree));
    assert_eq!(primary.domain_hit(), opening.domain_hit());
    tree.set_click_action(overlay, Some(ActionId(1)));
    assert!(tree.trigger_for_seat(
        overlay,
        &EventKind::Click,
        ChangeSource::Programmatic,
        opening_seat,
    ));
    let Some(UiAction::Trigger {
        seat,
        command_context: Some(selected),
        ..
    }) = tree.drain_actions().next()
    else {
        panic!("expected a selection with its opener context");
    };
    assert_eq!(seat, opening_seat);
    assert_eq!(selected, opening);

    mount
        .set_presentation_seat(&tree, &mut store, next_seat)
        .unwrap();
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(!opening.is_valid_in(&tree));
    assert!(tree.layer_command_context(overlay, opening_seat).is_none());
    let rebound = tree
        .layer_command_context(overlay, next_seat)
        .unwrap()
        .clone();
    assert!(rebound.is_valid_in(&tree));
    assert_eq!(rebound.seat(), next_seat);
    assert_eq!(rebound.target(), canvas);
    assert_eq!(rebound.domain_hit().unwrap().target(), Some((key, 3)));
    assert_eq!(rebound.domain_hit().unwrap().panel_rect(), Some(anchor));
    tree.disconnect_gamepad_seat(next_seat);
    assert!(!rebound.is_valid_in(&tree));
    assert!(
        tree.layer_command_context(overlay, SeatId::PRIMARY)
            .unwrap()
            .is_valid_in(&tree)
    );
}

#[test]
fn candidate_rejects_non_hosts_and_distinguishes_the_two_cycles() {
    for (body, expected) in [
        (
            "box &panel; box @portal(to: &panel);",
            "must declare @portal-host",
        ),
        (
            "box &outer @portal(to: &panel) { box &panel @portal-host(space: local, clip: panel, modal: local); }",
            "cyclic portal presentation parents",
        ),
        (
            "box &panel @portal-host(space: local, clip: panel, modal: local); box &a @portal(to: &panel) @anchor-to(&b); box &b @portal(to: &panel) @anchor-to(&a);",
            "cyclic portal logical openers",
        ),
    ] {
        let source = format!("@fret(1)\ntemplate Main {{ {body} }}");
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let error = mount_blueprint(
            &mut tree,
            &mut store,
            parse_native_blueprint(&source).unwrap(),
            "Main",
            None,
        )
        .unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        assert!(tree.is_empty());
    }
}

#[test]
fn invalid_reload_preserves_the_opening_and_removing_a_parked_portal_restores_layout() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_native_blueprint(PANEL).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let plain = tree.find_by_key(root, "plain").unwrap();
    let overlay = tree.find_by_key(root, "overlay").unwrap();
    let invalid = PANEL.replace("@portal(to: &panel)", "@portal(to: &plain)");
    let error = patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_native_blueprint(&invalid).unwrap(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("must declare @portal-host"));
    assert_eq!(tree.layer_surface(plain), Some(root));
    assert_eq!(tree.layer_surface(overlay), None);

    let inline = PANEL.replace("@portal(to: &panel) @anchor-to(\"canvas-hit\")", "");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_native_blueprint(&inline).unwrap(),
    )
    .unwrap();
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([200.0, 150.0])).for_root(root, RootSizing::Surface),
    );
    assert_eq!(tree.find_by_key(root, "overlay"), Some(overlay));
    assert!(tree.is_available(overlay));
    assert_eq!(tree.local_bounds(overlay).unwrap().width, 15.0);
    assert_eq!(tree.layer_surface(plain), Some(root));
}

const PRESENCE: ControlPortSpec = ControlPortSpec {
    name: "open",
    kind: PortKind::Bool,
    phase: PortPhase::Presence,
    default_prop: Some("default-open"),
    request_action: Some("open-change"),
};
const PORTAL_PANEL: CustomTagSpec = CustomTagSpec::new("portal_panel", &[])
    .with_properties(&PRESENCE.value_properties())
    .with_control_metadata(&[PRESENCE], &[])
    .with_value_events(&[("open-change", "Bool")]);

fn portal_panel_descriptor() -> TagDescriptor {
    let mut descriptor = PORTAL_PANEL.descriptor("test", 1, "portal-panel");
    descriptor.directives.push(DirectiveDescriptor {
        key: "portal".into(),
        payload: "NodeRef".into(),
        owners: ["root".into()].into(),
        capabilities: Default::default(),
        dependencies: Default::default(),
    });
    descriptor
}

#[test]
fn descriptor_presence_parks_and_reopens_the_same_portal_without_a_layer_property() {
    let source = r#"@fret(1)
template Main {
    state shown: Bool = false
    box &panel @portal-host(space: local, clip: panel, modal: local);
    portal_panel &overlay @portal(to: &panel) { key: "overlay"; open: shown; }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint_with_tags(
        &mut tree,
        &mut store,
        parse_native_blueprint(source).unwrap(),
        "Main",
        None,
        &[PORTAL_PANEL.with_authoring_descriptor(portal_panel_descriptor)],
    )
    .unwrap();
    let root = mount.root();
    let overlay = tree.find_by_key(root, "overlay").unwrap();
    assert_eq!(tree.layer_surface(overlay), None);
    for (shown, surface) in [(true, Some(root)), (false, None), (true, Some(root))] {
        assert!(mount.set_local(&mut store, mount.root_instance(), "shown", shown.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.layer_surface(overlay), surface);
    }
}
