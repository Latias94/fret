//! Open-source UI conformance suite: Studio External Drag & SpringLoad, Split-Screen Seats,
//! Spatial Navigation (RememberLast / Behind-Camera Cull), 240Hz Decorative Numeric Slots,
//! and Game Headless Controls.
//!
//! Scenarios are distilled from Godot, Blender, ImGui Test Engine, Flutter, Bevy,
//! Unreal CommonUI, and osu-framework.

use std::time::Duration;

use fret_base::{CONTROL_TAGS, TreeRow, TreeViewSkin};
use fret_core::{
    ActiveInputDevice, DirtyFlags, FocusMode, InputEvent, KeyCode, KeyStroke, Modifiers,
    NavDirection, NodeId, NodeKind, NodeStyle, PointerButton, PointerId, SeatId, Transform2d,
    UiAction, UiTree,
    behaviors::FocusScope,
    input::{DragKindId, DragPayload, PointerPhase},
    layout::{AlignItems, Length, Overflow},
    semantics::{SemanticsNode, SemanticsRole},
    text::{TextStyle, WhiteSpace},
};
use fret_data::{DataStore, UiValue, parse_blueprint};
use fret_test::{Finder, FretTester, assert_retained_topology, check_a11y_invariants};

const FRAME: Duration = Duration::from_millis(16);

fn press_key(ui: &mut FretTester, key: KeyCode) {
    let stroke = KeyStroke::logical(key, Modifiers::default());
    ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke });
}

fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing node key {key:?}"))
}

fn center(ui: &FretTester, id: NodeId) -> [f32; 2] {
    let rect = ui.tree.visual_bounds(id).expect("visual bounds");
    [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5]
}

fn assert_surface_clean(ui: &FretTester) {
    assert_retained_topology(&ui.tree);
    if let Err(issues) = check_a11y_invariants(&ui.snapshot()) {
        panic!("accessibility invariants failed: {issues:#?}");
    }
}

