use std::sync::Arc;

use fret_base::BaseRuntime;
use fret_core::behaviors::{Layer, LayerKind, PopupHopCredential};
use fret_core::input::PointerPhase;
use fret_core::text::TextLayoutCache;
use fret_core::{
    ActionId, EditPhase, InputDeviceId, InputEvent, NodeId, NodeKind, NodeStyle,
    PhysicalSequenceId, PointerButton, PointerId, ScrollPhase, ScrollSample, ScrollSessionState,
    ScrollSourceId, SequencePhase, UiAction, UiTree,
};
use fret_data::{DataStore, parse_blueprint, patch::EnvironmentScope};
use fret_render::{Rect, UiSurface};

use super::{HostWindowId, HostedSurface, ModalInputLock, SurfaceId};
use crate::session::popup::authorizes_popup_hop;

mod privacy;
mod transfers;

#[test]
fn mount_modal_retires_its_drag_pan_and_momentum_during_native_popup_routing() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let value = store.path("amount");
    assert!(store.set(value, 20.0.into()));
    let mut base = BaseRuntime::default();
    let blueprint = parse_blueprint(r#"
@fret(1)
template Main {
    box { width: 100%; height: 100%; gap: 10px; }
}
template PaneA {
    box {
        width: 100px; height: 160px; flex-direction: "column";
        drag_number {
            value <=> amount
            box @part(handle) { key: "drag"; width: 80px; height: 24px; }
            text_input @part(input) { width: 14px; height: 24px; }
        }
        scroll_view { key: "pan-a"; scroll-axis: "vertical"; width: 90px; height: 48px; flex-direction: "column";
            box { key: "click-a"; width: 90px; height: 200px; flex-shrink: 0; }
        }
        scroll_view { key: "momentum"; scroll-axis: "vertical"; width: 90px; height: 48px; flex-direction: "column";
            box { width: 90px; height: 200px; flex-shrink: 0; }
        }
    }
}
template PaneB {
    box {
        width: 100px; height: 160px; flex-direction: "column";
        scroll_view { key: "pan-b"; scroll-axis: "vertical"; width: 90px; height: 48px; flex-direction: "column";
            box { key: "click-b"; width: 90px; height: 200px; flex-shrink: 0; }
        }
        scroll_view { key: "wheel"; scroll-axis: "vertical"; width: 90px; height: 48px; flex-direction: "column";
            box { width: 90px; height: 200px; flex-shrink: 0; }
        }
    }
}
"#).unwrap();
    let mount = base
        .mount(
            &mut tree,
            &mut store,
            blueprint.clone(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let mut panes = ["PaneA", "PaneB"].map(|template| {
        let pane = base
            .mount(
                &mut tree,
                &mut store,
                blueprint.clone(),
                template,
                fret_data::patch::MountOptions {
                    environment: EnvironmentScope::Shared(mount.root()),
                    ..Default::default()
                },
            )
            .unwrap();
        tree.append_child(mount.root(), pane.root()).unwrap();
        pane
    });
    let [a, b] = panes.each_ref().map(|pane| pane.root());
    let mut ui = HostedSurface::new(tree, store, base, mount.root());
    let root = ui.root;
    ui.tree.set_reduced_motion(true);
    let mut text = TextLayoutCache::new();
    ui.flush_with_mount_deltas(&mut text, &mut panes, |_, _, _, _| {})
        .unwrap();
    ui.layout(
        UiSurface::ScreenOverlay {
            width: 240.0,
            height: 180.0,
            scale_factor: 1.0,
        },
        &mut text,
    );
    let [drag, pan_a, pan_b, momentum, wheel, click_a, click_b] = [
        "drag", "pan-a", "pan-b", "momentum", "wheel", "click-a", "click-b",
    ]
    .map(|key| ui.tree.find_by_key(root, key).unwrap());
    let owners = [Arc::new(()), Arc::new(())];
    for (node, owner) in [a, b].into_iter().zip(&owners) {
        ui.tree
            .set_mount_interaction_limits(node, Arc::downgrade(owner), 4, 4)
            .unwrap();
    }
    for node in [drag, click_a, click_b] {
        ui.tree.set_click_action(node, Some(ActionId(700)));
    }
    let point = |node| {
        let bounds = ui.tree.visual_bounds(node).unwrap();
        [
            bounds.x + 12.0,
            bounds.y + 30.0_f32.min(bounds.height * 0.5),
        ]
    };
    let [drag_at, a_at, b_at, momentum_at, wheel_at] =
        [drag, pan_a, pan_b, momentum, wheel].map(point);
    let mouse = PointerId::Mouse;
    let finger_a = PointerId::Touch(10);
    let finger_b = PointerId::Touch(20);
    let primary = PointerButton::Primary;
    let dispatch = |ui: &mut HostedSurface, event| {
        ui.controls
            .dispatch(&mut ui.tree, &mut ui.store, root, event, Default::default())
    };
    dispatch(&mut ui, PointerPhase::Down(primary).at(mouse, drag_at));
    let drag_to = [drag_at[0] + 20.0, drag_at[1]];
    dispatch(&mut ui, PointerPhase::Move([20.0, 0.0]).at(mouse, drag_to));
    let start_pan = |ui: &mut HostedSurface, id, at: [f32; 2], scroller, target| {
        assert_eq!(
            ui.tree.scroll_limit(scroller),
            [0.0, 152.0],
            "scroller {:?}, child {:?}",
            ui.tree.bounds(scroller),
            ui.tree.bounds(target)
        );
        let down = dispatch(ui, PointerPhase::Down(primary).at(id, at));
        assert_eq!(down.target, Some(target), "scroller {scroller:?} at {at:?}");
        let gesture = ui.tree.pointer_gesture(root, id, primary).unwrap();
        let to = [at[0], at[1] - 12.0];
        dispatch(ui, PointerPhase::Move([0.0, -12.0]).at(id, to));
        assert_eq!(
            ui.tree.gesture_arena().sequence(gesture).unwrap().phase,
            SequencePhase::Won
        );
        (gesture, to)
    };
    let (pan_a_gesture, a_to) = start_pan(&mut ui, finger_a, a_at, pan_a, click_a);
    let (pan_b_gesture, b_to) = start_pan(&mut ui, finger_b, b_at, pan_b, click_b);
    assert_eq!(ui.tree.pointer_capture(mouse).unwrap().target, drag);
    assert_eq!(ui.tree.pointer_capture(finger_a).unwrap().target, pan_a);
    assert_eq!(ui.tree.pointer_capture(finger_b).unwrap().target, pan_b);
    let initial = ui.store.drain_actions(&mut ui.tree);
    let tx = initial
        .iter()
        .find_map(|action| match action {
            UiAction::SetPath {
                tx,
                phase: EditPhase::Begin,
                path,
                ..
            } if *path == value => Some(*tx),
            _ => None,
        })
        .expect("drag did not start an edit");
    assert!(initial.iter().any(|action| matches!(action, UiAction::SetPath { tx: id, phase: EditPhase::Live, .. } if *id == tx)));

    let source = |device| ScrollSourceId {
        device: InputDeviceId(device),
        pointer: mouse,
        sequence: PhysicalSequenceId(11),
    };
    let scroll = |ui: &mut HostedSurface, device, point, time_ms: u64, phase, dy| {
        ui.tree.dispatch_scroll_sample(
            root,
            ScrollSample {
                source: source(device),
                phase,
                delta: [0.0, dy],
                point,
                time_ns: time_ms * 1_000_000,
            },
        )
    };
    for (ms, phase, dy) in [
        (1, ScrollPhase::Started, 7.0),
        (2, ScrollPhase::Ended, 0.0),
        (3, ScrollPhase::Moved, 5.0),
    ] {
        assert!(scroll(&mut ui, 1, momentum_at, ms, phase, dy).consumed);
    }
    assert_eq!(
        ui.tree.scroll_session_state(root, source(1)),
        Some(ScrollSessionState::NativeMomentum)
    );
    assert_eq!(
        [pan_a, pan_b, momentum, wheel].map(|node| ui.tree.scroll_offset(node)[1]),
        [12.0, 12.0, 12.0, 0.0]
    );

    let modal = ui
        .tree
        .spawn_child(a, NodeKind::Box, NodeStyle::default())
        .unwrap();
    ui.tree
        .node_mut(modal)
        .unwrap()
        .set_bounds(Rect::new(10.0, 24.0, 65.0, 70.0))
        .unwrap();
    let opener = ui
        .tree
        .spawn_child(modal, NodeKind::Box, NodeStyle::default())
        .unwrap();
    ui.tree
        .node_mut(opener)
        .unwrap()
        .set_bounds(Rect::new(14.0, 28.0, 30.0, 20.0))
        .unwrap();
    let popup = || {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.node_mut(root)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, 80.0, 40.0))
            .unwrap();
        HostedSurface::new(tree, Default::default(), Default::default(), root)
    };
    let [p_ui, q_ui, sibling_ui] = [(); 3].map(|_| popup());
    let [m, p, q, sibling] = [
        HostWindowId::PRIMARY,
        HostWindowId(2),
        HostWindowId(3),
        HostWindowId(4),
    ];
    let pane = SurfaceId(7);
    let lock = ModalInputLock {
        window: m,
        pane: Some(pane),
    };
    let credential = |id: HostWindowId,
                      child: &HostedSurface,
                      parent: &HostedSurface,
                      node: NodeId| PopupHopCredential {
        presented: true,
        tree: child.tree.id(),
        surface_root: child.root,
        logical_opener: parent.tree.occupant_id(node).unwrap(),
        opening_generation: id.0,
    };
    let sibling_edge = credential(sibling, &sibling_ui, &ui, drag);
    assert!(authorizes_popup_hop(
        sibling_edge,
        sibling,
        &sibling_ui,
        &ui
    ));
    ui.tree
        .open_layer(
            root,
            Layer::new(modal, LayerKind::Modal).with(|layer| layer.anchor = Some(a)),
        )
        .unwrap();
    let p_edge = credential(p, &p_ui, &ui, opener);
    let q_edge = credential(q, &q_ui, &p_ui, p_ui.root);
    let route = |hop| {
        let (edge, owner, pane, child, parent) = match hop {
            hop if hop == p => (p_edge, m, pane, &p_ui, &ui),
            hop if hop == q => (q_edge, p, SurfaceId(8), &q_ui, &p_ui),
            hop if hop == sibling => (sibling_edge, m, pane, &sibling_ui, &ui),
            _ => return None,
        };
        authorizes_popup_hop(edge, hop, child, parent).then_some((owner, pane))
    };
    assert!(!lock.blocks_window(p, route));
    assert!(!lock.blocks_window(q, route));
    assert!(lock.blocks_window(sibling, route));
    assert!(ui.tree.pointer_capture(mouse).is_none());
    assert!(ui.tree.pointer_capture(finger_a).is_none());
    assert_eq!(
        ui.tree
            .gesture_arena()
            .sequence(pan_a_gesture)
            .unwrap()
            .phase,
        SequencePhase::Cancelled
    );
    assert_eq!(
        ui.tree
            .gesture_arena()
            .sequence(pan_b_gesture)
            .unwrap()
            .phase,
        SequencePhase::Won
    );
    assert_eq!(
        ui.tree.scroll_session_state(root, source(1)),
        Some(ScrollSessionState::RetiredTail)
    );

    dispatch(&mut ui, PointerPhase::Up(primary).at(mouse, drag_to));
    assert!(scroll(&mut ui, 2, wheel_at, 4, ScrollPhase::Started, 7.0).consumed);
    dispatch(&mut ui, InputEvent::PointerCancel { id: mouse });
    dispatch(
        &mut ui,
        PointerPhase::Move([0.0, -9.0]).at(finger_a, [a_to[0], a_to[1] - 9.0]),
    );
    dispatch(&mut ui, PointerPhase::Up(primary).at(finger_a, a_to));
    assert!(scroll(&mut ui, 1, wheel_at, 5, ScrollPhase::Moved, 90.0).consumed);
    assert!(scroll(&mut ui, 2, wheel_at, 6, ScrollPhase::Moved, 3.0).consumed);
    let b_final = [b_to[0], b_to[1] - 9.0];
    dispatch(
        &mut ui,
        PointerPhase::Move([0.0, -9.0]).at(finger_b, b_final),
    );
    dispatch(&mut ui, PointerPhase::Up(primary).at(finger_b, b_final));
    let offsets = [pan_a, pan_b, momentum, wheel].map(|node| ui.tree.scroll_offset(node)[1]);
    assert_eq!(offsets, [12.0, 21.0, 12.0, 10.0]);
    assert_eq!(
        ui.tree.scroll_session_state(root, source(1)),
        Some(ScrollSessionState::RetiredTail)
    );
    assert_eq!(
        ui.tree.scroll_session_state(root, source(2)),
        Some(ScrollSessionState::Direct)
    );
    assert!(ui.tree.pointer_captures().next().is_none());
    let actions = ui.store.drain_actions(&mut ui.tree);
    assert!(
        matches!(actions.as_slice(), [UiAction::SetPath { tx: id, phase: EditPhase::Cancel, .. }] if *id == tx),
        "{actions:?}"
    );
    assert_eq!(ui.store.get(value), Some(&20.0.into()));
    println!(
        "(a) cancel=1 clicks=0 popup_hops=2 popup_denials=1 offsets(A, B, momentum, wheel)={offsets:?}"
    );
}
