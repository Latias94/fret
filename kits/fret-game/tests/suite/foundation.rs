use std::{num::NonZeroU16, sync::Arc};

use fret_core::behaviors::{ControllerGlyphFamily, Layer, LayerKind};
use fret_core::input::{ContextTag, ControlKeys, PointerPhase};
use fret_core::layout::{Edges, ViewportMetrics};
use fret_core::{
    ActionId, ActiveInputDevice, FocusMode, InputEvent, InputRoutePolicy as CoreRoutePolicy,
    KeyCode, KeyStroke, NodeId, NodeKind, NodeStyle, PointerButton, PointerFilter, PointerId,
    RoutingVerdict, ScopeKind, SeatId, UiScalePolicy, UiTree,
};
use fret_game::chat::{ChatOverlay, ChatTiming};
use fret_game::hotbar::{CooldownFill, CooldownSlot, Hotbar};
use fret_game::hud_root::{HudAnchor, HudRoot};
use fret_game::stack::{
    ActivatableStack, CameraLookMask, CancelOutcome, CursorLock, InputActionBar, InputMode,
    InputPrompt, InputRoutePolicy, PromptDevice, StackError,
};
use fret_render::Rect;

fn node(tree: &mut UiTree, parent: Option<NodeId>, rect: Rect) -> NodeId {
    let id = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
    );
    tree.node_mut(id).unwrap().set_bounds(rect).unwrap();
    if let Some(parent) = parent {
        tree.append_child(parent, id).unwrap();
    }
    id
}

fn unused_key() -> InputEvent {
    function_key(3)
}

#[test]
fn gamepad_cancel_closes_only_the_unmanaged_popover_before_popping_the_menu() {
    let mut tree = UiTree::new();
    let bounds = Rect::new(0.0, 0.0, 120.0, 120.0);
    let surface = node(&mut tree, None, bounds);
    let hud = node(&mut tree, Some(surface), bounds);
    let menu = node(&mut tree, Some(hud), bounds);
    let popup = node(&mut tree, Some(menu), Rect::new(15.0, 10.0, 80.0, 50.0));
    let mut stack = ActivatableStack::new(&mut tree, hud, InputRoutePolicy::GAME_AND_UI).unwrap();
    stack
        .push(&mut tree, menu, InputRoutePolicy::UI_ONLY)
        .unwrap();
    tree.open_layer(
        surface,
        Layer::new(popup, LayerKind::Popover).with(|layer| {
            layer.dismiss_on_escape = true;
            layer.anchor = Some(menu);
        }),
    )
    .unwrap();
    assert!(tree.layer_open_generation(popup).is_some());
    assert!(tree.set_focus_in(surface, popup));
    let press_b = |tree: &mut UiTree, stack: &mut ActivatableStack| {
        let (response, outcome) = stack
            .dispatch_cancel(
                tree,
                SeatId::PRIMARY,
                ActiveInputDevice::Gamepad,
                Default::default(),
            )
            .unwrap();
        assert!(response.consumed);
        assert_ne!(response.verdict, RoutingVerdict::PassToEngine);
        outcome
    };
    assert_eq!(
        press_b(&mut tree, &mut stack),
        CancelOutcome::Dismissed { attempts: 0 }
    );
    assert!(tree.layer_open_generation(popup).is_none());
    assert_eq!(stack.active_node(), menu);
    assert_eq!(
        press_b(&mut tree, &mut stack),
        CancelOutcome::Popped(Some(menu))
    );
    assert_eq!(stack.active_node(), hud);
}

fn function_key(number: u8) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Function(number), Default::default()),
        repeat: false,
    }
}

