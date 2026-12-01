use fret_core::{
    ActiveInputDevice, ChangeSource, InputEvent, NavDirection, NodeId, SeatId, UiAction, UiTree,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, UiValue,
    blueprint::parse_blueprint,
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
fn authored_links_resolve_duplicate_ids_inside_the_current_focus_scope() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let split_nested = store.key::<bool>("split_nested");
    assert!(store.set_typed(split_nested, true));
    let mut mounted = mount(
        &mut tree,
        &mut store,
        r##"
        template Main {
            box id=left focus-scope=#true forward-focus="#from" height=45 {
                button id=from width=20 height=20 nav-right="#ok"
                button id=nearest position=absolute inset-left=35 width=20 height=20
                button id=ok position=absolute inset-left=80 width=20 height=20
                box id=inner focus-scope="{split_nested}" position=absolute inset-left=125 {
                    button id=ok width=20 height=20
                }
            }
            box id=right focus-scope=#true forward-focus="#from" height=45 {
                button id=from width=20 height=20 nav-right="#ok"
                button id=nearest position=absolute inset-left=35 width=20 height=20
                button id=ok position=absolute inset-left=80 width=20 height=20
            }
        }
        "##,
    );
    let root = mounted.root();
    let [left, right]: [_; 2] = tree.children(root).try_into().unwrap();
    let [from_left, nearest, ok_left, _]: [_; 4] = tree.children(left).try_into().unwrap();
    let [from_right, _, ok_right]: [_; 3] = tree.children(right).try_into().unwrap();

    for (seat, scope, from, ok) in [
        (SeatId(1), left, from_left, ok_left),
        (SeatId(2), right, from_right, ok_right),
    ] {
        assert!(tree.set_focus_for_seat(root, seat, scope));
        assert_eq!(tree.focused_for_seat(seat), Some(from));
        assert_eq!(move_right(&mut tree, root, seat), Some(ok));
    }

    for (split, expected) in [(false, nearest), (true, ok_left)] {
        assert!(store.set_typed(split_nested, split));
        mounted.flush(&mut tree, &mut store).unwrap();
        assert!(tree.set_focus_for_seat(root, SeatId(1), from_left));
        assert_eq!(move_right(&mut tree, root, SeatId(1)), Some(expected));
        assert_eq!(tree.focused_for_seat(SeatId(2)), Some(ok_right));
    }
}

#[test]
fn directional_links_stay_in_their_keyed_row_under_a_shared_focus_scope() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let row_keys = UiValue::List([UiValue::I64(1), UiValue::I64(2)].into());
    assert!(store.set(rows, row_keys));
    let mounted = mount(
        &mut tree,
        &mut store,
        r##"
        template Main {
            box focus-scope=#true flex-direction=column {
                for id=rows item=row in="{rows}" key=self {
                    box id=row height=45 {
                        button id=start width=20 height=20 nav-right="#ok"
                        button id=nearest position=absolute inset-left=35 width=20 height=20
                        if "{row == 2}" {
                            button id=ok position=absolute inset-left=80 width=20 height=20
                        }
                    }
                }
            }
        }
        "##,
    );
    let root = mounted.root();
    let [first, second]: [_; 2] = tree.children(tree.children(root)[0]).try_into().unwrap();
    let [first_start, fallback]: [_; 2] = tree.children(first).try_into().unwrap();
    let [second_start, _, second_ok]: [_; 3] = tree.children(second).try_into().unwrap();
    let seat = SeatId(1);

    for (start, expected) in [(first_start, fallback), (second_start, second_ok)] {
        assert!(tree.set_focus_for_seat(root, seat, start));
        assert_eq!(move_right(&mut tree, root, seat), Some(expected));
    }
}

#[test]
fn explicit_seat_focus_reaches_timeline_markers_without_an_intermediate_animation() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(
        &mut tree,
        &mut store,
        r#"
        keyframes enter { at 0.125 { emit arrived; }; }
        keyframes partial { at 0.125 { emit partial; }; }
        style ".panel:focus-within" { animation enter "1s"; }
        style ".target:focus" { animation partial "1s"; }
        style ".target:focus:focus-visible" { animation enter "1s"; }
        template Main { box class=panel { button class=target on-animation-cancel=cancelled; }; }
        "#,
    );
    let root = mounted.root();
    let panel = tree.children(root)[0];
    let button = tree.children(panel)[0];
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
    let _ = tree.tick_animations(0.25);

    let mut sources: Vec<_> = store
        .drain_actions(&mut tree)
        .into_iter()
        .map(|action| match action {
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
            _ => panic!("unexpected action {action:?}"),
        })
        .collect();
    sources.sort_unstable();
    assert_eq!(sources, [panel, button]);
}

#[test]
fn authored_tooltips_detach_after_anchor_recycling_unless_explicitly_pinned() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount(
        &mut tree,
        &mut store,
        r##"
        template Main {
            button id=anchor width=40 height=20
            box id=hint layer=tooltip anchor="#anchor" placement=below-start width=80 height=20
            box id=pinned layer=tooltip anchor="#anchor" placement=right-start hide-when-detached=#false width=80 height=20
        }
        "##,
    );
    let [anchor, hint, pinned]: [_; 3] = tree.children(mounted.root()).try_into().unwrap();
    assert!(tree.layers().contains(hint));
    assert!(tree.layers().contains(pinned));

    tree.rotate_semantic_ids(anchor);

    assert!(!tree.layers().contains(hint));
    assert!(tree.layers().contains(pinned));
}
