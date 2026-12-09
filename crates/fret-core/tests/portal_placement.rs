use std::sync::Arc;

use fret_core::behaviors::{
    Animation, DismissReason, FocusScope, Layer, LayerKind, Placement, PlacementAdjustments,
    PortalClip, PortalModal,
};
use fret_core::input::PointerPhase;
use fret_core::layout::{FlexDirection, LayoutPass, Length, RootSizing, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{
    ActionId, ChangeSource, CommandDescriptor, EventKind, FocusMode, NodeId, NodeKind, NodeStyle,
    PointerButton, PointerId, ScopeExtent, ScopeKind, SeatId, Transform2d, TreeError, UiTree,
    UiValue,
};
use fret_render::{ClipShape, Color, DrawCmd, DrawList, Homography2d, Rect};

fn rect(tree: &mut UiTree, size: [f32; 2]) -> NodeId {
    tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(size[0]);
            style.height = Length::Px(size[1]);
        }),
    )
}

fn layout(tree: &mut UiTree, surface: NodeId, text: &mut TextLayoutCache) {
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([240.0, 200.0]))
            .for_root(surface, RootSizing::Surface)
            .with_text(text, 1.0),
    );
}

#[test]
fn domain_anchor_uses_panel_geometry_and_revokes_command_receipts() {
    let mut tree = UiTree::new();
    let surface = rect(&mut tree, [240.0, 200.0]);
    let panel = rect(&mut tree, [120.0, 100.0]);
    let canvas = rect(&mut tree, [100.0, 80.0]);
    let portal = rect(&mut tree, [40.0, 12.0]);
    tree.append_child(surface, panel).unwrap();
    tree.append_child(panel, canvas).unwrap();
    tree.append_child(surface, portal).unwrap();
    tree.node_mut(panel)
        .unwrap()
        .set_transform(Transform2d {
            translate: [20.0, 10.0],
            scale: [1.5, 1.5],
            origin: [0.0, 0.0],
            ..Transform2d::default()
        })
        .unwrap();
    let mut text = TextLayoutCache::new();
    layout(&mut tree, surface, &mut text);

    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Panel, PortalModal::Local)
        .unwrap();
    let anchor = Rect::new(30.0, 22.0, 17.0, 13.0);
    let registration = tree
        .register_domain_hit(host, canvas, UiValue::U64(u64::MAX), 7, anchor)
        .unwrap();
    let hit = registration.hit();
    let nodes = tree.len();
    tree.open_portal(
        host,
        Layer::new(portal, LayerKind::Persistent),
        None,
        Some(&hit),
        SeatId::PRIMARY,
    )
    .unwrap();
    layout(&mut tree, surface, &mut text);

    assert_eq!(tree.len(), nodes);
    assert_eq!(tree.parent(portal), Some(surface));
    assert_eq!(tree.layer_surface(portal), Some(surface));
    assert_eq!(
        tree.layer_placement(portal).unwrap().bounds,
        Rect::new(30.0, 35.0, 40.0, 12.0)
    );
    let panel_transform = tree.world_homography(panel).unwrap();
    assert_eq!(
        tree.visual_bounds(portal),
        panel_transform.bounds(Rect::new(30.0, 35.0, 40.0, 12.0))
    );
    let point = panel_transform.point([40.0, 40.0]).unwrap();
    assert_eq!(tree.hit_test(surface, point), Some(portal));
    let context = Arc::clone(tree.layer_command_context(portal, SeatId::PRIMARY).unwrap());
    assert_eq!(context.target(), canvas);
    assert_eq!(
        context.domain_hit().unwrap().target(),
        Some((UiValue::U64(u64::MAX), 7))
    );
    let action = ActionId(1);
    tree.commands_mut()
        .register(CommandDescriptor::new(action, "Inspect"));
    assert!(tree.execute_command(action, &context, None, ChangeSource::Programmatic));

    drop(registration);
    assert!(!tree.execute_command(action, &context, None, ChangeSource::Programmatic));
    assert_ne!(tree.hit_test(surface, point), Some(portal));
    layout(&mut tree, surface, &mut text);
    assert_eq!(tree.layer_surface(portal), None);
}