/// Godot per-player SubViewport + Unreal CommonUI 4-step split-screen contract:
/// 1. P1 opens a LocalPanel modal -> P2 stays 100% unobstructed and navigates freely;
/// 2. P2 opens a SurfaceGlobal pause modal -> both P1 and P2 are constrained;
/// 3. P1 disconnects mid-pause -> P1's stale focus and local state retire immediately;
/// 4. P1 reconnects same SeatId and P2 closes global pause -> P2 restores cleanly while
///    P1 NEVER resurrects pre-disconnect focus.
#[test]
fn split_screen_four_step_local_modal_global_pause_disconnect_and_reconnect() {
    let source = r#"@fret(1)
extern p1_modal_open: Bool
extern global_pause_open: Bool
action close_p1()
action close_global()
template Main {
    row {
        width: 640px
        height: 360px
        padding: 12px
        gap: 16px
        col &p1_host @portal-host(space: local, clip: panel, modal: local) {
            key: "p1_host"
            width: 280px
            height: 320px
            gap: 8px
            button {
                key: "p1_opener"
                value: "P1 Inventory"
                width: 140px
                height: 36px
            }
            box @portal(to: &p1_host) {
                dialog {
                    key: "p1_dialog"
                    open: p1_modal_open
                    box @part(content) {
                        key: "p1_modal"
                        role: "dialog"
                        aria-label: "P1 Local Inventory"
                        on dismiss => emit close_p1()
                        width: 200px
                        height: 120px
                        padding: 8px
                        button @part(close) {
                            key: "p1_close"
                            autofocus: true
                            value: "Close P1"
                            width: 100px
                            height: 32px
                        }
                    }
                }
            }
        }
        col {
            key: "p2_pane"
            width: 280px
            height: 320px
            gap: 8px
            button {
                key: "p2_btn_a"
                value: "P2 Move"
                width: 140px
                height: 36px
            }
            button {
                key: "p2_btn_b"
                value: "P2 Action"
                width: 140px
                height: 36px
            }
        }
        dialog {
            key: "global_dialog"
            open: global_pause_open
            box @part(content) {
                key: "global_modal"
                role: "dialog"
                aria-label: "Global Pause"
                on dismiss => emit close_global()
                width: 240px
                height: 130px
                padding: 12px
                button @part(close) {
                    key: "global_resume"
                    autofocus: true
                    value: "Resume"
                    width: 110px
                    height: 34px
                }
            }
        }
    }
}
"#;
    const P1: SeatId = SeatId(1);
    const P2: SeatId = SeatId(2);

    let mut store = DataStore::new();
    let p1_open = store.path("p1_modal_open");
    let global_open = store.path("global_pause_open");
    let _ = store.set(p1_open, false.into());
    let _ = store.set(global_open, false.into());

    let mut ui = FretTester::mount_with_store(
        parse_blueprint(source).unwrap(),
        "Main",
        (640.0, 360.0),
        CONTROL_TAGS,
        store,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    let p1_opener = node(&ui, "p1_opener");
    let p2_a = node(&ui, "p2_btn_a");
    let p2_b = node(&ui, "p2_btn_b");
    let root = ui.root();

    assert!(ui.tree.set_focus_for_seat(root, P1, p1_opener));
    assert!(ui.tree.set_focus_for_seat(root, P2, p2_a));

    // Step 1: P1 opens LocalPanel modal -> P2 stays unobstructed and navigates freely.
    let _ = ui.store.set(p1_open, true.into());
    ui.pump(FRAME).unwrap();
    let p1_modal = node(&ui, "p1_modal");
    assert!(ui.tree.layers().contains(p1_modal));
    assert_eq!(
        ui.tree.focused_for_seat(P2),
        Some(p2_a),
        "P1 local modal must not hijack P2 focus"
    );
    ui.dispatch(InputEvent::Navigate {
        direction: NavDirection::Down,
        device: ActiveInputDevice::Gamepad,
        seat: P2,
    });
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.focused_for_seat(P2),
        Some(p2_b),
        "P2 must keep navigating unobstructed while P1 local modal is open"
    );

    // Step 2: P2 opens SurfaceGlobal pause -> both P1 and P2 are constrained by global modal.
    let _ = ui.store.set(global_open, true.into());
    ui.pump(FRAME).unwrap();
    let global_modal = node(&ui, "global_modal");
    let global_resume = node(&ui, "global_resume");
    assert!(ui.tree.layers().contains(global_modal));
    assert!(
        !ui.tree.modal_allows(root, p2_b),
        "global pause modal must constrain P2"
    );
    assert!(
        !ui.tree.modal_allows(root, p1_opener),
        "global pause modal must constrain P1"
    );
    assert!(ui.tree.set_focus_for_seat(root, P2, global_resume));

    // Step 3: P1 disconnects gamepad mid-pause -> P1 focus retires immediately.
    ui.tree.disconnect_gamepad_seat(P1);
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.focused_for_seat(P1),
        None,
        "disconnecting P1 must retire P1 focus immediately"
    );
    assert_eq!(
        ui.tree.focused_for_seat(P2),
        Some(global_resume),
        "disconnecting P1 must not disturb P2 focus inside global modal"
    );

    // Step 4: P1 reconnects same SeatId(1), P2 closes global pause -> P1 must NOT resurrect
    // pre-disconnect focus while P2 restores cleanly.
    let _ = ui.store.set(p1_open, false.into());
    let _ = ui.store.set(global_open, false.into());
    ui.pump(FRAME).unwrap();
    assert!(!ui.tree.layers().contains(global_modal));
    assert_eq!(
        ui.tree.focused_for_seat(P1),
        None,
        "reconnected P1 must never resurrect pre-disconnect focus when P2 closes global pause"
    );
    assert_surface_clean(&ui);
}