#[test]
fn stack_projects_top_intent_through_core_and_preserves_studio_routing() {
    let mut tree = UiTree::new();
    let surface = node(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 120.0));
    let hud = node(&mut tree, Some(surface), Rect::new(0.0, 0.0, 120.0, 120.0));
    let pause = node(&mut tree, Some(hud), Rect::new(10.0, 0.0, 80.0, 100.0));
    let confirm = node(&mut tree, Some(hud), Rect::new(20.0, 10.0, 60.0, 60.0));
    let studio = node(
        &mut tree,
        Some(surface),
        Rect::new(120.0, 0.0, 120.0, 120.0),
    );
    let mount_lifetime = Arc::new(());
    tree.set_mount_interaction_limits(hud, Arc::downgrade(&mount_lifetime), 4, 4)
        .unwrap();

    let base = InputRoutePolicy::GAME_ONLY;
    let inventory = InputRoutePolicy {
        cursor_lock: Some(CursorLock::Confined),
        camera_look: CameraLookMask::YAW,
        ..InputRoutePolicy::GAME_AND_UI
    };
    assert_eq!(base.mode, InputMode::GameOnly);
    assert_eq!(
        base.camera_look,
        CameraLookMask::YAW | CameraLookMask::PITCH
    );
    assert_eq!(
        InputRoutePolicy::GAME_AND_UI.camera_look,
        CameraLookMask::all()
    );
    assert!(InputRoutePolicy::UI_ONLY.camera_look.is_empty());
    let mut stack = ActivatableStack::new(&mut tree, hud, base).unwrap();
    let scope = tree
        .scope_tree()
        .scope_for(hud, ScopeKind::ActiveStack)
        .unwrap();
    assert_eq!(stack.active_node(), hud);
    assert_eq!(
        tree.input_route_policy(surface, pause),
        CoreRoutePolicy::EngineOnly
    );
    tree.set_control_keys(pause, ControlKeys::F2);
    assert!(tree.set_focus_in(surface, pause));
    assert_eq!(
        tree.dispatch(surface, function_key(2), Default::default())
            .verdict,
        RoutingVerdict::PassToEngine
    );

    assert_eq!(
        stack.push(&mut tree, studio, InputRoutePolicy::UI_ONLY),
        Err(StackError::InvalidLayer)
    );
    stack.push(&mut tree, pause, inventory).unwrap();
    assert_eq!(stack.active_node(), pause);
    assert_eq!(stack.input_route_policy(), inventory);
    assert_eq!(
        tree.input_route_policy(surface, hud),
        CoreRoutePolicy::UiThenEngine
    );
    assert_eq!(
        tree.scope_record(scope).unwrap().policy.input_route_policy,
        CoreRoutePolicy::UiThenEngine
    );
    assert_eq!(
        tree.dispatch(surface, function_key(2), Default::default())
            .verdict,
        RoutingVerdict::ControlDefault
    );

    let dialog = Layer::new(confirm, LayerKind::Modal).with(|layer| layer.anchor = Some(pause));
    tree.open_layer(surface, dialog).unwrap();
    stack
        .push(&mut tree, confirm, InputRoutePolicy::UI_ONLY)
        .unwrap();
    assert_eq!(stack.active_node(), confirm);
    assert_eq!(
        tree.input_route_policy(surface, confirm),
        CoreRoutePolicy::UiOnly
    );
    assert!(tree.set_focus_in(surface, confirm));
    assert!(
        tree.dispatch(surface, unused_key(), Default::default())
            .consumed
    );
    assert_eq!(
        tree.input_route_policy(surface, studio),
        CoreRoutePolicy::UiThenEngine
    );
    assert!(tree.modal_allows(surface, studio));
    assert!(tree.set_focus_in(surface, studio));
    let studio_response = tree.dispatch(surface, unused_key(), Default::default());
    assert_eq!(studio_response.verdict, RoutingVerdict::ControlDefault);
    assert!(!studio_response.consumed);
    stack
        .set_base_policy(&mut tree, InputRoutePolicy::GAME_AND_UI)
        .unwrap();
    assert_eq!(stack.input_route_policy(), InputRoutePolicy::UI_ONLY);
    assert_eq!(
        tree.input_route_policy(surface, confirm),
        CoreRoutePolicy::UiOnly
    );

    // Reopening the same retained node produces a new Core presentation generation.
    assert!(tree.close_layer(confirm));
    tree.open_layer(surface, dialog).unwrap();
    stack.refresh(&mut tree).unwrap();
    assert_eq!(stack.active_node(), pause);
    assert_eq!(stack.input_route_policy(), inventory);
    assert!(tree.close_layer(confirm));
    assert_eq!(stack.pop(&mut tree).unwrap(), Some(pause));
    assert_eq!(stack.pop(&mut tree).unwrap(), None);
    assert_eq!(stack.input_route_policy(), InputRoutePolicy::GAME_AND_UI);
    assert_eq!(
        tree.input_route_policy(surface, hud),
        CoreRoutePolicy::UiThenEngine
    );
    stack.set_base_policy(&mut tree, base).unwrap();
    assert_eq!(stack.input_route_policy(), base);
    assert_eq!(
        tree.input_route_policy(surface, hud),
        CoreRoutePolicy::EngineOnly
    );

    stack.detach(&mut tree).unwrap();
    assert!(tree.scope_record(scope).is_none());
    assert_eq!(
        tree.input_route_policy(surface, hud),
        CoreRoutePolicy::UiThenEngine
    );
}