#[test]
fn cancelling_portal_exit_restores_local_modal_without_reusing_completion() {
    let mut tree = UiTree::new();
    let surface = rect(&mut tree, [240.0, 200.0]);
    let panel = rect(&mut tree, [70.0, 60.0]);
    let opener = rect(&mut tree, [70.0, 60.0]);
    let outside = rect(&mut tree, [100.0, 60.0]);
    let modal = rect(&mut tree, [20.0, 10.0]);
    tree.node_mut(surface)
        .unwrap()
        .edit_style(|style| style.flex_direction = FlexDirection::Row)
        .unwrap();
    for node in [panel, outside, modal] {
        tree.append_child(surface, node).unwrap();
    }
    tree.append_child(panel, opener).unwrap();
    for node in [opener, outside, modal] {
        tree.node_mut(node)
            .unwrap()
            .edit_style(|style| style.focus_mode = FocusMode::All)
            .unwrap();
    }
    let mut text = TextLayoutCache::new();
    layout(&mut tree, surface, &mut text);
    let seat = SeatId(7);
    assert!(tree.set_focus_in(surface, outside));
    assert!(tree.set_focus_for_seat(surface, seat, opener));
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Panel, PortalModal::Local)
        .unwrap();
    let registration = tree
        .register_domain_hit(
            host,
            opener,
            42_i64.into(),
            3,
            Rect::new(65.0, 0.0, 3.0, 4.0),
        )
        .unwrap();
    let hit = registration.hit();
    let layer = Layer::new(modal, LayerKind::Modal).with(|layer| {
        layer.initial_focus = Some(modal);
        layer.placement = Some(Placement {
            adjustments: PlacementAdjustments::empty(),
            ..Default::default()
        });
    });
    tree.open_portal(host, layer, None, Some(&hit), seat)
        .unwrap();
    layout(&mut tree, surface, &mut text);
    let inside = [67.0, 7.0];
    let overhang = [77.0, 7.0];
    assert_eq!(tree.hit_test(surface, inside), Some(modal));
    assert_eq!(tree.hit_test(surface, overhang), Some(outside));
    let placement = tree.layer_placement(modal).unwrap();
    let generation = tree.layer_open_generation(modal).unwrap();
    let old_context = Arc::clone(tree.layer_command_context(modal, seat).unwrap());
    assert!(old_context.is_valid_in(&tree));

    let handler = Arc::new(());
    tree.set_authored_event_handlers(
        modal,
        &[(EventKind::AnimationEnd, 1)],
        Arc::downgrade(&handler),
    );
    tree.set_exit_animation(modal, Some(Arc::new(Animation::default())));
    // Keep the closing generation around after its timeline queues a completion.
    tree.set_exit_transition(modal, true);
    assert!(tree.retire_layer(modal));
    let exit = tree.transition_epoch(modal).unwrap();
    let _ = tree.tick_animations(1.1);
    assert!(tree.has_transition_completion(modal, exit));
    assert_eq!(tree.pointer_modal_shield_at(surface, inside), None);
    assert_eq!(tree.focused_for_seat(seat), Some(opener));

    tree.cancel_exit(modal);
    assert_eq!(tree.portal_host(modal), Some(host));
    layout(&mut tree, surface, &mut text);
    let scope = tree.scope_tree().presentation_scope(modal).unwrap();
    assert_eq!(scope.kind, ScopeKind::Portal);
    assert_eq!(scope.scope_extent, ScopeExtent::LocalPanel);
    assert_eq!(scope.opening_seat, Some(seat));
    assert_eq!(tree.layer_logical_opener(modal), tree.occupant_id(opener));
    assert_eq!(tree.layer_placement(modal).unwrap(), placement);
    assert_eq!(tree.hit_test(surface, inside), Some(modal));
    assert_eq!(tree.hit_test(surface, overhang), Some(outside));
    assert_eq!(
        tree.pointer_modal_shield_at(surface, inside).unwrap().root,
        modal
    );
    assert_eq!(tree.pointer_modal_shield_at(surface, overhang), None);
    assert_eq!(tree.focused_for_seat(seat), Some(modal));
    assert_eq!(tree.focused(), Some(outside));
    let context = tree.layer_command_context(modal, seat).unwrap();
    assert_eq!(context.target(), opener);
    assert_eq!(context.domain_hit(), Some(&hit));
    assert!(context.is_valid_in(&tree));
    assert!(!old_context.is_valid_in(&tree));
    let reopened = tree.layer_open_generation(modal).unwrap();
    assert_ne!(reopened, generation);
    assert_eq!(tree.transition_epoch(modal), None);
    assert!(!tree.has_transition_completion(modal, exit));
    let _ = tree.tick_animations(1.1);
    assert_eq!(tree.layer_open_generation(modal), Some(reopened));
    assert!(tree.take_authored_events().is_empty());
}