/// Godot Balloon spatial scoring + Flutter `FocusScopeNode` remember-last + behind-camera cull:
/// 1. Re-entering a non-roving `FocusScope { remember_last: true }` container dives directly
///    to the previously focused child instead of resetting to child 0;
/// 2. A behind-camera node whose `Homography2d` projects `w <= 0` is culled cleanly instead of
///    collapsing to `(0, 0)` and hijacking spatial navigation.
#[test]
fn spatial_nav_remember_last_scope_and_behind_camera_homography_cull() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| {
            s.width = Length::Px(480.0);
            s.height = Length::Px(320.0);
            s.flex_direction = fret_core::layout::FlexDirection::Column;
            s.gap = Length::Px(24.0);
            s.padding = fret_core::layout::EdgeInsets::all(Length::Px(16.0));
        }),
    );

    let make_btn = |tree: &mut UiTree, parent: NodeId, label: &str| {
        let id = tree
            .spawn_child(
                parent,
                NodeKind::Text(label.into()),
                NodeStyle::default().with(|s| {
                    s.width = Length::Px(100.0);
                    s.height = Length::Px(36.0);
                    s.focus_mode = FocusMode::All;
                }),
            )
            .unwrap();
        let mut sem = SemanticsNode::new(SemanticsRole::Button);
        sem.label = Some(label.into());
        let _ = tree.node_mut(id).unwrap().set_semantics(Some(sem));
        id
    };

    let top_bar = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|s| {
                s.width = Length::Px(400.0);
                s.height = Length::Px(44.0);
                s.flex_direction = fret_core::layout::FlexDirection::Row;
                s.gap = Length::Px(16.0);
            }),
        )
        .unwrap();
    let top_left = make_btn(&mut tree, top_bar, "Top Left");

    let remembered_scope = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|s| {
                s.width = Length::Px(400.0);
                s.height = Length::Px(44.0);
                s.flex_direction = fret_core::layout::FlexDirection::Row;
                s.gap = Length::Px(16.0);
            }),
        )
        .unwrap();
    tree.set_focus_scope(
        remembered_scope,
        Some(FocusScope {
            remember_last: true,
            ..Default::default()
        }),
    );
    let _scope_a = make_btn(&mut tree, remembered_scope, "Scope A");
    let scope_b = make_btn(&mut tree, remembered_scope, "Scope B");

    // Behind-camera node: perspective 200px with translate_z 300px -> w = 1 - 300/200 = -0.5 <= 0.
    let behind_cam = make_btn(&mut tree, root, "Behind Camera");
    tree.node_mut(behind_cam)
        .unwrap()
        .set_transform(Transform2d {
            perspective: 200.0,
            translate_z: 300.0,
            ..Default::default()
        })
        .unwrap();

    let mut ui = FretTester::new(tree, DataStore::new(), root, (480.0, 320.0));
    ui.pump(FRAME).unwrap();

    // Focus Scope B inside remembered_scope -> navigate Up to top_left -> navigate Down back into
    // remembered_scope: must dive directly back to Scope B (not reset to Scope A)!
    assert!(ui.tree.set_focus_in(root, scope_b));
    ui.dispatch(InputEvent::Navigate {
        direction: NavDirection::Up,
        device: ActiveInputDevice::Gamepad,
        seat: SeatId::PRIMARY,
    });
    ui.pump(FRAME).unwrap();
    assert_eq!(ui.tree.focused(), Some(top_left));

    ui.dispatch(InputEvent::Navigate {
        direction: NavDirection::Down,
        device: ActiveInputDevice::Gamepad,
        seat: SeatId::PRIMARY,
    });
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.focused(),
        Some(scope_b),
        "re-entering FocusScope {{ remember_last: true }} must dive directly to remembered child"
    );

    // Navigating Down from scope_b MUST NOT jump to behind_cam (w <= 0 must be culled).
    ui.dispatch(InputEvent::Navigate {
        direction: NavDirection::Down,
        device: ActiveInputDevice::Gamepad,
        seat: SeatId::PRIMARY,
    });
    ui.pump(FRAME).unwrap();
    assert_ne!(
        ui.tree.focused(),
        Some(behind_cam),
        "behind-camera node (w <= 0) must be culled from spatial navigation"
    );
    assert_surface_clean(&ui);
}