#[test]
fn refreshing_sibling_stacks_preserves_the_presenters_default_input_route() {
    let mut tree = UiTree::new();
    let surface = node(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 120.0));
    let hud = node(&mut tree, Some(surface), Rect::new(0.0, 0.0, 120.0, 120.0));
    let studio = node(
        &mut tree,
        Some(surface),
        Rect::new(120.0, 0.0, 120.0, 120.0),
    );
    let panel = node(&mut tree, Some(hud), Rect::new(0.0, 0.0, 90.0, 90.0));
    let seat = SeatId::PRIMARY;
    let mut hud_stack = ActivatableStack::new(&mut tree, hud, InputRoutePolicy::GAME_ONLY).unwrap();
    let mut studio_stack =
        ActivatableStack::new(&mut tree, studio, InputRoutePolicy::UI_ONLY).unwrap();

    assert!(tree.set_seat_default_scope(seat, Some(studio)));
    let assert_studio_dispatch = |tree: &mut UiTree| {
        assert_eq!(tree.focused_for_seat(seat), None);
        assert_eq!(tree.seat_default_scope(seat), Some(studio));
        for event in [
            unused_key(),
            InputEvent::Confirm {
                device: ActiveInputDevice::Gamepad,
                seat,
            },
        ] {
            let response = tree.dispatch(surface, event, Default::default());
            assert_eq!(response.verdict, RoutingVerdict::ControlDefault);
            assert!(response.consumed);
        }
    };
    assert_studio_dispatch(&mut tree);
    hud_stack.refresh(&mut tree).unwrap();
    assert_studio_dispatch(&mut tree);
    studio_stack.refresh(&mut tree).unwrap();
    hud_stack.refresh(&mut tree).unwrap();
    assert_studio_dispatch(&mut tree);

    hud_stack
        .push(&mut tree, panel, InputRoutePolicy::GAME_ONLY)
        .unwrap();
    assert_eq!(tree.seat_default_scope(seat), Some(panel));
    studio_stack.refresh(&mut tree).unwrap();
    assert_eq!(tree.seat_default_scope(seat), Some(panel));
    assert_eq!(
        tree.dispatch(surface, unused_key(), Default::default())
            .verdict,
        RoutingVerdict::PassToEngine
    );
    tree.retire_occupant(panel).unwrap();
    hud_stack.refresh(&mut tree).unwrap();
    assert_eq!(tree.seat_default_scope(seat), Some(hud));
    hud_stack.detach(&mut tree).unwrap();
    assert_studio_dispatch(&mut tree);
}

