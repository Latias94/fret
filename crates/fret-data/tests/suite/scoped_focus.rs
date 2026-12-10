use fret_core::{
    ActiveInputDevice, ChangeSource, FocusMode, InputEvent, NavDirection, NodeId, SeatId, UiAction,
    UiTree,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, UiValue, parse_blueprint,
    patch::{MountedBlueprint, mount_blueprint},
};

fn mount(tree: &mut UiTree, store: &mut DataStore, source: &str) -> MountedBlueprint {
    let mounted =
        mount_blueprint(tree, store, parse_blueprint(source).unwrap(), "Main", None).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([400.0, 200.0])));
    mounted
}

fn move_right(tree: &mut UiTree, root: NodeId, seat: SeatId) -> Option<NodeId> {
    tree.dispatch(
        root,
        InputEvent::Navigate {
            direction: NavDirection::Right,
            device: ActiveInputDevice::Gamepad,
            seat,
        },
        Default::default(),
    )
    .target
}

#[test]
fn authored_links_resolve_component_local_handles_per_seat() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount(
        &mut tree,
        &mut store,
        r#"@fret(1)
component Zone() {
    row(w: 120px, h: 45px, gap: 15px) @focus(scope: .roving) {
        button &start(w: 20px, h: 20px) @focus(right: &target)
        button &nearest(w: 20px, h: 20px)
        button &target(w: 20px, h: 20px)
    }
}
export component Main() {
    col &zones { Zone(); Zone() }
}
"#,
    );
    let root = mounted.root();
    let zones = mounted.named_node("zones").unwrap();
    let [left, right]: [_; 2] = tree.children(zones).try_into().unwrap();
    let [from_left, _, ok_left]: [_; 3] = tree.children(left).try_into().unwrap();
    let [from_right, _, ok_right]: [_; 3] = tree.children(right).try_into().unwrap();
    for node in tree
        .children(left)
        .iter()
        .chain(tree.children(right))
        .copied()
        .collect::<Vec<_>>()
    {
        tree.set_control_focus_mode(node, Some(FocusMode::All));
    }
    for (seat, scope, from, ok) in [
        (SeatId(1), left, from_left, ok_left),
        (SeatId(2), right, from_right, ok_right),
    ] {
        assert_eq!(tree.navigation_scope(from), scope);
        assert!(tree.set_focus_for_seat(root, seat, from));
        assert_eq!(move_right(&mut tree, root, seat), Some(ok));
    }
    assert_eq!(tree.focused_for_seat(SeatId(1)), Some(ok_left));
    assert_eq!(tree.focused_for_seat(SeatId(2)), Some(ok_right));
}

#[test]
fn directional_links_stay_in_their_keyed_row_under_a_shared_focus_scope() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    assert!(store.set(
        rows,
        UiValue::List([UiValue::I64(1), UiValue::I64(2)].into())
    ));
    let mut mounted = mount(
        &mut tree,
        &mut store,
        r#"@fret(1)
extern readonly rows: List<Int> = "rows"
export component Main() {
    col &scope @focus(scope: .trap) {
        for item in rows key item {
            row(w: 120px, h: 45px, gap: 15px) {
                button &start(w: 20px, h: 20px) @focus(right: &target, unavailable: .auto)
                button &nearest(w: 20px, h: 20px)
                if item == 2 { button &target(w: 20px, h: 20px) }
            }
        }
    }
}
"#,
    );
    let root = mounted.root();
    let scope = mounted.named_node("scope").unwrap();
    let [first, second]: [_; 2] = tree.children(scope).try_into().unwrap();
    let first_start = tree.children(first)[0];
    let fallback = tree.children(first)[1];
    let second_start = tree.children(second)[0];
    let second_nearest = tree.children(second)[1];
    let second_ok = tree.children(second)[2];
    for node in [
        first_start,
        fallback,
        second_start,
        second_nearest,
        second_ok,
    ] {
        tree.set_control_focus_mode(node, Some(FocusMode::All));
    }
    let seat = SeatId(1);

    for (start, expected) in [(first_start, fallback), (second_start, second_ok)] {
        assert!(tree.set_focus_for_seat(root, seat, start));
        assert_eq!(move_right(&mut tree, root, seat), Some(expected));
    }
    assert!(store.set(
        rows,
        UiValue::List([UiValue::I64(2), UiValue::I64(1)].into())
    ));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(scope), [second, first]);
    assert!(tree.set_focus_for_seat(root, seat, second_start));
    assert_eq!(move_right(&mut tree, root, seat), Some(second_ok));
}