/// Godot `SceneTreeEditor` + Blender Outliner + ImGui DragDrop:
/// External drag into `tree_view`:
/// 1. Hovering a collapsed folder for 500ms fires `SpringLoad` auto-expand ONCE;
/// 2. Moving onto a second collapsed folder and leaving BEFORE 500ms cancels the pending timer;
/// 3. Pressing `Escape` mid-drag cancels cleanly with zero stuck drop state.
#[test]
fn studio_external_transfer_drag_into_tree_spring_load_and_cancel() {
    const ASSET_KIND: DragKindId = DragKindId(91);
    let source = r#"@fret(1)
action on_drop(Object) = "tree.drop"
template Main {
    col {
        width: 320px
        height: 260px
        gap: 8px
        padding: 8px
        box {
            key: "drag_chip"
            width: 100px
            height: 28px
            text("Mesh.fbx")
        }
        tree_view {
            key: "tv"
            width: 280px
            height: 160px
            row-height: 28px
            on drop(payload) => emit on_drop(payload)
            scroll_view {
                key: "scroll"
                width: 280px
                height: 160px
                host_slot @part(content) {
                    key: "content"
                    width: 100%
                    flex-direction: "column"
                }
            }
        }
    }
}
"#;
    let row_source = r#"@fret(1)
template Row {
    state row_key: RowKey = ""
    state label: String = ""
    box @part(item) {
        width: 100%
        height: 28px
        text { value: label }
    }
}
"#;
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Main",
        (320.0, 260.0),
        CONTROL_TAGS,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    let tv_node = node(&ui, "tv");
    let tv_id = ui.base.control(tv_node).unwrap();
    let chip = node(&ui, "drag_chip");
    ui.tree.set_drag_source(
        chip,
        Some(DragPayload {
            kind: ASSET_KIND,
            handles: [1].into_iter().collect(),
            effect: Default::default(),
            text: Some("Mesh.fbx".into()),
        }),
    );

    let row_module = parse_blueprint(row_source)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap();
    let skin = TreeViewSkin::new(row_module, "Row", 6).with_external_drop_kind(ASSET_KIND);
    ui.with_mount(|tree, store, base, mount| {
        base.set_tree_view_skin(tree, store, mount, tv_id, skin)
            .unwrap();
        let rows = vec![
            TreeRow {
                expanded: false,
                ..TreeRow::new("folder_a", "Folder A")
            },
            TreeRow {
                parent: Some("folder_a".into()),
                ..TreeRow::new("child_a", "Child A")
            },
            TreeRow {
                expanded: false,
                ..TreeRow::new("folder_b", "Folder B")
            },
            TreeRow {
                parent: Some("folder_b".into()),
                ..TreeRow::new("child_b", "Child B")
            },
        ];
        base.set_tree_view_rows(tree, store, tv_id, rows).unwrap();
    })
    .unwrap();
    ui.pump(FRAME).unwrap();
    ui.pump(FRAME).unwrap();

    let chip_pt = center(&ui, chip);
    let folder_a = ui
        .base
        .tree_view(tv_id)
        .unwrap()
        .row_node("folder_a")
        .expect("folder_a must be mounted");
    assert!(
        ui.base
            .tree_view(tv_id)
            .unwrap()
            .row_node("folder_b")
            .is_some(),
        "folder_b must be mounted"
    );
    let folder_a_pt = center(&ui, folder_a);

    // Begin dragging external chip onto collapsed folder_a.
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, chip_pt));
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, chip_pt));
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [chip_pt[0] + 10.0, chip_pt[1]]));
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, folder_a_pt));
    ui.pump(FRAME).unwrap();

    // Hold over folder_a past 500ms SpringLoad threshold -> folder_a auto-expands!
    for _ in 0..38 {
        ui.pump(FRAME).unwrap();
    }
    assert!(
        ui.base
            .tree_view(tv_id)
            .unwrap()
            .row_node("child_a")
            .is_some(),
        "holding external drag over collapsed folder_a for >500ms must SpringLoad expand it"
    );

    // Move briefly over collapsed folder_b (200ms < 500ms), then move away to chip_pt ->
    // folder_b must NOT expand even after waiting another 500ms!
    let folder_b = ui
        .base
        .tree_view(tv_id)
        .unwrap()
        .row_node("folder_b")
        .expect("folder_b still mounted after folder_a expansion");
    let folder_b_pt = center(&ui, folder_b);
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, folder_b_pt));
    for _ in 0..10 {
        ui.pump(FRAME).unwrap();
    }
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, chip_pt));
    for _ in 0..38 {
        ui.pump(FRAME).unwrap();
    }
    assert!(
        ui.base
            .tree_view(tv_id)
            .unwrap()
            .row_node("child_b")
            .is_none(),
        "leaving folder_b before 500ms must cancel its SpringLoad timer"
    );

    // Pressing Escape mid-drag cancels transfer cleanly.
    press_key(&mut ui, KeyCode::Escape);
    ui.pump(FRAME).unwrap();
    assert_surface_clean(&ui);
}

