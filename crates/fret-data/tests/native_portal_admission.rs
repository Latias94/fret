#![cfg(feature = "source")]

use fret_core::{
    ActionId, ChangeSource, EventKind, NodeKind, SeatId, UiAction, UiTree, UiValue,
    behaviors::{Layer, LayerKind, PlacementStatus, PortalClip, PortalModal},
    layout::{LayoutPass, RootSizing, ViewportMetrics},
};
#[cfg(feature = "hot-reload")]
use fret_data::patch::patch_blueprint;
use fret_data::{
    DataStore, parse_blueprint,
    patch::{MountOptions, mount_blueprint},
};
use fret_render::Rect;

const PANEL: &str = r#"@fret(1)
export component Main() {
    stack &panel(w: 100px, h: 70px, anchor: .top_start)
        @portal_host(modal: .local, space: .local, clip: .panel) {
        frame &canvas(w: 90px, h: 60px, anchor: .top_start)
    }
    frame &plain(w: 10px, h: 10px) @portal(to: &panel)
    frame &overlay(w: 15px, h: 10px)
}
"#;

fn layout(tree: &mut UiTree, root: fret_core::NodeId) {
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([200.0, 150.0])).for_root(root, RootSizing::Surface),
    );
}

#[test]
fn native_portal_uses_authored_blur_and_wheel_dismissal() {
    let source = r#"@fret(1)
extern readonly dismiss: Bool = "dismiss"
export component Main() {
    stack &panel(size: 100px) @portal_host(space: .local, clip: .panel, modal: .local) {
        frame &overlay(size: 16px, layer: .popover, dismiss_on_wheel: true) @portal(to: &panel) {
            when (dismiss) { dismiss_on_blur: true }
        }
    }
}
"#;
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let dismiss = store.path("dismiss");
    assert!(store.set(dismiss, false.into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let overlay = mount.named_node("overlay").unwrap();
    layout(&mut tree, mount.root());
    for blur in [true, false, true] {
        assert!(store.set(dismiss, blur.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        let layer = tree
            .surface_layers(mount.root())
            .find(|layer| layer.root == overlay)
            .unwrap();
        assert_eq!(layer.dismiss_on_blur, blur);
        assert!(layer.dismiss_on_wheel);
    }
}

#[test]
fn resident_portal_parks_with_its_conditional_anchor_and_reopens() {
    let program = parse_blueprint(
        r#"@fret(1)
extern readonly shown: Bool
export component Main() {
    stack &panel(w: 100px, h: 70px) @portal_host(modal: .local, space: .local, clip: .panel) {
        if shown { frame &anchor(w: 20px, h: 10px) }
    }
    frame &overlay(w: 15px, h: 10px) @portal(to: &panel) @anchor_to(&anchor)
}

"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let shown = store.path("shown");
    assert!(store.set(shown, true.into()));
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let root = mount.root();
    let overlay = mount.named_node("overlay").unwrap();
    layout(&mut tree, root);
    assert_eq!(tree.layer_surface(overlay), Some(root));
    assert!(store.set(shown, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(mount.named_node("anchor").is_none());
    assert_eq!(mount.named_node("overlay"), Some(overlay));
    assert_eq!(tree.layer_surface(overlay), None);
    assert!(store.set(shown, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(mount.named_node("anchor").is_some());
    assert_eq!(tree.layer_surface(overlay), Some(root));
}

#[test]
fn present_portal_parks_when_its_lexical_host_unmounts_and_resumes_on_remount() {
    let source = r#"@fret(1)
extern readonly shown: Bool
export component Main() {
    if shown {
        stack &panel(w: 100px, h: 70px) @portal_host(space: .local, clip: .panel, modal: .local)
    }
    frame &overlay(w: 15px, h: 10px) @portal(to: &panel)
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let shown = store.path("shown");
    assert!(store.set(shown, false.into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let overlay = mount.named_node("overlay").unwrap();
    assert!(!tree.is_available(overlay));
    assert_eq!(tree.opening_id(overlay), None);

    for _ in 0..2 {
        assert!(store.set(shown, true.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        let host = mount.named_node("panel").unwrap();
        assert_eq!(tree.portal_host(overlay).unwrap().panel(), host);
        let opening = tree.opening_id(overlay).unwrap();
        assert!(store.set(shown, false.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.kind(host), None);
        assert_eq!(mount.named_node("overlay"), Some(overlay));
        assert!(!tree.is_available(overlay));
        assert!(!tree.close_presentation(opening));
    }
}

#[test]
fn logical_portal_placements_project_all_sides_and_alignments() {
    use fret_core::behaviors::{PlacementAlign as Align, PlacementSide as Side};

    let cases = [
        ("top_start", Side::Above, Align::Start, [80.0, 50.0]),
        ("top", Side::Above, Align::Center, [95.0, 50.0]),
        ("top_end", Side::Above, Align::End, [110.0, 50.0]),
        ("bottom_start", Side::Below, Align::Start, [80.0, 90.0]),
        ("bottom", Side::Below, Align::Center, [95.0, 90.0]),
        ("bottom_end", Side::Below, Align::End, [110.0, 90.0]),
        ("start_top", Side::Left, Align::Start, [70.0, 60.0]),
        ("start", Side::Left, Align::Center, [70.0, 70.0]),
        ("start_bottom", Side::Left, Align::End, [70.0, 80.0]),
        ("end_top", Side::Right, Align::Start, [120.0, 60.0]),
        ("end", Side::Right, Align::Center, [120.0, 70.0]),
        ("end_bottom", Side::Right, Align::End, [120.0, 80.0]),
    ];
    let portals = cases.map(|(name, ..)| {
        format!(
            "frame &p_{name}(w: 10px, h: 10px) @portal(to: &panel) @anchor_to(&target, placement: .{name})"
        )
    });
    let source = format!(
        "@fret(1)\nexport component Main() {{
            stack &panel(w: 200px, h: 150px) @portal_host(space: .local, clip: .surface, modal: .local) {{
                frame &target(w: 40px, h: 30px, anchor: .top_start, offset_x: 80px, offset_y: 60px)
                {}
            }}
        }}",
        portals.join("\n")
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(&source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    layout(&mut tree, mount.root());
    for (name, side, align, [x, y]) in cases {
        let root = mount.named_node(&format!("p_{name}")).unwrap();
        let placed = tree.layer_placement(root).unwrap();
        assert_eq!(
            (placed.side, placed.align, placed.bounds),
            (side, align, Rect::new(x, y, 10.0, 10.0)),
            "{name}"
        );
    }
}

#[cfg(feature = "hot-reload")]
#[test]
fn open_portal_updates_placement_collision_and_anchor_in_place() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = r#"@fret(1)
export component Main() {
    stack &panel(w: 200px, h: 150px) @portal_host(space: .local, clip: .surface, modal: .local) {
        frame &first(w: 20px, h: 10px, anchor: .top_start, offset_x: 24px, offset_y: 40px)
        frame &second(w: 20px, h: 10px, anchor: .top_start, offset_x: 80px, offset_y: 4px)
        frame &overlay(w: 10px, h: 10px) @portal(to: &panel)
            @anchor_to(&first, placement: .bottom_start, collision: .none)
    }
}
"#;
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let overlay = mount.named_node("overlay").unwrap();
    let opening = tree.opening_id(overlay).unwrap();
    let updated = source.replace(
        "&first, placement: .bottom_start, collision: .none",
        "&second, placement: .top_end, collision: .flip",
    );
    layout(&mut tree, mount.root());
    assert_eq!(
        tree.layer_placement(overlay).unwrap().bounds,
        Rect::new(24.0, 50.0, 10.0, 10.0)
    );
    for (source, expected) in [
        (updated.as_str(), Rect::new(90.0, 14.0, 10.0, 10.0)),
        (source, Rect::new(24.0, 50.0, 10.0, 10.0)),
    ] {
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(source).unwrap(),
        )
        .unwrap();
        layout(&mut tree, mount.root());
        assert_eq!(tree.opening_id(overlay), Some(opening));
        assert_eq!(tree.layer_placement(overlay).unwrap().bounds, expected);
    }
}

#[test]
fn anchorless_portal_uses_the_host_queued_command_context() {
    let source = r#"@fret(1)
extern readonly shown: Bool
export component Main() {
    stack &host(w: 200px, h: 150px) @portal_host(space: .local, clip: .panel, modal: .local) {
        frame &opener(w: 20px, h: 10px)
        frame &menu(w: 40px, h: 20px, visible: shown) @portal(to: &host)
    }
}
"#;
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let shown = store.path("shown");
    assert!(store.set(shown, false.into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let menu = mount.named_node("menu").unwrap();
    let opener = mount.named_node("opener").unwrap();
    assert_eq!(tree.opening_id(menu), None);
    let captured = tree
        .capture_command_context(mount.root(), SeatId::PRIMARY, Some(opener))
        .unwrap();
    assert!(tree.set_next_layer_command_context(menu, std::sync::Arc::new(captured.clone())));

    assert!(store.set(shown, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let command = tree.layer_command_context(menu, SeatId::PRIMARY).unwrap();
    assert_eq!(command.target(), captured.target());
    assert_eq!(command.surface_origin(), captured.surface_origin());
    assert_eq!(command.route(), captured.route());
    assert!(command.is_valid_in(&tree));
    assert!(!tree.clear_next_command_opener(menu));
}

#[cfg(feature = "hot-reload")]
#[test]
fn authored_portal_leaves_replaced_openings_and_foreign_seats_in_control() {
    use fret_core::behaviors::{FloatingSpec, OpenPresentation, PlacementTarget};
    use fret_core::layout::AnchorPlacement;

    let source = r#"@fret(1)
export component Main() {
    stack &panel(w: 200px, h: 150px) @portal_host(space: .local, clip: .surface, modal: .local) {
        frame &anchor(w: 20px, h: 10px, anchor: .top_start, offset_x: 24px, offset_y: 40px)
        frame &overlay(w: 10px, h: 10px) @portal(to: &panel)
            @anchor_to(&anchor, placement: .bottom_start)
    }
}
"#;
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let anchor = mount.named_node("anchor").unwrap();
    let overlay = mount.named_node("overlay").unwrap();
    let authored = tree.opening_id(overlay).unwrap();
    let host = tree.portal_host(overlay).unwrap();
    let request = |tree: &UiTree, seat| {
        let mut request = OpenPresentation::portal_overlay(
            host,
            Layer::new(overlay, LayerKind::Persistent),
            tree.capture_presentation_seat(seat),
        );
        request.floating = Some(FloatingSpec::new(
            PlacementTarget::Anchor(anchor),
            AnchorPlacement::TopStart,
        ));
        request
    };
    let taken = tree
        .replace_presentation(authored, request(&tree, SeatId::PRIMARY))
        .unwrap();
    assert_ne!(taken, authored);
    layout(&mut tree, mount.root());
    let expected = Rect::new(24.0, 30.0, 10.0, 10.0);
    assert_eq!(tree.layer_placement(overlay).unwrap().bounds, expected);

    let revised = source.replace("placement: .bottom_start", "placement: .end_bottom");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&revised).unwrap(),
    )
    .unwrap();
    mount.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree, mount.root());
    assert_eq!(tree.opening_id(overlay), Some(taken));
    assert_eq!(tree.layer_placement(overlay).unwrap().bounds, expected);

    let other_seat = SeatId(8);
    let transferred = tree
        .replace_presentation(taken, request(&tree, other_seat))
        .unwrap();
    tree.retire_input_seat(SeatId::PRIMARY);
    mount.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree, mount.root());
    assert_eq!(tree.opening_id(overlay), Some(transferred));
    assert_eq!(
        tree.presentation_seat(overlay),
        Some(tree.seat_stamp(other_seat))
    );
    assert_eq!(tree.layer_placement(overlay).unwrap().bounds, expected);
}

#[test]
fn first_layout_hides_an_offscreen_anchor_and_clamp_tracks_it_on_layout_alone() {
    let source = r#"@fret(1)
export component Main() {
    stack &panel(w: 200px, h: 150px) @portal_host(space: .local, clip: .surface, modal: .local) {
        frame &anchor(w: 20px, h: 10px, anchor: .top_start, offset_x: 250px, offset_y: 55px)
        frame &hidden(w: 10px, h: 10px) @portal(to: &panel) @anchor_to(&anchor, offscreen: .hide)
        frame &clamped(w: 10px, h: 10px) @portal(to: &panel) @anchor_to(&anchor, offscreen: .clamp_rect)
    }
}
"#;
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let [anchor, hidden, clamped] =
        ["anchor", "hidden", "clamped"].map(|name| mount.named_node(name).unwrap());
    let opening = tree.opening_id(hidden).unwrap();
    layout(&mut tree, mount.root());
    assert_eq!(tree.placement_status(hidden), Some(PlacementStatus::Hidden));
    assert_eq!(tree.visual_bounds(hidden), None);
    assert!(!tree.is_painted(hidden));
    let first = tree.layer_placement(clamped).unwrap().bounds;
    assert_eq!(first.x, 200.0);

    let move_anchor = |tree: &mut UiTree, translate| {
        tree.node_mut(anchor)
            .unwrap()
            .set_transform(fret_core::Transform2d {
                translate,
                ..Default::default()
            })
            .unwrap();
        layout(tree, mount.root());
    };
    move_anchor(&mut tree, [0.0, 16.0]);
    let second = tree.layer_placement(clamped).unwrap().bounds;
    assert_eq!(second.x, 200.0);
    assert_eq!(second.y - first.y, 10.0);
    assert_eq!(tree.opening_id(hidden), Some(opening));
    assert_eq!(tree.visual_bounds(hidden), None);

    move_anchor(&mut tree, [-100.0, 16.0]);
    assert_eq!(tree.opening_id(hidden), Some(opening));
    assert_eq!(
        tree.layer_placement(hidden).unwrap().bounds,
        Rect::new(150.0, 81.0, 10.0, 10.0)
    );
    assert_eq!(tree.layer_placement(clamped), tree.layer_placement(hidden));
}

#[test]
fn portal_projection_distinguishes_offscreen_and_behind_policies() {
    let source = r#"@fret(1)
export component Main() {
    stack &panel(w: 200px, h: 150px) @portal_host(space: .local, clip: .surface, modal: .local) {
        frame &anchor(w: 20px, h: 10px, anchor: .top_start, offset_x: 24px, offset_y: 40px)
        frame &visible(w: 10px, h: 10px) @portal(to: &panel) @anchor_to(&anchor, offscreen: .visible)
        frame &hidden(w: 10px, h: 10px) @portal(to: &panel) @anchor_to(&anchor, offscreen: .hide)
        frame &rect(w: 10px, h: 10px) @portal(to: &panel) @anchor_to(&anchor, offscreen: .clamp_rect)
        frame &ellipse(w: 10px, h: 10px) @portal(to: &panel) @anchor_to(&anchor, offscreen: .clamp_ellipse)
        frame &camera(w: 10px, h: 10px) @portal(to: &panel) @anchor_to(&anchor, behind: .clamp)
    }
}
"#;
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let [anchor, visible, hidden, rect, ellipse, camera] =
        ["anchor", "visible", "hidden", "rect", "ellipse", "camera"]
            .map(|name| mount.named_node(name).unwrap());
    let root = mount.root();
    layout(&mut tree, root);
    tree.node_mut(anchor)
        .unwrap()
        .set_transform(fret_core::Transform2d {
            translate: [250.0, 85.0],
            ..Default::default()
        })
        .unwrap();
    layout(&mut tree, root);
    mount.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree, root);
    assert_eq!(tree.placement_status(hidden), Some(PlacementStatus::Hidden));
    assert!(!tree.is_painted(hidden));
    assert_eq!(tree.visual_bounds(hidden), None);
    assert_eq!(tree.layer_placement(hidden), None);
    assert!(tree.layer_placement(visible).unwrap().bounds.x > 200.0);
    let rect = tree.layer_placement(rect).unwrap().bounds;
    let ellipse = tree.layer_placement(ellipse).unwrap().bounds;
    assert!((rect.x - 200.0).abs() < 0.01);
    assert!(ellipse.x < rect.x && ellipse.y < rect.y);

    tree.node_mut(anchor)
        .unwrap()
        .set_transform(fret_core::Transform2d {
            translate_z: 200.0,
            perspective: 100.0,
            ..Default::default()
        })
        .unwrap();
    layout(&mut tree, root);
    mount.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree, root);
    assert!(tree.layer_placement(visible).is_none());
    assert!(tree.layer_placement(camera).is_some());
}

#[test]
fn local_portal_and_registered_domain_hit_publish_on_the_mount_surface() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(PANEL).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let panel = mount.named_node("panel").unwrap();
    let canvas = mount.named_node("canvas").unwrap();
    let plain = mount.named_node("plain").unwrap();
    let overlay = mount.named_node("overlay").unwrap();
    layout(&mut tree, root);
    assert_eq!(tree.layer_surface(plain), Some(root));
    assert_eq!(tree.portal_host(plain).unwrap().panel(), panel);
    assert_eq!(tree.layer_surface(overlay), None);

    let host = tree
        .capture_portal_host(root, panel, PortalClip::Panel, PortalModal::Local)
        .unwrap();
    let anchor = Rect::new(20.0, 12.0, 10.0, 8.0);
    let registration = tree
        .register_domain_hit(host, canvas, UiValue::U64(u64::MAX), 3, anchor)
        .unwrap();
    let hit = registration.hit();
    tree.open_portal(
        host,
        Layer::new(overlay, LayerKind::Popover),
        None,
        Some(&hit),
        SeatId::PRIMARY,
    )
    .unwrap();
    layout(&mut tree, root);
    assert_eq!(tree.layer_surface(overlay), Some(root));
    assert_eq!(tree.parent(overlay), Some(root));
    assert_eq!(
        tree.layer_placement(overlay).unwrap().bounds,
        Rect::new(20.0, 20.0, 15.0, 10.0)
    );
    let context = tree
        .layer_command_context(overlay, SeatId::PRIMARY)
        .unwrap()
        .clone();
    assert_eq!(context.target(), canvas);
    assert_eq!(context.domain_hit().unwrap().panel_rect(), Some(anchor));

    drop(registration);
    layout(&mut tree, root);
    assert!(!hit.is_live(&tree));
    assert!(!context.is_valid_in(&tree));
    assert_eq!(tree.layer_surface(overlay), None);
    assert_eq!(tree.layer_surface(plain), Some(root));
}

#[test]
fn domain_opener_captures_the_presentation_seat_and_reopens_on_rebind() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(PANEL).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    layout(&mut tree, root);
    let panel = mount.named_node("panel").unwrap();
    let canvas = mount.named_node("canvas").unwrap();
    let overlay = mount.named_node("overlay").unwrap();
    let host = tree
        .capture_portal_host(root, panel, PortalClip::Panel, PortalModal::Local)
        .unwrap();
    let anchor = Rect::new(20.0, 12.0, 10.0, 8.0);
    let key = UiValue::U64(u64::MAX);
    let registration = tree
        .register_domain_hit(host, canvas, key.clone(), 3, anchor)
        .unwrap();
    let hit = registration.hit();
    let [opening_seat, next_seat] = [SeatId(1), SeatId(2)];
    let layer = || Layer::new(overlay, LayerKind::Modal);
    tree.open_portal(host, layer(), None, Some(&hit), opening_seat)
        .unwrap();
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
    assert!(
        tree.layer_command_context(overlay, SeatId::PRIMARY)
            .is_none()
    );
    tree.set_click_action(overlay, Some(ActionId(1)));
    assert!(tree.trigger_for_seat(
        overlay,
        &EventKind::Click,
        ChangeSource::Programmatic,
        opening_seat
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

    assert!(tree.close_layer(overlay));
    tree.open_portal(host, layer(), None, Some(&hit), next_seat)
        .unwrap();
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
            .is_none()
    );
}

#[test]
fn portal_admission_rejects_non_hosts_and_presentation_cycles() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    for body in [
        "frame &panel; frame @portal(to: &panel)",
        "stack &outer @portal(to: &panel) { stack &panel @portal_host(space: .local, clip: .panel, modal: .local) }",
    ] {
        let source = format!("@fret(1)\nexport component Main() {{ {body} }}");
        let error = parse_blueprint(&source)
            .and_then(|blueprint| mount_blueprint(&mut tree, &mut store, blueprint, "Main", None))
            .unwrap_err();
        assert!(error.message.starts_with("E310"), "{error}");
        assert!(tree.is_empty());
    }
}

#[test]
fn portal_admission_rejects_logical_opener_cycles() {
    let source = r#"@fret(1)
export component Main() {
    stack &panel @portal_host(space: .local, clip: .panel, modal: .local)
    frame &a @portal(to: &panel) @anchor_to(&b)
    frame &b @portal(to: &panel) @anchor_to(&a)
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let error = parse_blueprint(source)
        .and_then(|blueprint| mount_blueprint(&mut tree, &mut store, blueprint, "Main", None))
        .unwrap_err();
    assert!(error.message.starts_with("E310"), "{error}");
    assert!(tree.is_empty());
}

#[test]
fn disabled_portal_host_parks_a_valid_portal_until_enabled() {
    let source = r#"@fret(1)
extern readonly disabled: Bool
export component Main() {
    stack &panel(disabled: disabled) @portal_host(space: .local, clip: .panel, modal: .local) {
        row &trigger
        frame &overlay @portal(to: &panel) @anchor_to(&trigger)
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let disabled = store.path("disabled");
    assert!(store.set(disabled, true.into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let overlay = mount.named_node("overlay").unwrap();
    assert!(tree.layer_surface(overlay).is_none());
    assert!(store.set(disabled, false.into()));
    store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert_eq!(mount.named_node("overlay"), Some(overlay));
    assert!(tree.layer_surface(overlay).is_some());
}

#[cfg(feature = "hot-reload")]
#[test]
fn invalid_reload_preserves_the_opening_and_removing_the_portal_restores_layout() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let inline = "frame &overlay(w: 15px, h: 10px)";
    let source = PANEL.replace(
        inline,
        &format!("{inline} @portal(to: &panel) @anchor_to(&canvas, placement: .bottom_start)"),
    );
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(&source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let panel = mount.named_node("panel").unwrap();
    let plain = mount.named_node("plain").unwrap();
    let overlay = mount.named_node("overlay").unwrap();
    layout(&mut tree, root);
    let prior = tree.layer_placement(overlay).unwrap().bounds;
    let occupant = tree.occupant_id(overlay).unwrap();
    assert_eq!(
        prior.y,
        tree.bounds(mount.named_node("canvas").unwrap())
            .unwrap()
            .height
    );

    // The candidate compiles, but cannot bind the live public path as a secret extern.
    let status = store.path("status");
    assert!(store.set(status, "public".into()));
    let invalid = source.replace(
        "export component",
        "extern readonly secret status: String = \"status\"\nexport component",
    );
    let error = patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&invalid).unwrap(),
    )
    .unwrap_err();
    assert!(error.message.starts_with("E501"), "{error}");
    assert!(occupant.is_live_in(&tree));
    assert_eq!(tree.layer_surface(overlay), Some(root));
    assert_eq!(tree.layer_placement(overlay).unwrap().bounds, prior);
    assert_eq!(tree.portal_host(overlay).unwrap().panel(), panel);

    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(PANEL).unwrap(),
    )
    .unwrap();
    layout(&mut tree, root);
    assert_eq!(mount.named_node("overlay"), Some(overlay));
    assert!(tree.is_available(overlay));
    assert_eq!(tree.layer_surface(overlay), None);
    assert_eq!(tree.local_bounds(overlay).unwrap().width, 15.0);
    assert_eq!(tree.layer_surface(plain), Some(root));
}

#[test]
fn host_can_park_and_reopen_the_same_retained_portal() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(PANEL).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let panel = mount.named_node("panel").unwrap();
    let overlay = mount.named_node("overlay").unwrap();
    layout(&mut tree, root);
    let host = tree
        .capture_portal_host(root, panel, PortalClip::Panel, PortalModal::Local)
        .unwrap();
    assert!(matches!(tree.kind(overlay), Some(NodeKind::Box)));
    for _ in 0..2 {
        tree.park_layer(overlay).unwrap();
        assert_eq!(tree.layer_surface(overlay), None);
        tree.open_portal(
            host,
            Layer::new(overlay, LayerKind::Persistent),
            None,
            None,
            SeatId::PRIMARY,
        )
        .unwrap();
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.layer_surface(overlay), Some(root));
        assert_eq!(mount.named_node("overlay"), Some(overlay));
    }
}

#[test]
fn dual_seat_local_modal_portal_isolates_and_blocks_stale_reopen_after_retirement() {
    let source = r#"@fret(1)
extern open_p1: Bool = "open_p1"
extern open_p2: Bool = "open_p2"

component LocalModalPane(open: Bool) {
    frame &pane(w: 200px, h: 200px)
        @portal_host(space: .local, clip: .panel, modal: .local) {
        frame &modal(w: 200px, h: 200px, visible: open, layer: .modal)
            @portal(to: &pane)
    }
}

export component Main() {
    row(w: 400px, h: 200px) {
        frame &p1_host(w: 200px, h: 200px) {
            LocalModalPane(open: open_p1)
        }
        frame &p2_host(w: 200px, h: 200px) @input_seat(.p2) {
            LocalModalPane(open: open_p2)
        }
    }
}
"#;
    let p1 = SeatId::PRIMARY;
    let p2 = SeatId(2);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let open_p1 = store.path("open_p1");
    let open_p2 = store.path("open_p2");
    assert!(store.set(open_p1, true.into()));
    assert!(store.set(open_p2, true.into()));
    let options = MountOptions {
        presentation_seat: p1,
        input_roles: vec![("p2".into(), p2)],
        ..MountOptions::default()
    };
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", options)
        .unwrap();
    let root = mount.root();
    let p1_host = mount.named_node("p1_host").unwrap();
    let p2_host = mount.named_node("p2_host").unwrap();
    let modal_in = |host: fret_core::NodeId| {
        let mut stack = vec![host];
        while let Some(id) = stack.pop() {
            if tree.layer_surface(id) == Some(root) {
                return id;
            }
            stack.extend_from_slice(tree.children(id));
        }
        panic!("expected open local modal under {host:?}");
    };
    let modal1 = modal_in(p1_host);
    let modal2 = modal_in(p2_host);
    assert_eq!(mount.input_seat(&tree, &store, modal1), Some(p1));
    assert_eq!(mount.input_seat(&tree, &store, modal2), Some(p2));
    assert_eq!(tree.layer_surface(modal1), Some(root));
    assert_eq!(tree.layer_surface(modal2), Some(root));

    // Retiring P2 must immediately close P2's local modal while keeping P1's modal open.
    tree.retire_input_seat(p2);
    assert_eq!(tree.layer_surface(modal1), Some(root));
    assert_eq!(tree.layer_surface(modal2), None);

    // Syncing while open_p2 stays true must NOT reopen the retired P2 modal.
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.layer_surface(modal1), Some(root));
    assert_eq!(tree.layer_surface(modal2), None);

    // Reusing P2's SeatId via set_input_role while stale open_p2 stays true must still NOT reopen.
    mount.set_input_role(&tree, &mut store, "p2", p2).unwrap();
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.layer_surface(modal1), Some(root));
    assert_eq!(tree.layer_surface(modal2), None);

    // Clearing open_p2 to false and opening again starts a fresh session for the new P2 generation.
    assert!(store.set(open_p2, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.layer_surface(modal2), None);
    assert!(store.set(open_p2, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.layer_surface(modal1), Some(root));
    assert_eq!(tree.layer_surface(modal2), Some(root));
}

#[test]
fn portal_respects_authored_layer_kind_and_defers_presence_controlled_parts() {
    let standalone = r#"@fret(1)
export component Main() {
    stack &pane(w: 200px, h: 160px)
        @portal_host(space: .local, clip: .panel, modal: .local) {
        frame &modal(
            w: 120px,
            h: 80px,
            layer: .modal,
            open: true,
            dismiss_on_escape: false,
            dismiss_on_backdrop: false,
        ) @portal(to: &pane)
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = parse_blueprint(standalone)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let modal = mount.named_node("modal").unwrap();
    let layer = tree
        .surface_layers(mount.root())
        .find(|layer| layer.root == modal)
        .expect("standalone modal portal should open");
    assert_eq!(layer.kind, LayerKind::Modal);
    assert!(!layer.dismiss_on_escape);
    assert!(!layer.dismiss_on_backdrop);

    let controlled = r#"@fret(1)
export component ControlledAlert() wraps headless::AlertDialog {
    col &host(w: 200px, h: 160px, open: false)
        @portal_host(space: .local, clip: .surface, modal: .surface) {
        col &panel(w: 120px, h: 80px) as part content @portal(to: &host)
    }
}
"#;
    static ALERT_PORTS: [fret_data::schema::ControlPortSpec; 1] =
        [fret_data::schema::ControlPortSpec {
            phase: fret_data::schema::PortPhase::Presence,
            name: "open",
            default_prop: None,
            request_action: None,
            kind: fret_data::schema::PortKind::Bool,
        }];
    static ALERT_PROPS: [fret_data::schema::PropSpec; 1] = [fret_data::schema::PropSpec::new(
        "open",
        fret_data::schema::PropType::Bool,
    )];
    static ALERT_PARTS: [fret_data::schema::PartSpec; 1] =
        [fret_data::schema::PartSpec::optional("content")];
    let tags = [fret_data::patch::CustomTagSpec::new("alert_dialog", &[])
        .with_properties(&ALERT_PROPS)
        .with_parts(&ALERT_PARTS)
        .with_control_metadata(&ALERT_PORTS, &[])];
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(controlled)
        .unwrap()
        .compile(&tags)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "ControlledAlert",
            MountOptions::default(),
        )
        .unwrap();
    let panel = mount.named_node("panel").unwrap();
    let spec = tree.declarative_portal_spec(panel).unwrap();
    assert_eq!(Some(spec.host.panel()), mount.named_node("host"));
    assert_eq!(
        tree.layer_surface(panel),
        None,
        "refresh_portals must not force-open presence-controlled overlay parts"
    );
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.layer_surface(panel), None);
}

#[test]
fn shared_context_menu_republishes_the_command_target_at_the_same_anchor() {
    use fret_core::semantics::SemanticsActions;

    let source = r#"@fret(1)
export component Main() {
    col &host(w: 200px, h: 150px) @portal_host(space: .local, clip: .panel, modal: .local) {
        row &handler(w: 100px, h: 30px) {
            frame &first(w: 40px, h: 20px)
            frame &second(w: 40px, h: 20px)
        }
        frame &menu(w: 60px, h: 20px) @portal(to: &host) @anchor_to(&handler)
    }
}
"#;
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let menu = mount.named_node("menu").unwrap();
    let handler = mount.named_node("handler").unwrap();
    tree.set_event_actions(handler, &[(EventKind::ContextMenu, ActionId(7))]);
    layout(&mut tree, root);
    for item in ["first", "second"] {
        let target = mount.named_node(item).unwrap();
        assert!(tree.run_semantic_navigation(
            root,
            target,
            SemanticsActions::SHOW_CONTEXT_MENU,
            None
        ));
        tree.clear_dirty();
        mount.flush(&mut tree, &mut store).unwrap();
        let context = tree.layer_command_context(menu, SeatId::PRIMARY).unwrap();
        assert_eq!(context.target(), target);
        assert!(context.is_valid_in(&tree));
        assert_eq!(
            tree.declarative_portal_spec(menu)
                .unwrap()
                .anchor
                .unwrap()
                .node,
            handler
        );
    }
}

#[cfg(feature = "hot-reload")]
#[test]
fn portal_reanchored_outside_an_opening_survives_that_opening_closing() {
    let source = r#"@fret(1)
export component Main() {
    col &host(w: 200px, h: 150px) @portal_host(space: .local, clip: .panel, modal: .local) {
        frame &outside(w: 40px, h: 20px)
        frame &parent(w: 120px, h: 80px) @portal(to: &host) {
            frame &inside(w: 40px, h: 20px)
        }
        frame &child(w: 60px, h: 20px) @portal(to: &host) @anchor_to(&inside)
    }
}
"#;
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let parent = mount.named_node("parent").unwrap();
    let child = mount.named_node("child").unwrap();
    layout(&mut tree, mount.root());
    let old = tree.opening_id(child).unwrap();
    assert_eq!(
        tree.presentation_layer(old).unwrap().parent_layer,
        Some(parent)
    );
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&source.replace("@anchor_to(&inside)", "@anchor_to(&outside)")).unwrap(),
    )
    .unwrap();
    let new = tree.opening_id(child).unwrap();
    assert_ne!(old, new);
    assert_eq!(tree.presentation_layer(new).unwrap().parent_layer, None);
    assert!(tree.close_presentation(tree.opening_id(parent).unwrap()));
    assert_eq!(tree.opening_id(child), Some(new));
}

#[test]
fn standalone_dialog_modality_and_safe_focus_follow_the_wrapper() {
    for (wrapper, modal_prop, layer_prop, kind) in [
        ("Dialog", ", modal: false", "", LayerKind::Popover),
        ("Dialog", "", "", LayerKind::Modal),
        ("Dialog", "", ", layer: .modal", LayerKind::Modal),
        ("AlertDialog", "", "", LayerKind::Modal),
    ] {
        let source = format!(
            r#"@fret(1)
export component Main() wraps headless::{wrapper} {{
    stack &host(w: 200px, h: 150px{modal_prop}) @portal_host(space: .local, clip: .panel, modal: .local) {{
        col &dialog(w: 120px, h: 80px{layer_prop}) as part content @portal(to: &host) {{
            button &other(w: 40px, h: 20px)
            button &safe(w: 40px, h: 20px) as part safe_action
        }}
    }}
}}"#
        );
        let (mut tree, mut store) = (UiTree::new(), DataStore::new());
        let mount = mount_blueprint(
            &mut tree,
            &mut store,
            parse_blueprint(&source).unwrap(),
            "Main",
            None,
        )
        .unwrap();
        let dialog = mount.named_node("dialog").unwrap();
        let opening = tree.opening_id(dialog).unwrap();
        let layer = tree.presentation_layer(opening).unwrap();
        assert_eq!(layer.kind, kind, "{wrapper}{modal_prop}{layer_prop}");
        assert_eq!(
            layer.initial_focus,
            (kind == LayerKind::Modal).then(|| mount.named_node("safe").unwrap())
        );
    }
}

#[cfg(feature = "hot-reload")]
#[test]
fn portal_registry_prunes_on_structure_changes_and_skips_single_site_refresh() {
    let source = r#"@fret(1)
extern readonly shown: Bool
export component Main() {
    col &host(w: 200px, h: 150px) @portal_host(space: .local, clip: .panel, modal: .local) {
        frame &unrelated(w: 40px, h: 20px)
        frame &portal(w: 60px, h: 20px, open: shown) @portal(to: &host)
    }
}
"#;
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let shown = store.path("shown");
    assert!(store.set(shown, true.into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let portal = mount.named_node("portal").unwrap();
    let unrelated = mount.named_node("unrelated").unwrap();
    let spec = tree.declarative_portal_spec(portal).cloned().unwrap();
    tree.publish_declarative_portal(mount.root(), unrelated, false, Some(spec));
    assert!(store.set(shown, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.opening_id(portal).is_none());
    assert!(tree.declarative_portal_spec(unrelated).is_some());
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&source.replace(" @portal(to: &host)", "")).unwrap(),
    )
    .unwrap();
    assert_eq!(mount.named_node("portal"), Some(portal));
    assert!(tree.declarative_portal_spec(portal).is_none());
    assert!(tree.declarative_portal_spec(unrelated).is_none());
}

#[test]
fn structural_rebuild_keeps_live_rebound_presentation_and_role_seats() {
    use fret_data::runtime::{BundleMountOptions, FretBundle};

    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly extra: Bool
export component Main() {
    col &host(w: 200px, h: 150px) @portal_host(space: .local, clip: .panel, modal: .local) {
        frame &ordinary(w: 60px, h: 20px) @portal(to: &host)
        frame &mapped(w: 60px, h: 20px) @input_seat(.operator) @portal(to: &host)
        if extra { frame &added(w: 20px, h: 10px) }
    }
}
"#,
    )
    .unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let [presentation, role] = [SeatId(2), SeatId(3)];
    tree.retire_input_seat(presentation);
    tree.retire_input_seat(role);
    tree.retire_input_seat(role);
    let extra = store.path("extra");
    assert!(store.set(extra, false.into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[extra],
                presentation_seat: presentation,
                input_roles: &[("operator".into(), role)],
                ..Default::default()
            },
        )
        .unwrap();
    let ordinary = mount.named_node("ordinary").unwrap();
    let mapped = mount.named_node("mapped").unwrap();
    let openings = [ordinary, mapped].map(|node| tree.opening_id(node).unwrap());
    assert!(store.set(extra, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(mount.named_node("added").is_some());
    for ((node, opening), seat) in [ordinary, mapped]
        .into_iter()
        .zip(openings)
        .zip([presentation, role])
    {
        assert_eq!(tree.opening_id(node), Some(opening));
        assert_eq!(tree.presentation_seat(node), Some(tree.seat_stamp(seat)));
    }
}

#[test]
fn authored_open_and_dismissal_reconcile_on_a_live_portal() {
    let source = r#"@fret(1)
extern readonly shown: Bool
extern readonly escape: Bool
extern readonly backdrop: Bool
export component Main() {
    stack &host(w: 200px, h: 160px) @portal_host(space: .local, clip: .panel, modal: .local) {
        frame &modal(w: 120px, h: 80px, layer: .modal, open: shown,
            dismiss_on_escape: escape, dismiss_on_backdrop: backdrop) @portal(to: &host)
    }
}
"#;
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let [shown, escape, backdrop] = ["shown", "escape", "backdrop"].map(|name| store.path(name));
    for path in [shown, escape, backdrop] {
        assert!(store.set(path, false.into()));
    }
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let modal = mount.named_node("modal").unwrap();
    assert_eq!(tree.opening_id(modal), None);
    assert!(store.set(shown, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let opening = tree.opening_id(modal).unwrap();
    let root = mount.root();
    let policy = |tree: &UiTree| {
        let layer = tree
            .surface_layers(root)
            .find(|layer| layer.root == modal)
            .unwrap();
        (layer.dismiss_on_escape, layer.dismiss_on_backdrop)
    };
    assert_eq!(policy(&tree), (false, false));
    assert!(store.set(escape, true.into()));
    assert!(store.set(backdrop, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.opening_id(modal), Some(opening));
    assert_eq!(policy(&tree), (true, true));
    assert!(store.set(shown, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.opening_id(modal), None);
    assert!(store.set(shown, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_ne!(tree.opening_id(modal).unwrap(), opening);
    assert_eq!(policy(&tree), (true, true));
}