#[test]
fn explicit_seat_focus_reaches_timeline_markers_without_an_intermediate_animation() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(
        &mut tree,
        &mut store,
        r#"@fret(1)
action arrived() = "arrived"
action partial() = "partial"
keyframes arrive { to { opacity: 1.0; emit arrived() } }
keyframes preview { to { opacity: 0.5; emit partial() } }
export component Main() {
    row &panel @visual_from(&target, .focused) {
        when .focused {
            @animation(frames: arrive, track: "enter", duration: 200ms, curve: .linear)
        }
        button &target(w: 40px, h: 20px) {
            when .focused && !.focus_visible {
                @animation(frames: preview, track: "focus", duration: 200ms, curve: .linear)
            }
            when .focused && .focus_visible {
                @animation(frames: arrive, track: "focus", duration: 200ms, curve: .linear)
            }
        }
    }
}
"#,
    );
    let root = mounted.root();
    let panel = mounted.named_node("panel").unwrap();
    let button = mounted.named_node("target").unwrap();
    tree.set_control_focus_mode(button, Some(FocusMode::All));
    let seat = SeatId(7);
    let _ = tree.dispatch(
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat,
        },
        Default::default(),
    );
    assert!(tree.set_focus_for_seat(root, seat, button));
    assert!(tree.focus_visible_for_seat(seat));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.animation_running(panel));
    assert!(tree.animation_running(button));
    assert!(tree.tick_animations(0.1));
    assert!(tree.pending_actions().is_empty());
    let _ = tree.tick_animations(0.15);

    let mut sources: Vec<_> = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .map(|event| match event {
            UiAction::Trigger {
                source,
                action,
                seat: origin,
                source_kind: ChangeSource::Programmatic,
                ..
            } => {
                assert_eq!(origin, seat);
                assert_eq!(store.action_interner().resolve(action), Some("arrived"));
                source
            }
            _ => panic!("unexpected action {event:?}"),
        })
        .collect();
    sources.sort_unstable();
    assert_eq!(sources, [panel, button]);
}

#[test]
fn anchored_portals_survive_semantic_rotation_but_close_when_their_anchor_is_recycled() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount(
        &mut tree,
        &mut store,
        r#"@fret(1)
export component Main() {
    stack &surface(w: 400px, h: 200px) @portal_host(space: .local, clip: .panel, modal: .local) {
        button &trigger(w: 40px, h: 20px)
        frame &hint(w: 80px, h: 20px) @portal(to: &surface)
            @anchor_to(&trigger, placement: .bottom_start)
        frame &pinned(w: 80px, h: 20px) @portal(to: &surface)
            @anchor_to(&trigger, placement: .right_start)
    }
}
"#,
    );
    let [anchor, hint, pinned] =
        ["trigger", "hint", "pinned"].map(|name| mounted.named_node(name).unwrap());
    let host = mounted.named_node("surface").unwrap();
    for portal in [hint, pinned] {
        assert_eq!(tree.portal_host(portal).unwrap().panel(), host);
        assert!(tree.layers().contains(portal));
    }
    tree.rotate_semantic_ids(anchor);
    assert!(tree.layers().contains(hint));
    assert!(tree.layers().contains(pinned));
    tree.retire_occupant(anchor).unwrap();
    assert!(!tree.layers().contains(hint));
    assert!(!tree.layers().contains(pinned));
}