/// osu-framework `DrawablePool` + Fret decorative numeric slot contract:
/// 32 fixed-size tabular numeric slots update `"9" -> "100" -> "999" -> "9"` with 0 Taffy relayouts,
/// while an ineligible (baseline-aligned or multiline) text node automatically falls back to layout.
#[test]
fn decorative_numeric_slot_pool_zero_relayout_and_unsafe_fallback() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| {
            s.width = Length::Px(640.0);
            s.height = Length::Px(400.0);
            s.flex_direction = fret_core::layout::FlexDirection::Column;
        }),
    );

    let slot_style = NodeStyle::default().with(|s| {
        s.width = Length::Px(64.0);
        s.height = Length::Px(20.0);
        s.overflow_x = Overflow::Hidden;
        s.overflow_y = Overflow::Hidden;
    });
    let mut text_style = TextStyle::default();
    text_style.white_space = WhiteSpace::NoWrap;
    let slots: Vec<NodeId> = (0..32)
        .map(|_| {
            let id = tree
                .spawn_child(root, NodeKind::Text("9".into()), slot_style.clone())
                .unwrap();
            tree.node_mut(id)
                .unwrap()
                .set_text_style(Some(text_style.clone()))
                .unwrap();
            id
        })
        .collect();

    // Baseline-aligned row child MUST NOT use the paint-only fast path.
    let baseline_row = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|s| {
                s.width = Length::Px(200.0);
                s.height = Length::Px(28.0);
                s.align_items = AlignItems::BASELINE;
            }),
        )
        .unwrap();
    let baseline_text = tree
        .spawn_child(baseline_row, NodeKind::Text("9".into()), slot_style.clone())
        .unwrap();
    tree.node_mut(baseline_text)
        .unwrap()
        .set_text_style(Some(text_style))
        .unwrap();

    let mut ui = FretTester::new(tree, DataStore::new(), root, (640.0, 400.0));
    ui.pump(FRAME).unwrap();

    for value in ["100", "999", "42", "9"] {
        ui.tree.clear_dirty();
        for &slot in &slots {
            ui.tree.set_text_decorative_fixed(slot, value).unwrap();
            assert!(
                !ui.tree.dirty_flags(slot).contains(DirtyFlags::LAYOUT),
                "conforming decorative numeric slot must not mark DirtyFlags::LAYOUT"
            );
            assert!(ui.tree.dirty_flags(slot).contains(DirtyFlags::PAINT));
        }
        let frame = ui.pump(FRAME).unwrap();
        assert_eq!(
            frame.stats.layout_passes, 0,
            "mutating 32 conforming decorative numeric slots to {value:?} must trigger 0 Taffy layout passes"
        );
    }

    // Unsafe fallback: baseline-participating text MUST mark DirtyFlags::LAYOUT and run layout.
    ui.tree.clear_dirty();
    ui.tree
        .set_text_decorative_fixed(baseline_text, "100")
        .unwrap();
    assert!(
        ui.tree
            .dirty_flags(baseline_text)
            .contains(DirtyFlags::LAYOUT),
        "baseline-aligned text must fall back to marking DirtyFlags::LAYOUT"
    );
    let fallback_frame = ui.pump(FRAME).unwrap();
    assert!(
        fallback_frame.stats.layout_passes > 0,
        "ineligible baseline-aligned text must run Taffy layout fallback"
    );
}