#[test]
fn stack_refresh_retires_reused_seat_routes_and_shared_chat() {
    let mut tree = UiTree::new();
    let bounds = Rect::new(0.0, 0.0, 100.0, 100.0);
    let hud = node(&mut tree, None, bounds);
    let chat_root = node(&mut tree, Some(hud), bounds);
    let primary = SeatId::PRIMARY;
    let secondary = SeatId(7);
    let mut stack = ActivatableStack::new(&mut tree, hud, InputRoutePolicy::GAME_ONLY).unwrap();
    let mut chat = ChatOverlay::new(
        &mut tree,
        &stack,
        chat_root,
        ChatTiming {
            hold_seconds: 0.0,
            fade_in_seconds: 0.0,
            fade_out_seconds: 0.0,
        },
    )
    .unwrap();
    stack
        .set_base_policy_for_seat(&mut tree, secondary, InputRoutePolicy::GAME_AND_UI)
        .unwrap();
    for seat in [primary, secondary] {
        assert!(
            chat.set_open_for_seat(&mut tree, &mut stack, seat, true)
                .unwrap()
        );
        assert_eq!(tree.seat_default_scope(seat), Some(chat_root));
        assert_eq!(
            tree.input_route_policy_for_seat(hud, seat, hud),
            CoreRoutePolicy::UiOnly
        );
    }

    tree.retire_input_seat(secondary);
    assert!(tree.set_seat_default_scope(secondary, Some(hud)));
    stack.refresh(&mut tree).unwrap();
    assert_eq!(stack.active_node_for_seat(secondary), hud);
    assert_eq!(
        stack.input_route_policy_for_seat(secondary),
        InputRoutePolicy::GAME_ONLY
    );
    assert_eq!(tree.seat_default_scope(secondary), Some(hud));
    let routed = tree.dispatch(
        hud,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat: secondary,
        },
        Default::default(),
    );
    assert_eq!(routed.verdict, RoutingVerdict::PassToEngine);
    assert!(!routed.consumed);
    assert_eq!(
        stack.handle_cancel(&mut tree, secondary),
        Ok(CancelOutcome::Popped(None))
    );
    assert!(!chat.project_for_seat(&stack, secondary).open);
    assert!(chat.project(&stack).open);
    assert_eq!(stack.input_route_policy(), InputRoutePolicy::UI_ONLY);
    assert_eq!(
        tree.style(chat_root).unwrap().pointer_filter,
        PointerFilter::Pass
    );
    assert!(
        chat.set_open_for_seat(&mut tree, &mut stack, secondary, true)
            .unwrap()
    );

    tree.retire_input_seat(primary);
    tree.retire_input_seat(secondary);
    stack.refresh(&mut tree).unwrap();
    assert_eq!(stack.active_node(), hud);
    assert_eq!(tree.seat_default_scope(primary), None);
    assert_eq!(tree.seat_default_scope(secondary), None);
    assert_eq!(
        tree.style(chat_root).unwrap().pointer_filter,
        PointerFilter::IgnoreTree
    );
}

#[test]
fn reused_seat_inherits_the_constructor_route_in_stack_and_dispatch() {
    for (policy, consumed) in [
        (InputRoutePolicy::UI_ONLY, true),
        (InputRoutePolicy::GAME_AND_UI, false),
    ] {
        let mut tree = UiTree::new();
        let hud = node(&mut tree, None, Rect::new(0.0, 0.0, 100.0, 100.0));
        let menu = node(&mut tree, Some(hud), Rect::new(0.0, 0.0, 50.0, 50.0));
        let seat = SeatId(7);
        let mut stack = ActivatableStack::new(&mut tree, hud, policy).unwrap();
        let dispatch = |tree: &mut UiTree| {
            tree.dispatch(
                hud,
                InputEvent::Confirm {
                    device: ActiveInputDevice::Gamepad,
                    seat,
                },
                Default::default(),
            )
        };
        assert!(tree.set_seat_default_scope(seat, Some(hud)));
        assert_eq!(stack.input_route_policy_for_seat(seat), policy);
        let response = dispatch(&mut tree);
        assert_eq!(response.verdict, RoutingVerdict::ControlDefault);
        assert_eq!(response.consumed, consumed);

        let retired = tree.seat_stamp(seat);
        stack
            .set_base_policy_for_seat(&mut tree, seat, InputRoutePolicy::GAME_ONLY)
            .unwrap();
        assert_eq!(
            stack.input_route_policy_for_seat(seat),
            InputRoutePolicy::GAME_ONLY
        );
        assert_eq!(dispatch(&mut tree).verdict, RoutingVerdict::PassToEngine);

        tree.retire_input_seat(seat);
        assert!(!tree.is_seat_stamp_live(retired));
        assert!(tree.set_seat_default_scope(seat, Some(hud)));
        stack.refresh(&mut tree).unwrap();
        assert_eq!(stack.input_route_policy_for_seat(seat), policy);
        let response = dispatch(&mut tree);
        assert_eq!(response.verdict, RoutingVerdict::ControlDefault);
        assert_eq!(response.consumed, consumed);

        stack
            .push_for_seat(&mut tree, seat, menu, InputRoutePolicy::GAME_ONLY)
            .unwrap();
        assert_eq!(dispatch(&mut tree).verdict, RoutingVerdict::PassToEngine);
        assert_eq!(stack.pop_for_seat(&mut tree, seat).unwrap(), Some(menu));
        assert_eq!(stack.input_route_policy_for_seat(seat), policy);
        assert_eq!(dispatch(&mut tree).consumed, consumed);
    }
}

