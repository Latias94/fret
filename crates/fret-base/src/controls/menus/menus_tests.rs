use fret_core::{
    EditMode, UiAction,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{WriterAuthority, parse_blueprint, patch::MountOptions};

use super::*;
use crate::{CONTROL_TAGS, WriteOutcome};

#[test]
fn radial_angle_is_in_radians_and_distance_is_in_pixels() {
    use std::f64::consts::FRAC_PI_2;

    let mut menu = Menus::new(ControlKind::RadialMenu);
    for angle in [
        UiValue::F64(FRAC_PI_2),
        UiValue::I64(90),
        UiValue::I64(-270),
        UiValue::U64(450),
    ] {
        menu.configure(|name| match name {
            "start-angle" => angle.clone(),
            "deadzone" => UiValue::Length(fret_core::layout::Length::Px(16.0)),
            "drag-through" => UiValue::Bool(true),
            "confirm-radius" => UiValue::Length(fret_core::layout::Length::Px(64.0)),
            _ => UiValue::Null,
        });
        assert_eq!(menu.start_angle, std::f32::consts::FRAC_PI_2);
        assert_eq!(menu.deadzone, 16.0);
        assert_eq!(menu.confirm_radius, Some(64.0));
    }
}

#[test]
fn radio_loser_settles_through_its_writer_authority() {
    let module = parse_blueprint(
        r#"
            @fret(1)
            struct Row { id: Int; checked: Bool }
            extern host_checked: Bool = "host_checked"
            extern next_checked: Bool = "next_checked"
            extern initial_rows: List<Row> = "initial_rows"
            state rows: List<Row> = initial_rows
            export component Main() {
                state mounted_checked: Bool = false
                menu {
                    frame &trigger(w: 100px, h: 32px) as export part trigger
                    col as export part content {
                        menu_item_radio &host(value <=> host_checked, h: 24px) as export part entry
                        menu_item_radio &projected(key: "projected", value <=> rows[0].checked, h: 24px) as export part entry
                        menu_item_radio &local(h: 24px) as export part entry
                        menu_item_radio &next(value <=> next_checked, h: 24px) as export part entry
                        menu_item_radio &mounted(value <=> mounted_checked, h: 24px) as export part entry
                    }
                }
            }
            "#,
    )
    .unwrap()
    .compile(CONTROL_TAGS)
    .unwrap();
    let row_model = |checked: bool| {
        UiValue::List([UiValue::List([1_i64.into(), checked.into()].into())].into())
    };

    for (loser_name, winner_name, transactional, compatible) in [
        ("host", "local", false, true),
        ("host", "next", false, true),
        ("projected", "local", true, true),
        ("projected", "local", false, true),
        ("projected", "mounted", false, true),
        ("host", "mounted", false, false),
        ("projected", "mounted", true, false),
    ] {
        let projected = loser_name == "projected";
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let host = store.path("host_checked");
        let next = store.path("next_checked");
        let seed = store.path("initial_rows");
        assert!(store.set(host, UiValue::Bool(!projected)));
        assert!(store.set(next, UiValue::Bool(false)));
        assert!(store.set(seed, row_model(projected)));
        let mut mount = module
            .mount(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let surface = mount.root();
        let rows = mount.state_path(None, "rows").unwrap();
        let mut base = BaseRuntime::default();
        if transactional {
            assert!(store.register_transactional_row_source(&mount, rows));
        }
        base.attach(&mut tree, &mut store, &mount).unwrap();
        let [trigger, loser, winner] = ["trigger", loser_name, winner_name].map(|name| {
            mount
                .named_node(name)
                .or_else(|| {
                    mount.live_nodes().find(|&node| {
                        mount
                            .active_prop(&store, node, "key")
                            .as_ref()
                            .and_then(UiValue::as_str)
                            == Some(name)
                    })
                })
                .unwrap()
        });
        let loser_id = base.control(loser).unwrap();
        let winner_id = base.control(winner).unwrap();
        let occupant = tree.occupant_id(loser).unwrap();
        let path = mount.write_binding(loser, "value").unwrap().path;
        let backing = if projected { rows } else { host };
        let original = store.get(backing).unwrap().clone();
        assert_eq!(store.get(path), Some(&UiValue::Bool(true)));
        assert_eq!(
            base.state(loser_id).unwrap().accepted_value(),
            &UiValue::Bool(true)
        );

        let activate =
            |base: &mut BaseRuntime, tree: &mut UiTree, store: &mut DataStore, target| {
                base.handle(
                    tree,
                    store,
                    surface,
                    ControlInput {
                        target,
                        seat: SeatId::PRIMARY,
                        source: ChangeSource::Keyboard,
                        event: ControlEvent::Activate,
                    },
                )
            };
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 160.0])));
        activate(&mut base, &mut tree, &mut store, trigger).unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 160.0])));
        base.sync_layout(&mut tree);
        base.take_delta();
        let key = activate(&mut base, &mut tree, &mut store, winner);
        if !compatible {
            assert!(key.is_none());
            let batch = store.publish_frame(&mut tree, [&mut mount]).unwrap();
            assert!(batch.actions.is_empty() && batch.settlements.is_empty());
            let mounted = mount.write_binding(winner, "value").unwrap().path;
            assert_eq!(store.get(mounted), Some(&UiValue::Bool(false)));
            assert_eq!(store.get(backing), Some(&original));
            for id in [loser_id, winner_id] {
                assert!(base.state(id).unwrap().edit_key().is_none());
            }
            assert!(tree.pseudo_state(loser).contains(P::CHECKED));
            assert!(!tree.pseudo_state(winner).contains(P::CHECKED));
            continue;
        }
        let key = key.unwrap();

        if projected && !transactional {
            let batch = store.publish_frame(&mut tree, [&mut mount]).unwrap();
            assert!(batch.actions.is_empty());
            assert_eq!(
                batch.settlements.len(),
                if winner_name == "mounted" { 2 } else { 1 }
            );
            assert!(batch.settlements.iter().all(|settlement| {
                settlement.tx.0 == key.tx
                    && matches!(
                        settlement.outcome,
                        fret_data::frame::SettlementOutcome::Applied { .. }
                    )
            }));
            base.flush(&mut tree, &mut store, &mut mount).unwrap();
            let rows = mount.state_path(None, "rows").unwrap();
            assert_eq!(store.get(rows), Some(&row_model(false)));
        } else {
            let writer = if projected {
                WriterAuthority::ProjectedHostPath {
                    local: path,
                    host: rows,
                }
            } else {
                WriterAuthority::HostPath(path)
            };
            let (routed, actions): (Vec<_>, Vec<_>) = store
                .publish_frame(&mut tree, [&mut mount])
                .unwrap()
                .actions
                .into_iter()
                .partition(|published| {
                    published.occupant == Some(occupant) && published.writer == Some(writer)
                });
            let [begin, commit] = routed.as_slice() else {
                panic!("expected the loser's Begin and Commit, got {routed:?} and {actions:?}");
            };
            let loser_key = base.edit_key_for_action(&commit.action).unwrap();
            assert_eq!(loser_key.control, loser_id);
            assert_eq!(loser_key.tx, key.tx);
            for (published, phase, checked) in [
                (begin, EditPhase::Begin, true),
                (commit, EditPhase::Commit, false),
            ] {
                let mode = EditMode::Absolute(UiValue::Bool(checked));
                assert!(matches!(&published.action, UiAction::SetPath {
                        source, path: action_path, phase: action_phase, mode: edit_mode, ..
                    } if (*source, *action_path, *action_phase, edit_mode) == (loser, path, phase, &mode)));
                let edit = published.edit.as_ref().unwrap();
                assert_eq!(edit.mode, mode);
                assert_eq!(edit.phase, phase);
                assert_eq!(edit.tx.0, key.tx);
                assert_eq!(edit.reason, ChangeReason::TriggerToggle);
            }
            assert_eq!(store.get(backing), Some(&original));
            assert_eq!(store.get(path), Some(&UiValue::Bool(true)));
            if winner_name == "next" {
                assert!(actions.iter().any(|published| {
                        matches!(&published.action, UiAction::SetPath {
                            path, phase: EditPhase::Commit, mode: EditMode::Absolute(UiValue::Bool(true)), ..
                        } if *path == next && base.edit_key_for_action(&published.action) == Some(key))
                    }));
                let revision = store.revision(next).unwrap() + 1;
                assert!(base.acknowledge_write(
                    &mut tree,
                    &mut store,
                    key,
                    WriteOutcome::Accepted {
                        canonical: UiValue::Bool(true),
                        revision
                    }
                ));
            }
            assert_eq!(
                base.state(loser_id).unwrap().accepted_value(),
                &UiValue::Bool(true)
            );
            assert_eq!(
                base.state(winner_id).unwrap().accepted_value(),
                &UiValue::Bool(false)
            );
            assert!(base.take_delta().ports.is_empty());

            let revision = store.revision(path).unwrap() + 1;
            assert!(base.acknowledge_write(
                &mut tree,
                &mut store,
                loser_key,
                WriteOutcome::Accepted {
                    canonical: UiValue::Bool(false),
                    revision
                }
            ));
            assert_eq!(base.state(loser_id).unwrap().edit_key(), None);
            assert_eq!(base.state(loser_id).unwrap().revision(), revision);
            assert_eq!(store.get(backing), Some(&original));
            let accepted = if projected {
                row_model(false)
            } else {
                UiValue::Bool(false)
            };
            assert!(store.set(backing, accepted));
            if winner_name == "next" {
                assert!(store.set(next, UiValue::Bool(true)));
            }
        }
        let ports = base.take_delta().ports;
        assert!(
            matches!(ports.as_slice(), [
                PortDelta::ValueChanged { control: cleared, current: UiValue::Bool(false), .. },
                PortDelta::ValueChanged { control: selected, current: UiValue::Bool(true), .. },
            ] if (*cleared, *selected) == (loser_id, winner_id)),
            "{loser_name} → {winner_name} (transactional: {transactional}): {ports:?}"
        );

        base.flush(&mut tree, &mut store, &mut mount).unwrap();
        let path = mount.write_binding(loser, "value").unwrap().path;
        assert_eq!(store.get(path), Some(&UiValue::Bool(false)));
        assert!(!tree.pseudo_state(loser).contains(P::CHECKED));
        assert!(tree.pseudo_state(winner).contains(P::CHECKED));
        assert!(
            store
                .publish_frame(&mut tree, [&mut mount])
                .unwrap()
                .actions
                .is_empty()
        );
    }
}

