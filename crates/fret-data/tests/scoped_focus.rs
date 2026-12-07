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
        @fret(1)

        template Main {
            box &left {
                focus-scope: true
                forward-focus: "#from"
                height: 45px
                button &from {
                    width: 20px
                    height: 20px
                    nav-right: "#ok"
                }
                button &nearest {
                    position: "absolute"
                    inset-left: 35px
                    width: 20px
                    height: 20px
                }
                button &ok {
                    position: "absolute"
                    inset-left: 80px
                    width: 20px
                    height: 20px
                }
                box &inner {
                    focus-scope: split_nested
                    position: "absolute"
                    inset-left: 125px
                    button &ok {
                        width: 20px
                        height: 20px
                    }
                }
            }
            box &right {
                focus-scope: true
                forward-focus: "#from"
                height: 45px
                button &from {
                    width: 20px
                    height: 20px
                    nav-right: "#ok"
                }
                button &nearest {
                    position: "absolute"
                    inset-left: 35px
                    width: 20px
                    height: 20px
                }
                button &ok {
                    position: "absolute"
                    inset-left: 80px
                    width: 20px
                    height: 20px
                }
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
        @fret(1)

        template Main {
            box {
                focus-scope: true
                flex-direction: "column"
                for row in (rows) key (row.self) @key("rows") {
                    box &row {
                        height: 45px
                        button &start {
                            width: 20px
                            height: 20px
                            nav-right: "#ok"
                        }
                        button &nearest {
                            position: "absolute"
                            inset-left: 35px
                            width: 20px
                            height: 20px
                        }
                        if (row == 2) {
                            button &ok {
                                position: "absolute"
                                inset-left: 80px
                                width: 20px
                                height: 20px
                            }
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
        @fret(1)

        action arrived() = "arrived"
        action cancelled() = "cancelled"
        action partial() = "partial"
        keyframes enter {
            12.5% {
                emit arrived()
            }
        }
        keyframes partial {
            12.5% {
                emit partial()
            }
        }
        style (.panel:focus-within) {
            @animation(track: "enter", frames: "enter", duration: 1000.0ms, curve: "linear")
        }
        style (.target:focus) {
            @animation(track: "focus", frames: "partial", duration: 1000.0ms, curve: "linear")
        }
        style (.target:focus:focus-visible) {
            @animation(track: "focus", frames: "enter", duration: 1000.0ms, curve: "linear")
        }
        template Main {
            box {
                class: "panel"
                button {
                    class: "target"
                    on animation-cancel => emit cancelled()
                }
            }
        }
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
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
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
fn tooltips_survive_semantic_rotation_but_close_when_their_anchor_is_recycled() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount(
        &mut tree,
        &mut store,
        r#"
        @fret(1)

        template Main {
            button &anchor {
                width: 40px
                height: 20px
            }
            box &hint @anchor-to(&anchor) {
                layer: "tooltip"
                placement: "below-start"
                width: 80px
                height: 20px
            }
            box &pinned @anchor-to(&anchor) {
                layer: "tooltip"
                placement: "right-start"
                hide-when-detached: false
                width: 80px
                height: 20px
            }
        }
        "#,
    );
    let [anchor, hint, pinned]: [_; 3] = tree.children(mounted.root()).try_into().unwrap();
    assert!(tree.layers().contains(hint));
    assert!(tree.layers().contains(pinned));

    tree.rotate_semantic_ids(anchor);

    assert!(tree.layers().contains(hint));
    assert!(tree.layers().contains(pinned));

    tree.retire_occupant(anchor).unwrap();

    assert!(!tree.layers().contains(hint));
    assert!(!tree.layers().contains(pinned));
}