#[test]
fn detaching_a_retired_stack_seat_preserves_its_replacement_scope() {
    let mut tree = UiTree::new();
    let bounds = Rect::new(0.0, 0.0, 100.0, 100.0);
    let hud = node(&mut tree, None, bounds);
    let previous = node(&mut tree, Some(hud), bounds);
    let menu = node(&mut tree, Some(hud), bounds);
    let seat = SeatId(7);
    let mut stack = ActivatableStack::new(&mut tree, hud, InputRoutePolicy::GAME_ONLY).unwrap();
    assert!(tree.set_seat_default_scope(seat, Some(previous)));
    stack
        .push_for_seat(&mut tree, seat, menu, InputRoutePolicy::UI_ONLY)
        .unwrap();
    assert_eq!(tree.seat_default_scope(seat), Some(menu));

    tree.retire_input_seat(seat);
    assert!(tree.set_seat_default_scope(seat, Some(menu)));
    stack.detach(&mut tree).unwrap();
    assert_eq!(tree.seat_default_scope(seat), Some(menu));
}

#[test]
fn stack_prunes_rebound_layer_and_cannot_mutate_another_tree() {
    let mut tree = UiTree::new();
    let mut other = UiTree::new();
    let bounds = Rect::new(0.0, 0.0, 100.0, 100.0);
    let hud = node(&mut tree, None, bounds);
    let overlay = node(&mut tree, Some(hud), bounds);
    let other_hud = node(&mut other, None, bounds);
    let mut stack = ActivatableStack::new(&mut tree, hud, InputRoutePolicy::GAME_ONLY).unwrap();
    let _other_stack =
        ActivatableStack::new(&mut other, other_hud, InputRoutePolicy::GAME_AND_UI).unwrap();
    stack
        .push(&mut tree, overlay, InputRoutePolicy::UI_ONLY)
        .unwrap();

    assert_eq!(stack.detach(&mut other), Err(StackError::HudUnavailable));
    assert_eq!(
        other.input_route_policy(other_hud, other_hud),
        CoreRoutePolicy::UiThenEngine
    );
    assert_eq!(
        tree.input_route_policy(hud, overlay),
        CoreRoutePolicy::UiOnly
    );
    tree.retire_occupant(overlay).unwrap();
    stack.refresh(&mut tree).unwrap();
    assert_eq!(stack.active_node(), hud);
    assert_eq!(
        tree.input_route_policy(hud, overlay),
        CoreRoutePolicy::EngineOnly
    );
}

fn prompt(visual_id: &str, accessible_id: &str) -> InputPrompt {
    InputPrompt {
        visual_id: visual_id.into(),
        accessible_id: accessible_id.into(),
    }
}