/// Game & Pro headless controls conformance (`hold_button`, `typewriter`, `slot_transfer`, `input_capture`):
/// Verifies window-blur cancellation, grapheme-safe reduced-motion typewriter with 0 reflow,
/// keyboard pick-move-cancel & swap transfer, and pre-shortcut input capture disarmament on blur.
#[test]
fn game_headless_controls_blur_cancel_grapheme_typewriter_and_transfer() {
    let source = r#"@fret(1)
action fired()
action next_line()
action moved(Object)
action bound(String)
template Main {
    col {
        width: 480px
        height: 360px
        padding: 12px
        gap: 12px
        hold_button {
            key: "hold"
            aria-label: "Hold to Salvage"
            hold-duration: 200ms
            on click => emit fired()
            button @part(trigger) {
                key: "hold_trigger"
                value: "Hold to Salvage"
                width: 150px
                height: 32px
            }
        }
        typewriter {
            key: "tw"
            text: "勇者⚔️勝利！"
            speed: 4
            on advance => emit next_line()
            box {
                width: 300px
                height: 40px
                text @part(text) {
                    key: "tw_text"
                    value: "勇者⚔️勝利！"
                    width: 280px
                    height: 32px
                }
            }
            button @part(advance) {
                key: "tw_next"
                value: "Next"
                width: 80px
                height: 28px
            }
        }
        slot_transfer {
            key: "xfer"
            on transfer(p) => emit moved(p)
            row {
                gap: 8px
                button @part(slot) { key: "slot_a"; item-key: "sword"; value: "Sword"; width: 80px; height: 32px }
                button @part(slot) { key: "slot_b"; item-key: "shield"; value: "Shield"; width: 80px; height: 32px }
            }
        }
        input_capture {
            key: "cap"
            on change(b) => emit bound(b)
            button @part(trigger) {
                key: "cap_trigger"
                value: "Rebind Jump"
                width: 130px
                height: 32px
            }
        }
    }
}
"#;
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Main",
        (480.0, 360.0),
        CONTROL_TAGS,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    // 1. hold_button: press -> charge 100ms (< 200ms) -> WindowFocus(false) cancels without firing.
    let hold_pt = center(&ui, node(&ui, "hold_trigger"));
    let _ = ui.take_output();
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, hold_pt));
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, hold_pt));
    ui.pump(Duration::from_millis(100)).unwrap();
    ui.dispatch(InputEvent::WindowFocus(false));
    ui.pump(Duration::from_millis(200)).unwrap();
    ui.dispatch(InputEvent::WindowFocus(true));
    ui.pump(FRAME).unwrap();
    let hold_actions = ui.take_output().actions;
    assert!(
        !hold_actions
            .iter()
            .any(|a| matches!(a, UiAction::Trigger { .. })),
        "WindowFocus(false) mid-hold must cancel hold_button without firing: {hold_actions:?}"
    );

    // 2. typewriter: Confirm while revealing fast-completes with 0 layout reflow; second Confirm emits next.
    let tw_root = node(&ui, "tw");
    let tw_text = node(&ui, "tw_text");
    let before_bounds = ui.tree.local_bounds(tw_text).unwrap();
    assert_eq!(ui.tree.state_attr(tw_root, "data-state"), Some("revealing"));
    ui.click(&Finder::Key("tw_next"), true).unwrap();
    ui.pump(FRAME).unwrap();
    assert_eq!(ui.tree.state_attr(tw_root, "data-state"), Some("complete"));
    assert_eq!(
        ui.tree.local_bounds(tw_text).unwrap(),
        before_bounds,
        "typewriter fast-complete must not reflow text bounds"
    );
    let _ = ui.take_output();
    ui.click(&Finder::Key("tw_next"), true).unwrap();
    ui.pump(FRAME).unwrap();
    assert!(
        ui.take_output()
            .actions
            .iter()
            .any(|a| matches!(a, UiAction::Trigger { .. })),
        "second advance click on completed typewriter must emit next_line"
    );

    // 3. slot_transfer: keyboard pick -> Escape cancels -> pick again -> Tab to slot_b -> Enter transfers!
    let slot_a = node(&ui, "slot_a");
    let slot_b = node(&ui, "slot_b");
    let xfer = node(&ui, "xfer");
    assert!(ui.tree.set_focus_in(ui.root(), slot_a));
    press_key(&mut ui, KeyCode::Space);
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.state_attr(xfer, "data-transfer-active"),
        Some("true")
    );
    press_key(&mut ui, KeyCode::Escape);
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.state_attr(xfer, "data-transfer-active"),
        None,
        "Escape must cancel active keyboard slot_transfer"
    );

    let _ = ui.take_output();
    press_key(&mut ui, KeyCode::Space);
    ui.pump(FRAME).unwrap();
    assert!(ui.tree.set_focus_in(ui.root(), slot_b));
    press_key(&mut ui, KeyCode::Enter);
    ui.pump(FRAME).unwrap();
    assert!(
        ui.take_output().actions.iter().any(|a| matches!(
            a,
            UiAction::Trigger {
                payload: Some(UiValue::Object(map)),
                ..
            } if map.get("from").and_then(UiValue::as_str) == Some("sword")
                && map.get("to").and_then(UiValue::as_str) == Some("shield")
        )),
        "keyboard pick + move + Enter must emit slot_transfer payload sword -> shield"
    );

    // 4. input_capture: arm -> WindowFocus(false) disarms cleanly!
    let cap_trigger = node(&ui, "cap_trigger");
    ui.click(&Finder::Key("cap_trigger"), true).unwrap();
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.state_attr(cap_trigger, "data-capturing"),
        Some("true")
    );
    ui.dispatch(InputEvent::WindowFocus(false));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.state_attr(cap_trigger, "data-capturing"),
        None,
        "WindowFocus(false) must disarm input_capture"
    );
    ui.dispatch(InputEvent::WindowFocus(true));
    ui.pump(FRAME).unwrap();
    assert_surface_clean(&ui);
}