#[test]
fn cancelling_portal_exit_rejects_a_revoked_domain_hit_or_opener() {
    for domain_hit in [false, true] {
        let mut tree = UiTree::new();
        let surface = rect(&mut tree, [240.0, 200.0]);
        let panel = rect(&mut tree, [70.0, 60.0]);
        let opener = rect(&mut tree, [20.0, 10.0]);
        let modal = rect(&mut tree, [20.0, 10.0]);
        tree.append_child(surface, panel).unwrap();
        tree.append_child(panel, opener).unwrap();
        tree.append_child(surface, modal).unwrap();
        let mut text = TextLayoutCache::new();
        layout(&mut tree, surface, &mut text);
        let host = tree
            .capture_portal_host(surface, panel, PortalClip::Panel, PortalModal::Local)
            .unwrap();
        let registration = domain_hit.then(|| {
            tree.register_domain_hit(
                host,
                opener,
                42_i64.into(),
                3,
                Rect::new(5.0, 0.0, 3.0, 4.0),
            )
            .unwrap()
        });
        tree.open_portal(
            host,
            Layer::new(modal, LayerKind::Modal),
            (!domain_hit).then_some(opener),
            registration
                .as_ref()
                .map(|registration| registration.hit())
                .as_ref(),
            SeatId(7),
        )
        .unwrap();
        tree.set_exit_animation(modal, Some(Arc::new(Animation::default())));
        assert!(tree.retire_layer(modal));
        let isolated_owner = Arc::new(());
        if domain_hit {
            drop(registration);
        } else {
            tree.set_command_scope_owner(opener, Arc::downgrade(&isolated_owner));
        }
        assert_eq!(tree.layer_surface(modal), Some(surface));

        tree.cancel_exit(modal);
        assert_eq!(tree.layer_surface(modal), None, "domain_hit={domain_hit}");
        assert_eq!(tree.transition_epoch(modal), None);
    }
}

#[test]
fn host_and_opener_are_scoped_and_generation_checked() {
    let mut tree = UiTree::new();
    let surface = rect(&mut tree, [240.0, 200.0]);
    let foreign_surface = rect(&mut tree, [100.0, 100.0]);
    let panel = rect(&mut tree, [70.0, 60.0]);
    let canvas = rect(&mut tree, [40.0, 30.0]);
    let foreign_canvas = rect(&mut tree, [40.0, 30.0]);
    let portal = rect(&mut tree, [20.0, 10.0]);
    tree.append_child(surface, panel).unwrap();
    tree.append_child(panel, canvas).unwrap();
    tree.append_child(surface, portal).unwrap();
    tree.append_child(foreign_surface, foreign_canvas).unwrap();
    let mut text = TextLayoutCache::new();
    layout(&mut tree, surface, &mut text);
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Surface, PortalModal::Local)
        .unwrap();
    let anchor = Rect::new(2.0, 3.0, 4.0, 5.0);
    assert!(
        tree.register_domain_hit(host, foreign_canvas, 9_i64.into(), 1, anchor)
            .is_none()
    );
    let other_owner = Arc::new(());
    let scoped_canvas = rect(&mut tree, [20.0, 10.0]);
    tree.append_child(panel, scoped_canvas).unwrap();
    tree.set_command_scope_owner(scoped_canvas, Arc::downgrade(&other_owner));
    assert!(
        tree.register_domain_hit(host, scoped_canvas, 9_i64.into(), 1, anchor)
            .is_none()
    );
    assert!(
        tree.register_domain_hit(
            host,
            canvas,
            9_i64.into(),
            1,
            Rect::new(f32::NAN, 0.0, 1.0, 1.0)
        )
        .is_none()
    );
    let layer = Layer::new(portal, LayerKind::Persistent);
    assert_eq!(
        tree.open_portal(host, layer, Some(foreign_canvas), None, SeatId::PRIMARY),
        Err(TreeError::InvalidLayer)
    );
    assert_eq!(
        tree.open_portal(host, layer, Some(scoped_canvas), None, SeatId::PRIMARY),
        Err(TreeError::InvalidLayer)
    );
    tree.open_portal(host, layer, Some(canvas), None, SeatId::PRIMARY)
        .unwrap();
    tree.retire_occupant(canvas).unwrap();
    assert_eq!(tree.layer_surface(portal), None);
    tree.open_portal(host, layer, Some(canvas), None, SeatId::PRIMARY)
        .unwrap();
    tree.retire_occupant(panel).unwrap();
    assert_eq!(tree.layer_surface(portal), None);
    assert_eq!(
        tree.open_portal(host, layer, Some(canvas), None, SeatId::PRIMARY),
        Err(TreeError::InvalidLayer)
    );
}