#[test]
fn action_bar_resolves_context_and_live_device_prompt_ids() {
    let action = ActionId(1);
    let mut bar = InputActionBar::default();
    let contexts = [ContextTag("confirm".into()), ContextTag("inventory".into())];
    for (device, visual, accessible) in [
        (PromptDevice::KeyboardMouse, "key.e", "key.e.label"),
        (PromptDevice::GamepadXbox, "xbox.a", "xbox.a.label"),
        (
            PromptDevice::GamepadPlayStation,
            "ps.cross",
            "ps.cross.label",
        ),
        (PromptDevice::GamepadSwitch, "switch.b", "switch.b.label"),
        (PromptDevice::Touch, "touch.tap", "touch.tap.label"),
    ] {
        assert_eq!(
            bar.bind(None, action, device, prompt(visual, accessible)),
            None
        );
    }
    for (context, visual, accessible) in [
        (&contexts[0], "ps.square", "ps.square.label"),
        (&contexts[1], "ps.circle", "ps.circle.label"),
    ] {
        assert_eq!(
            bar.bind(
                Some(context.clone()),
                action,
                PromptDevice::GamepadPlayStation,
                prompt(visual, accessible)
            ),
            None
        );
    }

    let mut tree = UiTree::new();
    let bounds = Rect::new(0.0, 0.0, 100.0, 80.0);
    let surface = node(&mut tree, None, bounds);
    let inventory = node(&mut tree, Some(surface), bounds);
    let confirm = node(&mut tree, Some(surface), bounds);
    let mount_lifetime = Arc::new(());
    tree.set_mount_interaction_limits(surface, Arc::downgrade(&mount_lifetime), 4, 4)
        .unwrap();
    tree.set_key_context(inventory, Some(contexts[1].clone()));
    tree.set_key_context(confirm, Some(contexts[0].clone()));
    let seat = SeatId::PRIMARY;
    let mut stack = ActivatableStack::new(&mut tree, surface, InputRoutePolicy::GAME_ONLY).unwrap();
    let resolve = |tree: &UiTree, stack: &ActivatableStack| {
        bar.resolve_active(tree, stack, seat, action).unwrap()
    };
    assert_eq!(resolve(&tree, &stack), &prompt("key.e", "key.e.label"));
    stack
        .push(&mut tree, inventory, InputRoutePolicy::GAME_AND_UI)
        .unwrap();
    for (family, visual, accessible) in [
        (ControllerGlyphFamily::Xbox, "xbox.a", "xbox.a.label"),
        (
            ControllerGlyphFamily::PlayStation,
            "ps.circle",
            "ps.circle.label",
        ),
        (
            ControllerGlyphFamily::Nintendo,
            "switch.b",
            "switch.b.label",
        ),
    ] {
        tree.set_controller_glyph_family_for_seat(seat, family);
        let _ = tree.dispatch(
            surface,
            InputEvent::Confirm {
                device: ActiveInputDevice::Gamepad,
                seat,
            },
            Default::default(),
        );
        assert_eq!(resolve(&tree, &stack), &prompt(visual, accessible));
    }
    tree.set_controller_glyph_family_for_seat(seat, ControllerGlyphFamily::PlayStation);
    let dialog = Layer::new(confirm, LayerKind::Modal).with(|layer| layer.anchor = Some(inventory));
    tree.open_layer(surface, dialog).unwrap();
    stack
        .push(&mut tree, confirm, InputRoutePolicy::UI_ONLY)
        .unwrap();
    assert_eq!(
        resolve(&tree, &stack),
        &prompt("ps.square", "ps.square.label")
    );
    assert!(tree.close_layer(confirm));
    stack.refresh(&mut tree).unwrap();
    assert_eq!(
        resolve(&tree, &stack),
        &prompt("ps.circle", "ps.circle.label")
    );
    assert_eq!(stack.pop(&mut tree).unwrap(), Some(inventory));
    assert_eq!(
        resolve(&tree, &stack),
        &prompt("ps.cross", "ps.cross.label")
    );
    let _ = tree.dispatch(
        surface,
        PointerPhase::Down(PointerButton::Primary).at(PointerId::Touch(1), [10.0; 2]),
        Default::default(),
    );
    assert_eq!(
        resolve(&tree, &stack),
        &prompt("touch.tap", "touch.tap.label")
    );
    let _ = tree.dispatch(surface, unused_key(), Default::default());
    assert_eq!(resolve(&tree, &stack), &prompt("key.e", "key.e.label"));
    assert_eq!(
        bar.resolve(&contexts[1..], action, PromptDevice::GamepadPlayStation),
        Some(&prompt("ps.circle", "ps.circle.label"))
    );
    assert!(
        bar.resolve(&contexts, ActionId(2), PromptDevice::Touch)
            .is_none()
    );
}

#[test]
fn hud_clamps_21_by_9_and_32_by_9_and_anchors_against_the_safe_rect() {
    let hud = HudRoot::default();
    for (width, left) in [(2520.0, 300.0), (3840.0, 960.0)] {
        let viewport = Rect::new(10.0, 20.0, width, 1080.0);
        let safe = hud
            .safe_rect(
                viewport,
                Edges {
                    left: 80.0,
                    right: 20.0,
                    ..Edges::default()
                },
            )
            .unwrap();
        assert_eq!(safe, Rect::new(left + 10.0, 20.0, 1920.0, 1080.0));
        let anchored = HudAnchor::BottomRight
            .place(
                safe,
                [200.0, 50.0],
                Edges {
                    right: 32.0,
                    bottom: 24.0,
                    ..Edges::default()
                },
            )
            .unwrap();
        assert_eq!(anchored, Rect::new(safe.x + 1688.0, 1026.0, 200.0, 50.0));
    }
}