#[test]
fn menu_bar_respects_horizontal_axis_disabled_home_end_and_seat_typeahead_space() {
    use fret_core::{DispatchOptions, InputEvent, KeyCode, KeyStroke, Modifiers};

    let module = parse_blueprint(
        r#"
            @fret(1)
            action pick(String)
            export component Main() {
                menu_bar &bar(key: "bar") {
                    menu &disabled_first(disabled: true) as export part entry {
                        frame(key: "disabled_first", w: 60px, h: 28px, a11y_label: "Alpha") as export part trigger
                        col as export part content {
                            menu_item(key: "a1", h: 24px, a11y_label: "One") as export part entry
                        }
                    }
                    menu_item &direct_a(key: "direct_a", w: 60px, h: 28px, a11y_label: "Direct One") as export part entry {
                        on select => emit pick("direct_a")
                    }
                    menu &file as export part entry {
                        frame &file_trigger(w: 60px, h: 28px, a11y_label: "File") as export part trigger
                        col as export part content {
                            menu_item(key: "save_all", h: 24px, a11y_label: "Save All") as export part entry
                            menu_item(key: "save_as", h: 24px, a11y_label: "Save As") as export part entry
                        }
                    }
                    menu_item &direct_b(key: "direct_b", w: 60px, h: 28px, a11y_label: "Direct Two") as export part entry {
                        on select => emit pick("direct_b")
                    }
                    menu &disabled_last(disabled: true) as export part entry {
                        frame(key: "disabled_last", w: 60px, h: 28px, a11y_label: "Omega") as export part trigger
                        col as export part content {
                            menu_item(key: "z1", h: 24px, a11y_label: "Last") as export part entry
                        }
                    }
                }
            }
        "#,
    )
    .unwrap()
    .compile(CONTROL_TAGS)
    .unwrap();

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = module
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let surface = mount.root();
    let mut base = BaseRuntime::default();
    base.attach(&mut tree, &mut store, &mount).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([400.0, 200.0])));
    base.sync_layout(&mut tree);

    let [direct_a, file, direct_b] =
        ["direct_a", "file_trigger", "direct_b"].map(|name| mount.named_node(name).unwrap());

    // 1. Direct non-trigger items inside a horizontal menu_bar must ignore ArrowUp/ArrowDown.
    assert!(tree.set_focus_for_seat(surface, SeatId::PRIMARY, direct_a));
    for key in [
        KeyCode::Arrow(NavDirection::Down),
        KeyCode::Arrow(NavDirection::Up),
    ] {
        let _ = base.dispatch(
            &mut tree,
            &mut store,
            surface,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(key, Modifiers::default()),
                repeat: false,
            },
            DispatchOptions::default(),
        );
        assert_eq!(
            tree.focused_for_seat(SeatId::PRIMARY),
            Some(direct_a),
            "vertical arrow must not step sideways across a horizontal menu_bar"
        );
    }

    // 2. Home and End on a menu_bar must skip disabled menu triggers at both ends.
    assert!(tree.set_focus_for_seat(surface, SeatId::PRIMARY, file));
    let _ = base.dispatch(
        &mut tree,
        &mut store,
        surface,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Home, Modifiers::default()),
            repeat: false,
        },
        DispatchOptions::default(),
    );
    assert_eq!(tree.focused_for_seat(SeatId::PRIMARY), Some(direct_a));

    let _ = base.dispatch(
        &mut tree,
        &mut store,
        surface,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::End, Modifiers::default()),
            repeat: false,
        },
        DispatchOptions::default(),
    );
    assert_eq!(tree.focused_for_seat(SeatId::PRIMARY), Some(direct_b));

    // 3. Multi-seat menu_typeahead_active must isolate typeahead buffers by seat.
    let seat2 = SeatId(2);
    let now = Typeahead::input_time(&tree);
    assert!(!base.menu_typeahead_active(&tree, SeatId::PRIMARY, direct_a, now));
    assert!(!base.menu_typeahead_active(&tree, seat2, direct_a, now));
    let _ = base.dispatch(
        &mut tree,
        &mut store,
        surface,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Character("d".into()), Modifiers::default()),
            repeat: false,
        },
        DispatchOptions::default(),
    );
    let now = Typeahead::input_time(&tree);
    assert!(base.menu_typeahead_active(&tree, SeatId::PRIMARY, direct_a, now));
    assert!(
        !base.menu_typeahead_active(&tree, seat2, direct_a, now),
        "primary seat typeahead must not mark secondary seat typeahead active"
    );
}