#[test]
fn panel_and_surface_clip_agree_between_paint_and_hit_testing() {
    for clip in [PortalClip::Panel, PortalClip::Surface] {
        let mut tree = UiTree::new();
        let surface = rect(&mut tree, [240.0, 200.0]);
        let panel = rect(&mut tree, [70.0, 60.0]);
        let portal = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(20.0);
                style.height = Length::Px(10.0);
                style.background = Color::WHITE;
            }),
        );
        tree.append_child(surface, panel).unwrap();
        tree.append_child(surface, portal).unwrap();
        tree.set_click_action(portal, Some(ActionId(1)));
        let mut text = TextLayoutCache::new();
        layout(&mut tree, surface, &mut text);
        let host = tree
            .capture_portal_host(surface, panel, clip, PortalModal::Local)
            .unwrap();
        let registration = tree
            .register_domain_hit(host, panel, 7_i64.into(), 1, Rect::new(65.0, 0.0, 3.0, 4.0))
            .unwrap();
        let layer = Layer::new(portal, LayerKind::Persistent).with(|layer| {
            layer.placement = Some(Placement {
                adjustments: PlacementAdjustments::empty(),
                ..Placement::default()
            });
        });
        tree.open_portal(
            host,
            layer,
            None,
            Some(&registration.hit()),
            SeatId::PRIMARY,
        )
        .unwrap();
        layout(&mut tree, surface, &mut text);
        assert_eq!(tree.hit_test(surface, [67.0, 7.0]), Some(portal));
        assert_eq!(
            tree.hit_test(surface, [77.0, 7.0]) == Some(portal),
            clip == PortalClip::Surface
        );
        assert_eq!(
            tree.layer_applies_at(portal, [77.0, 7.0]),
            clip == PortalClip::Surface
        );
        click(&mut tree, surface, [77.0, 7.0]);
        assert_eq!(
            tree.drain_actions().count(),
            usize::from(clip == PortalClip::Surface)
        );
        let mut draw = DrawList::default();
        extract_draw_list(
            &tree,
            surface,
            &mut text,
            &mut PaintCache::default(),
            1.0,
            &mut draw,
        );
        assert_eq!(
            draw.commands()
                .iter()
                .filter(|command| matches!(command, DrawCmd::PushClip(_)))
                .count(),
            if clip == PortalClip::Panel { 2 } else { 1 }
        );
        assert!(draw.commands().iter().any(
            |command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == Color::WHITE)
        ));
    }
}

fn click(tree: &mut UiTree, surface: NodeId, point: [f32; 2]) -> bool {
    let down = tree.dispatch(
        surface,
        PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point),
        Default::default(),
    );
    let up = tree.dispatch(
        surface,
        PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point),
        Default::default(),
    );
    down.consumed && up.consumed
}