#[test]
fn hud_respects_platform_insets_and_configured_aspect_in_logical_pixels() {
    let hud = HudRoot::new(1.5).unwrap();
    let mapping = UiScalePolicy::NativeDpi.resolve(
        [5040.0, 2160.0],
        2.0,
        1.0,
        Default::default(),
        Edges {
            left: 1200.0,
            right: 40.0,
            top: 160.0,
            bottom: 0.0,
        },
    );
    let safe = hud
        .safe_rect_for_viewport(ViewportMetrics::from(mapping))
        .unwrap();
    assert_eq!(safe, Rect::new(600.0, 80.0, 1500.0, 1000.0));
    assert_eq!(
        HudAnchor::Center.place(
            safe,
            [1800.0, 100.0],
            Edges {
                left: 10.0,
                right: 20.0,
                ..Edges::default()
            }
        ),
        Some(Rect::new(610.0, 530.0, 1470.0, 100.0))
    );
    assert!(HudRoot::new(f32::NAN).is_none());
    assert!(
        hud.safe_rect(
            safe,
            Edges {
                top: safe.height,
                ..Edges::default()
            }
        )
        .is_none()
    );
}

fn slot(fill: CooldownFill, charges: u16, recharge: f32) -> CooldownSlot {
    CooldownSlot::new(fill, NonZeroU16::new(charges).unwrap(), recharge, 0.5)
}

#[test]
fn hotbar_combines_charge_recharge_global_cooldown_pulse_and_selection() {
    let mut bar = Hotbar::new(
        vec![
            slot(CooldownFill::Radial, 2, 2.0),
            slot(CooldownFill::Linear, 1, 1.0),
        ],
        0.5,
    );
    assert!(bar.select(Some(0)));
    assert!(!bar.select(Some(2)));
    assert_eq!(bar.selected(), Some(0));
    assert!(bar.try_use(0));
    assert!(!bar.try_use(1));
    bar.tick(0.25);
    let active = bar.project(0).unwrap();
    assert_eq!(active.fill, CooldownFill::Radial);
    assert_eq!(active.charges, 1);
    assert_eq!(active.recharge_progress, 0.125);
    assert_eq!(active.gcd_progress, 0.5);
    assert!(active.selected);
    assert!(!active.ready);
    let other = bar.project(1).unwrap();
    assert_eq!(other.fill, CooldownFill::Linear);
    assert_eq!(other.recharge_progress, 1.0);
    assert_eq!(other.gcd_progress, 0.5);
    assert!(!other.ready);
    assert!(!other.selected);

    bar.tick(0.25);
    assert_eq!(bar.project(0).unwrap().ready_pulse, 1.0);
    assert!(bar.try_use(0));
    bar.tick(0.5);
    assert!(!bar.try_use(0));
    assert_eq!(bar.project(0).unwrap().gcd_progress, 1.0);
    assert_eq!(bar.project(1).unwrap().ready_pulse, 1.0);
    bar.tick(1.125);
    let restored = bar.project(0).unwrap();
    assert!(restored.ready);
    assert_eq!(restored.charges, 1);
    assert_eq!(restored.recharge_progress, 0.0625);
    assert_eq!(restored.ready_pulse, 0.75);
}

#[test]
fn cooldown_catches_up_multiple_charges_and_ignores_invalid_deltas() {
    let mut whole = slot(CooldownFill::Linear, 3, 0.25);
    let mut split = slot(CooldownFill::Linear, 3, 0.25);
    for slot in [&mut whole, &mut split] {
        for _ in 0..3 {
            assert!(slot.try_use());
        }
        assert!(!slot.try_use());
    }
    whole.tick(0.625);
    for _ in 0..5 {
        split.tick(0.125);
    }
    let halfway = split.project();
    assert_eq!(whole.project(), halfway);
    assert_eq!(halfway.charges, 2);
    assert_eq!(halfway.recharge_progress, 0.5);
    assert_eq!(halfway.ready_pulse, 0.25);
    for invalid in [f32::NAN, f32::INFINITY, -1.0] {
        whole.tick(invalid);
        assert_eq!(whole.project(), halfway);
    }
    whole.tick(f32::MAX);
    assert_eq!(whole.project().charges, 3);
    assert_eq!(whole.project().recharge_progress, 1.0);
    assert_eq!(whole.project().ready_pulse, 0.0);
}