#[test]
fn local_modal_blocks_its_panel_and_restores_focus_on_accepted_dismissal() {
    let mut tree = UiTree::new();
    let surface = rect(&mut tree, [240.0, 200.0]);
    let panel = rect(&mut tree, [100.0, 80.0]);
    let underlay = rect(&mut tree, [100.0, 80.0]);
    let outside = rect(&mut tree, [100.0, 80.0]);
    let modal = rect(&mut tree, [20.0, 10.0]);
    tree.node_mut(surface)
        .unwrap()
        .edit_style(|style| style.flex_direction = FlexDirection::Row)
        .unwrap();
    tree.append_child(surface, panel).unwrap();
    tree.append_child(panel, underlay).unwrap();
    tree.append_child(surface, outside).unwrap();
    tree.append_child(surface, modal).unwrap();
    for (node, action) in [(underlay, 1), (outside, 2), (modal, 3)] {
        tree.node_mut(node)
            .unwrap()
            .edit_style(|style| style.focus_mode = FocusMode::All)
            .unwrap();
        tree.set_click_action(node, Some(ActionId(action)));
    }
    tree.set_focus_scope(
        modal,
        Some(FocusScope {
            trap: true,
            trap_pointer: true,
            ..Default::default()
        }),
    );
    let mut text = TextLayoutCache::new();
    layout(&mut tree, surface, &mut text);
    let other_seat = SeatId(1);
    assert!(tree.set_focus_in(surface, underlay));
    assert!(tree.set_focus_for_seat(surface, other_seat, outside));
    let backdrop = [60.0, 40.0];
    let _ = tree.dispatch(
        surface,
        PointerPhase::Move([0.0, 0.0]).at(PointerId::Mouse, backdrop),
        Default::default(),
    );
    assert!(tree.pointer_hovers(PointerId::Mouse, underlay));
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Surface, PortalModal::Local)
        .unwrap();
    let layer = Layer::new(modal, LayerKind::Modal).with(|layer| {
        layer.dismiss_on_backdrop = true;
        layer.dismiss_on_wheel = true;
        layer.initial_focus = Some(modal);
    });
    tree.open_portal(host, layer, None, None, SeatId::PRIMARY)
        .unwrap();
    assert!(!tree.pointer_hovers(PointerId::Mouse, underlay));
    layout(&mut tree, surface, &mut text);
    let outside_point = tree
        .world_homography(outside)
        .unwrap()
        .point([5.0, 5.0])
        .unwrap();
    assert_eq!(tree.focused(), Some(modal));
    assert_eq!(tree.focused_for_seat(other_seat), Some(outside));
    assert!(!tree.set_focus_in(surface, underlay));
    assert!(tree.set_focus_in(surface, outside));
    assert!(tree.set_focus_in(surface, modal));
    assert_eq!(tree.hit_test(surface, [5.0, 5.0]), Some(modal));
    assert_eq!(tree.hit_test(surface, backdrop), None);
    assert_eq!(tree.hit_test(surface, outside_point), Some(outside));
    assert!(tree.layer_applies_at(modal, backdrop));
    assert!(!tree.layer_applies_at(modal, outside_point));
    let wheel = PointerPhase::Wheel([0.0, 12.0], Default::default());
    assert!(
        !tree
            .dispatch(
                surface,
                wheel.at(PointerId::Mouse, outside_point),
                Default::default(),
            )
            .consumed
    );
    assert!(tree.drain_dismiss_attempts().next().is_none());
    assert!(
        tree.dispatch(
            surface,
            wheel.at(PointerId::Mouse, backdrop),
            Default::default()
        )
        .consumed
    );
    assert!(tree.drain_dismiss_attempts().next().is_none());
    assert_eq!(tree.layer_surface(modal), Some(surface));
    assert!(click(&mut tree, surface, outside_point));
    assert!(matches!(
        tree.drain_actions().next(),
        Some(fret_core::UiAction::Trigger {
            action: ActionId(2),
            ..
        })
    ));
    assert!(tree.drain_dismiss_attempts().next().is_none());
    assert!(click(&mut tree, surface, [5.0, 5.0]));
    assert!(matches!(
        tree.drain_actions().next(),
        Some(fret_core::UiAction::Trigger {
            action: ActionId(3),
            ..
        })
    ));
    assert!(tree.drain_dismiss_attempts().next().is_none());
    for accept in [false, true] {
        assert!(click(&mut tree, surface, backdrop));
        assert!(tree.pending_actions().is_empty());
        let [attempt] = tree.drain_dismiss_attempts().collect::<Vec<_>>()[..] else {
            panic!("expected one backdrop dismissal");
        };
        assert_eq!(attempt.root, modal);
        assert_eq!(attempt.reason, DismissReason::Backdrop);
        assert_eq!(tree.layer_surface(modal), Some(surface));
        assert!(tree.resolve_dismiss_attempt(attempt, accept));
        assert_eq!(tree.focused(), Some(if accept { underlay } else { modal }));
        assert_eq!(tree.focused_for_seat(other_seat), Some(outside));
    }
    assert_eq!(tree.layer_surface(modal), None);
    assert_eq!(tree.hit_test(surface, backdrop), Some(underlay));
}

#[test]
fn rotated_local_modal_scrim_and_input_follow_the_panel_clip() {
    let mut tree = UiTree::new();
    let surface = rect(&mut tree, [240.0, 200.0]);
    let panel = rect(&mut tree, [84.0, 70.0]);
    let modal = rect(&mut tree, [20.0, 10.0]);
    tree.append_child(surface, panel).unwrap();
    tree.append_child(surface, modal).unwrap();
    tree.node_mut(panel)
        .unwrap()
        .set_transform(Transform2d {
            translate: [70.0, 30.0],
            rotation: std::f32::consts::FRAC_PI_4,
            origin: [0.0, 0.0],
            ..Transform2d::default()
        })
        .unwrap();
    let mut text = TextLayoutCache::new();
    layout(&mut tree, surface, &mut text);
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Surface, PortalModal::Local)
        .unwrap();
    let scrim = Color::from_srgb(0.2, 0.3, 0.4, 0.6);
    let layer = Layer::new(modal, LayerKind::Modal).with(|layer| {
        layer.scrim_color = scrim;
        layer.backdrop_blur = 4.0;
    });
    tree.open_portal(host, layer, None, None, SeatId::PRIMARY)
        .unwrap();
    layout(&mut tree, surface, &mut text);

    let world = tree.world_homography(panel).unwrap();
    let panel_bounds = tree.visual_bounds(panel).unwrap();
    let inside = world.point([45.0, 32.0]).unwrap();
    let outside = [panel_bounds.x + 5.0, panel_bounds.y + 5.0];
    assert!(tree.layer_applies_at(modal, inside));
    assert!(!tree.layer_applies_at(modal, outside));
    assert_eq!(tree.hit_test(surface, inside), None);
    assert_eq!(tree.hit_test(surface, outside), Some(surface));

    let mut draw = DrawList::default();
    extract_draw_list(
        &tree,
        surface,
        &mut text,
        &mut PaintCache::default(),
        1.0,
        &mut draw,
    );
    let [
        (
            DrawCmd::PushTransform(matrix),
            DrawCmd::PushClip(ClipShape::Box(clip)),
            DrawCmd::PopTransform,
            DrawCmd::BackdropBlur {
                bounds,
                radius: 4.0,
                ..
            },
            DrawCmd::SdfQuad { fill, .. },
            DrawCmd::PopClip,
        ),
    ] = draw
        .commands()
        .windows(6)
        .filter_map(|commands| {
            let [a, b, c, d @ DrawCmd::BackdropBlur { .. }, e, f] = commands else {
                return None;
            };
            Some((a, b, c, d, e, f))
        })
        .collect::<Vec<_>>()[..]
    else {
        panic!("expected one transformed panel clip around the scrim and blur");
    };
    assert_eq!(
        Homography2d::from_mat4_z0(*draw.transform(*matrix).unwrap()),
        world
    );
    assert_eq!(clip.bounds, Rect::new(0.0, 0.0, 84.0, 70.0));
    assert!((bounds.x - panel_bounds.x).abs() < 0.001);
    assert!((bounds.y - panel_bounds.y).abs() < 0.001);
    assert!((bounds.width - panel_bounds.width).abs() < 0.001);
    assert!((bounds.height - panel_bounds.height).abs() < 0.001);
    assert_eq!(*fill, scrim);

    assert!(tree.close_layer(modal));
    let backdrop = rect(&mut tree, [60.0, 40.0]);
    let mut lower = Layer::new(backdrop, LayerKind::Modal).with(|layer| {
        layer.scrim_color = scrim;
    });
    tree.open_layer(surface, lower).unwrap();
    tree.open_portal(host, layer, None, None, SeatId::PRIMARY)
        .unwrap();
    tree.set_backdrop_saturation(modal, 0.2).unwrap();
    layout(&mut tree, surface, &mut text);
    for lower_presence in [1.0_f32, 0.75, 0.25, 0.0] {
        lower.scrim_opacity = lower_presence;
        tree.update_open_layer(surface, lower).unwrap();
        extract_draw_list(
            &tree,
            surface,
            &mut text,
            &mut PaintCache::default(),
            1.0,
            &mut draw,
        );
        let remaining = 1.0 - lower_presence;
        let blur: Vec<_> = draw
            .commands()
            .iter()
            .filter_map(|command| match command {
                DrawCmd::BackdropBlur {
                    radius, saturation, ..
                } => Some((*radius, *saturation)),
                _ => None,
            })
            .collect();
        if remaining == 0.0 {
            assert!(blur.is_empty());
        } else {
            let [(radius, saturation)] = blur[..] else {
                panic!("expected shaped scrim blur")
            };
            assert!((radius - 4.0 * remaining).abs() < 1e-6);
            assert!((saturation - (1.0 - 0.8 * remaining)).abs() < 1e-6);
        }
        let transmission = draw
            .commands()
            .iter()
            .filter_map(|command| match command {
                DrawCmd::SdfQuad { fill, .. }
                    if fill.r == scrim.r && fill.g == scrim.g && fill.b == scrim.b =>
                {
                    Some(1.0 - fill.a)
                }
                _ => None,
            })
            .product::<f32>();
        assert!(1.0 - transmission <= scrim.a + 1e-6);
    }
}