#[test]
fn chat_fades_as_passive_and_resumes_or_closes_beneath_a_modal() {
    let mut tree = UiTree::new();
    let bounds = Rect::new(0.0, 0.0, 100.0, 100.0);
    let hud = node(&mut tree, None, bounds);
    let gameplay = node(&mut tree, Some(hud), bounds);
    let chat_root = node(&mut tree, Some(hud), bounds);
    let chat_message = node(&mut tree, Some(chat_root), bounds);
    let modal = node(&mut tree, None, Rect::new(50.0, 50.0, 40.0, 40.0));
    let dialog = Layer::new(modal, LayerKind::Modal);
    let modal_policy = InputRoutePolicy {
        cursor_lock: Some(CursorLock::Unlocked),
        ..InputRoutePolicy::UI_ONLY
    };
    let mut stack = ActivatableStack::new(&mut tree, hud, InputRoutePolicy::GAME_ONLY).unwrap();
    let mut chat = ChatOverlay::new(
        &mut tree,
        &stack,
        chat_root,
        ChatTiming {
            hold_seconds: 0.5,
            fade_in_seconds: 0.25,
            fade_out_seconds: 0.5,
        },
    )
    .unwrap();
    let point = [10.0; 2];
    assert_eq!(tree.hit_test(hud, point), Some(gameplay));
    chat.notify_message();
    chat.tick(&stack, 0.125);
    assert_eq!(chat.project(&stack).opacity, 0.5);
    chat.tick(&stack, 0.625);
    assert_eq!(chat.project(&stack).opacity, 0.5);
    assert_eq!(
        chat.project(&stack).pointer_filter,
        PointerFilter::IgnoreTree
    );
    assert_eq!(tree.hit_test(hud, point), Some(gameplay));

    assert!(chat.set_open(&mut tree, &mut stack, true).unwrap());
    assert_eq!(tree.hit_test(hud, point), Some(chat_message));
    assert_eq!(stack.input_route_policy(), InputRoutePolicy::UI_ONLY);
    chat.tick(&stack, 0.125);
    assert_eq!(chat.project(&stack).opacity, 1.0);

    tree.open_layer(hud, dialog).unwrap();
    stack.push(&mut tree, modal, modal_policy).unwrap();
    assert_eq!(stack.active_node(), modal);
    assert!(chat.project(&stack).open);
    assert_eq!(
        chat.project(&stack).pointer_filter,
        PointerFilter::IgnoreTree
    );
    assert_eq!(
        tree.style(chat_root).unwrap().pointer_filter,
        PointerFilter::IgnoreTree
    );
    assert_ne!(tree.hit_test(hud, point), Some(chat_message));
    assert!(tree.close_layer(modal));
    stack.refresh(&mut tree).unwrap();
    assert_eq!(stack.active_node(), chat_root);
    assert_eq!(tree.hit_test(hud, point), Some(chat_message));

    tree.open_layer(hud, dialog).unwrap();
    stack.push(&mut tree, modal, modal_policy).unwrap();
    assert!(chat.set_open(&mut tree, &mut stack, false).unwrap());
    assert!(!chat.project(&stack).open);
    assert_eq!(stack.active_node(), modal);
    assert_eq!(stack.input_route_policy(), modal_policy);
    chat.tick(&stack, 0.25);
    assert_eq!(chat.project(&stack).opacity, 0.5);
    assert!(tree.close_layer(modal));
    stack.refresh(&mut tree).unwrap();
    assert_eq!(stack.input_route_policy(), InputRoutePolicy::GAME_ONLY);
    assert_eq!(tree.hit_test(hud, point), Some(gameplay));
    chat.tick(&stack, 0.25);
    assert_eq!(chat.project(&stack).opacity, 0.0);
}