#[test]
fn split_screen_local_dialog_pause_disconnect_and_reconnect() {
    use fret_core::{
        ActiveInputDevice, GamepadAxis, InputEvent, InputRoutePolicy, RoutingVerdict, ScopeExtent,
    };

    let mut tree = UiTree::new();
    let surface = rect(&mut tree, [240.0, 200.0]);
    let left = rect(&mut tree, [110.0, 200.0]);
    let right = rect(&mut tree, [130.0, 200.0]);
    let p1_return = rect(&mut tree, [30.0, 24.0]);
    let p2_return = rect(&mut tree, [30.0, 24.0]);
    let local = rect(&mut tree, [60.0, 45.0]);
    let pause = rect(&mut tree, [160.0, 140.0]);
    for (parent, child) in [
        (surface, left),
        (surface, right),
        (left, p1_return),
        (right, p2_return),
        (surface, local),
        (surface, pause),
    ] {
        tree.append_child(parent, child).unwrap();
    }
    for node in [p1_return, p2_return, local, pause] {
        tree.node_mut(node)
            .unwrap()
            .edit_style(|style| style.focus_mode = FocusMode::All)
            .unwrap();
    }
    tree.set_active_stack_scope(left, Some(InputRoutePolicy::UiThenEngine));
    tree.set_active_stack_scope(right, Some(InputRoutePolicy::EngineOnly));
    let (p1, p2) = (SeatId::PRIMARY, SeatId(2));
    assert!(tree.set_seat_default_scope(p1, Some(left)));
    assert!(tree.set_seat_default_scope(p2, Some(right)));
    assert!(tree.set_focus_for_seat(surface, p1, p1_return));
    assert_eq!(tree.focused_for_seat(p2), None);
    let mut text = TextLayoutCache::new();
    layout(&mut tree, surface, &mut text);
    let local_host = tree
        .capture_portal_host(surface, left, PortalClip::Panel, PortalModal::Local)
        .unwrap();
    let pause_host = tree
        .capture_portal_host(surface, right, PortalClip::Surface, PortalModal::Surface)
        .unwrap();
    let dialog = |root| {
        Layer::new(root, LayerKind::Modal).with(|layer| {
            layer.initial_focus = Some(root);
            layer.dismiss_on_escape = true;
            layer.managed_dismissal = true;
        })
    };
    let confirm = |seat| InputEvent::Confirm {
        seat,
        device: ActiveInputDevice::Gamepad,
    };
    let cancel = |seat| InputEvent::Cancel {
        seat,
        device: ActiveInputDevice::Gamepad,
    };
    let aim = InputEvent::GamepadAxis {
        seat: p2,
        axis: GamepadAxis::LeftStickX,
        value: 1.0,
    };
    tree.set_click_action(pause, Some(ActionId(71)));

    // P1 opens inventory while the unfocused P2 is aiming and firing.
    tree.open_portal(local_host, dialog(local), Some(p1_return), None, p1)
        .unwrap();
    let record = tree.scope_tree().presentation_scope(local).unwrap();
    assert_eq!(
        (record.opening_seat, record.scope_extent),
        (Some(p1), ScopeExtent::LocalPanel)
    );
    assert_eq!(tree.focused_for_seat(p1), Some(local));
    assert_eq!(tree.focused_for_seat(p2), None);
    assert_eq!(tree.seat_default_scope(p2), Some(right));
    assert_eq!(
        tree.input_route_policy(surface, right),
        InputRoutePolicy::EngineOnly
    );
    for event in [aim.clone(), confirm(p2)] {
        let response = tree.dispatch(surface, event, Default::default());
        assert_eq!(response.verdict, RoutingVerdict::PassToEngine);
        assert!(!response.consumed);
    }
    let _ = tree.tick_animations(0.0);
    assert_eq!(tree.focused_for_seat(p2), None);
    assert!(
        tree.dispatch(surface, cancel(p1), Default::default())
            .consumed
    );
    let old_local_receipt = tree.drain_dismiss_attempts().next().unwrap();

    // P2 opens pause from a live launcher. Its global trap owns both seats' input.
    assert!(tree.set_focus_for_seat(surface, p2, p2_return));
    tree.open_portal(pause_host, dialog(pause), Some(p2_return), None, p2)
        .unwrap();
    let record = tree.scope_tree().presentation_scope(pause).unwrap();
    assert_eq!(
        (record.opening_seat, record.scope_extent),
        (Some(p2), ScopeExtent::SurfaceGlobal)
    );
    for seat in [p1, p2] {
        assert_eq!(tree.focused_for_seat(seat), Some(pause));
        assert!(!tree.set_focus_for_seat(surface, seat, p1_return));
        assert!(!tree.set_focus_for_seat(surface, seat, p2_return));
        assert!(
            tree.dispatch(surface, confirm(seat), Default::default())
                .consumed
        );
    }
    assert_ne!(
        tree.dispatch(surface, aim, Default::default()).verdict,
        RoutingVerdict::PassToEngine
    );
    assert_eq!(
        tree.drain_actions()
            .filter(|action| matches!(
                action,
                fret_core::UiAction::Trigger {
                    action: ActionId(71),
                    ..
                }
            ))
            .count(),
        2
    );
    let old_context = tree.layer_command_context(pause, p1).unwrap().clone();
    assert!(
        tree.dispatch(surface, cancel(p1), Default::default())
            .consumed
    );
    let old_pause_receipt = tree.drain_dismiss_attempts().next().unwrap();
    let generation = tree.input_seat_generation(p1);

    // Disconnect revokes the local opening, return addresses, and receipts on both layers.
    tree.disconnect_gamepad_seat(p1);
    assert_ne!(tree.input_seat_generation(p1), generation);
    assert_eq!(tree.layer_open_generation(local), None);
    assert_eq!(tree.focused_for_seat(p1), None);
    assert_eq!(tree.seat_default_scope(p1), None);
    assert!(!old_context.is_valid_in(&tree));
    assert!(!tree.resolve_dismiss_attempt(old_local_receipt, true));
    assert!(!tree.resolve_dismiss_attempt(old_pause_receipt, true));
    assert_eq!(tree.focused_for_seat(p2), Some(pause));

    // The same seat ID reconnects. Closing pause restores only P2's surviving target.
    assert!(tree.set_seat_default_scope(p1, Some(left)));
    assert!(
        tree.dispatch(surface, cancel(p2), Default::default())
            .consumed
    );
    let fresh_receipt = tree.drain_dismiss_attempts().next().unwrap();
    assert_eq!(fresh_receipt.seat, p2);
    assert!(tree.resolve_dismiss_attempt(fresh_receipt, true));
    assert_eq!(tree.focused_for_seat(p2), Some(p2_return));
    assert_eq!(tree.focused_for_seat(p1), None);
    assert!(!old_context.is_valid_in(&tree));
    assert!(!tree.resolve_dismiss_attempt(old_local_receipt, true));
    assert!(!tree.resolve_dismiss_attempt(old_pause_receipt, true));
    assert!(tree.drain_dismiss_attempts().next().is_none());
}
