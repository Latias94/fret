use accesskit::{Action, ActionData, ActionRequest, TreeId};
use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{Accessibility, GraftTarget};
use fret_base::BaseRuntime;
use fret_core::{
    ActionId, ChangeSource, EditPhase, EventKind, InputDeviceId, PhysicalSequenceId, PointerButton,
    PointerId, SeatId, SequencePhase, UiAction, WakeDemand,
    behaviors::{Curve, MotionProperty, TransitionSpec},
    diagnostics::WakeSourceKind,
    input::{DragKindId, DragPayload, DropZone, PointerPhase, PointerSequenceKey},
};
use fret_data::{DataStore, UiValue, VirtualRowPool, parse_blueprint, patch::patch_blueprint};
use fret_render::UiSurface;

use super::*;
use crate::HostApp;

struct App;
impl HostApp for App {}

struct Changes;
impl TreeChangeHandler for Changes {
    fn node_added(&mut self, _: &NodeRef) {}
    fn node_removed(&mut self, _: &NodeRef) {}
    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
}

#[test]
fn hostile_style_reload_preserves_live_input_and_slot_aba_rejects_stale_delivery() {
    const SHELL: &str = r##"
@fret(1)
style (.shell) { padding-left: 0px; bg: #142638; }
style (.row-slot) { width: 210px; }
template Main {
    box {
        class: "shell"; width: 300px; height: 160px;
        host_slot { key: "rows"; class: "row-slot"; height: 100px; }
        box { key: "sender"; width: 40px; height: 30px; }
    }
}
"##;
    const ROW: &str = r#"
@fret(1)
action stale_click()
action flip_complete()
template Row {
    state caption: String = ""
    box {
        key: "row"; width: 100%; height: 70px; flex-direction: "column";
        on transition-end => emit flip_complete()
        drag_number {
            key: "number"; value <=> amount;
            box @part(handle) { key: "handle"; width: 50px; height: 22px; }
            text_input @part(input) { width: 75px; height: 22px; }
        }
        text_input { key: "editor"; value <=> caption; width: 130px; height: 22px; }
        button { key: "button"; width: 45px; height: 22px; on click => emit stale_click(); }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut base = BaseRuntime::default();
    let amount = store.path("amount");
    assert!(store.set(amount, 20.0.into()));
    let mut shell = base
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(SHELL).unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let mut ui = HostedSurface::new(tree, store, base, shell.root());
    let root = ui.root;
    let container = ui.tree.find_by_key(root, "rows").unwrap();
    let sender = ui.tree.find_by_key(root, "sender").unwrap();
    let mut pool = VirtualRowPool::new(
        parse_blueprint(ROW)
            .unwrap()
            .compile(fret_base::CONTROL_TAGS)
            .unwrap(),
        "Row",
        1,
        ["caption"],
    )
    .with_presenting_surface(root);
    let rebind = |ui: &mut HostedSurface, pool: &mut VirtualRowPool<&str>, key, label| {
        let values = [UiValue::from(label)];
        pool.reconcile(
            &mut ui.tree,
            &mut ui.store,
            container,
            [(key, values.as_slice())],
        )
        .unwrap();
    };
    rebind(&mut ui, &mut pool, "A", "initial A");
    let mount = pool.row_mount(&"A").unwrap();
    ui.controls
        .attach(&mut ui.tree, &mut ui.store, mount)
        .unwrap();
    let _ = mount.take_delta(&mut ui.store);
    let [row, number, handle, editor, button] = ["row", "number", "handle", "editor", "button"]
        .map(|key| ui.tree.find_by_key(mount.root(), key).unwrap());
    let control = ui.controls.control(number).unwrap();
    let old_slot = pool.slot_token(&"A").unwrap();
    let old_occupants =
        [row, handle, editor, button].map(|node| ui.tree.occupant_id(node).unwrap());
    let surface = UiSurface::ScreenOverlay {
        width: 320.0,
        height: 180.0,
        scale_factor: 1.0,
    };
    let mut text = TextLayoutCache::new();
    text.register_font_bytes(ttf_noto_sans::REGULAR);
    ui.layout(surface, &mut text);
    let bounds = ui.tree.bounds(handle).unwrap();
    let point = [bounds.x + 10.0, bounds.y + 10.0];
    let moved = [point[0] + 16.0, point[1]];
    let finger = PointerId::Touch(4);
    let primary = PointerButton::Primary;
    let send = |ui: &mut HostedSurface, event| surface_input(ui, &event, |_| None);
    assert_eq!(
        send(&mut ui, PointerPhase::Down(primary).at(finger, point)).target,
        Some(handle)
    );
    send(&mut ui, PointerPhase::Move([16.0, 0.0]).at(finger, moved));
    let gesture = ui.tree.pointer_gesture(root, finger, primary).unwrap();
    assert_eq!(
        ui.tree.gesture_arena().sequence(gesture).unwrap().phase,
        SequencePhase::Won
    );
    let edit = ui.controls.state(control).unwrap().edit_key().unwrap();
    let actions = ui.store.drain_actions(&mut ui.tree);
    assert!(actions.iter().any(
        |a| matches!(a, UiAction::SetPath { tx, phase: EditPhase::Begin, .. } if tx.0 == edit.tx)
    ));
    assert!(actions.iter().any(
        |a| matches!(a, UiAction::SetPath { tx, phase: EditPhase::Live, .. } if tx.0 == edit.tx)
    ));
    assert!(ui.tree.set_focus_in(root, editor));
    ui.tree.set_text_editing(editor, true);
    let mut native_ime = ImeCache::default();
    assert!(
        settle(&mut native_ime, &ui, &mut text)
            .iter()
            .any(|update| matches!(update, ImeUpdate::Enable(_)))
    );
    let enabled = enable(&mut native_ime, &mut ui);
    let preedit = Ime::Preedit("編".into(), Some((3, 3)));
    assert_eq!(
        native_ime.admit_event(SURFACE, &ui, &preedit),
        Some(enabled)
    );
    assert!(send(&mut ui, ime_input(preedit).unwrap()).consumed);
    let mark = ui.tree.marked_range_utf16(editor).unwrap();
    let ime = ui.tree.text_ime_epoch(editor);
    let up = PointerPhase::Up(primary).at(finger, moved);
    let late_ime = Ime::Commit("late composition".into());
    let old_session = native_ime.admit_event(SURFACE, &ui, &late_ime).unwrap();
    assert_eq!(old_session.ime_session_epoch, enabled.ime_session_epoch);
    assert_ne!(old_session.doc_revision, enabled.doc_revision);
    let spec = TransitionSpec {
        duration: 0.4,
        curve: Curve::Linear,
    };
    ui.tree.set_layout_transition(row, Some(spec));
    let before = ui.tree.bounds(row).unwrap();

    let reload = SHELL
        .replace("padding-left: 0px", "padding-left: 16px")
        .replace("210px", "230px")
        .replace("#142638", "#243648");
    patch_blueprint(
        &mut ui.tree,
        &mut ui.store,
        &mut shell,
        parse_blueprint(&reload).unwrap(),
    )
    .unwrap();
    ui.flush_with_mount_deltas(&mut text, [&mut shell], |_, _, _, _| {})
        .unwrap();
    ui.layout(surface, &mut text);
    assert_eq!(ui.tree.bounds(row).unwrap().x - before.x, 16.0);
    assert_eq!(ui.tree.bounds(row).unwrap().width - before.width, 20.0);
    assert_eq!(ui.tree.occupant_id(row), Some(old_occupants[0]));
    assert_eq!(ui.tree.text_ime_epoch(editor), ime);
    assert_eq!(ui.tree.marked_range_utf16(editor), Some(mark));
    assert_eq!(native_ime.stamp(SURFACE, &ui), Some(old_session));
    assert_eq!(ui.controls.state(control).unwrap().edit_key(), Some(edit));
    assert_eq!(ui.tree.pointer_capture(finger).unwrap().target, handle);
    assert!(ui.tree.tick_animations_for_frame(1, 0.08));
    let wake_sources = |ui: &HostedSurface| {
        ui.tree
            .active_wake_sources(root)
            .into_iter()
            .filter(|wake| wake.node == Some(row) && wake.kind == WakeSourceKind::LayoutTransition)
            .count()
    };
    assert_eq!(wake_sources(&ui), 1);

    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let graft = GraftTarget {
        tree_id: TreeId::ROOT,
        scale: 1.0,
    };
    let [initial]: [_; 1] = bridge
        .update(&ui.tree, root, &mut text, graft)
        .try_into()
        .unwrap();
    let mut consumer = Tree::new(initial, true);
    let editor_id = accesskit::NodeId(ui.tree.semantics_id(editor));
    let button_id = accesskit::NodeId(ui.tree.semantics_id(button));
    let lookup = |id| {
        consumer
            .state()
            .node_by_tree_local_id(id, TreeId::ROOT)
            .unwrap()
    };
    assert!(lookup(button_id).data().supports_action(Action::Click));
    assert!(lookup(editor_id).supports_text_ranges());
    let select = lookup(editor_id).document_range().to_text_selection();
    let stale = [
        (
            editor_id,
            Action::SetTextSelection,
            Some(ActionData::SetTextSelection(select)),
        ),
        (button_id, Action::Click, None),
        (
            editor_id,
            Action::SetValue,
            Some(ActionData::Value("stale AX".into())),
        ),
    ]
    .map(|(target_node, action, data)| ActionRequest {
        action,
        target_node,
        target_tree: TreeId::ROOT,
        data,
    });

    let transfer_key = PointerSequenceKey {
        device: InputDeviceId(3),
        pointer: PointerId::Touch(8),
        button: primary,
        sequence: PhysicalSequenceId(1),
    };
    let kind = DragKindId(2);
    ui.tree
        .set_drag_source(sender, Some(DragPayload::new(kind, 44)));
    let at = ui.tree.bounds(sender).unwrap();
    let start = [at.x + 10.0, at.y + 10.0];
    let transfer = ui
        .tree
        .begin_pointer_sequence(root, SeatId::PRIMARY, transfer_key, start, 1)
        .unwrap();
    ui.tree
        .register_transfer_drag_candidate(transfer, sender, 1, 5.0, false)
        .unwrap();
    assert!(ui.tree.seal_pointer_sequence(transfer).is_empty());
    ui.tree
        .advance_pointer_sequence(transfer_key, [start[0] + 10.0, start[1]], 2);
    let (_, transport) = ui.tree.take_transfer_drag(transfer_key).unwrap();
    let drop = ui
        .tree
        .capture_drop_destination(root, row, DropZone::Inside)
        .unwrap();
    assert!(drop.is_live());

    // Queue a short exit completion while the row's longer FLIP is still in flight.
    let old_completion = ActionId(708);
    ui.tree
        .set_event_actions(button, &[(EventKind::TransitionEnd, old_completion)]);
    ui.tree.set_exit_transition(button, true);
    assert!(ui.tree.start_branch_exit(button));
    ui.tree.set_transitions(
        button,
        &[(
            MotionProperty::Opacity,
            TransitionSpec {
                duration: 0.03,
                ..spec
            },
        )],
    );
    ui.tree.node_mut(button).unwrap().set_opacity(0.5).unwrap();
    ui.tree.finish_exit_transition(button);
    let transition_epoch = ui.tree.transition_epoch(button).unwrap();
    assert!(ui.tree.tick_animations_for_frame(2, 0.04));
    assert_eq!(wake_sources(&ui), 1);
    let mut completion = None;
    ui.tree
        .resolve_action_queue_with_provenance(|tree, actions, stamps| {
            let [UiAction::Trigger { action, source, .. }] = actions.as_slice() else {
                panic!("expected a single queued transition completion: {actions:?}");
            };
            assert_eq!((*action, *source), (old_completion, button));
            assert_eq!(stamps.len(), 1);
            assert_eq!(stamps[0].transition_epoch, Some(transition_epoch));
            assert!(stamps[0].occupants_are_current(tree));
            completion = Some((actions[0].clone(), stamps[0].clone()));
            (actions, stamps)
        });
    let (stale_completion, mut stale_stamp) = completion.unwrap();
    ui.tree.request_anim_frame(row);
    assert!(ui.tree.has_anim_frame_request());

    let mut epochs = vec![old_occupants[0].epoch];
    for (key, label) in [("B", "intermediate B"), ("A", "replacement A")] {
        rebind(&mut ui, &mut pool, key, label);
        let mount = pool.row_mount(&key).unwrap();
        let delta = mount.take_delta(&mut ui.store);
        ui.controls
            .reconcile(&mut ui.tree, &mut ui.store, mount, &delta);
        assert!(native_ime.admit_event(SURFACE, &ui, &late_ime).is_none());
        assert_eq!(
            ["row", "number", "handle", "editor", "button"]
                .map(|key| ui.tree.find_by_key(mount.root(), key).unwrap()),
            [row, number, handle, editor, button]
        );
        epochs.push(ui.tree.occupant_epoch(row).unwrap());
        ui.layout(surface, &mut text);
        for update in bridge.update(&ui.tree, root, &mut text, graft) {
            consumer.update_and_process_changes(update, &mut Changes);
        }
    }
    assert!(epochs.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(
        old_occupants
            .iter()
            .all(|occupant| !occupant.is_live_in(&ui.tree))
    );
    assert!(!pool.accepts_slot_token_in(&ui.tree, old_slot));
    assert!(ui.tree.pointer_capture(finger).is_none());
    assert!(ui.controls.state(control).unwrap().edit_key().is_none());
    assert!(ui.tree.marked_range_utf16(editor).is_none());
    assert_ne!(ui.tree.text_ime_epoch(editor), ime);
    let mut updates = Vec::new();
    assert!(
        native_ime.validate_target(Some((SURFACE, &mut ui)), |update| {
            updates.push(update);
            true
        })
    );
    assert_eq!(updates, [ImeUpdate::Disable]);
    assert_eq!(wake_sources(&ui), 0);
    assert!(
        !ui.tree.take_anim_frame_request(),
        "retired occupant left a pending redraw"
    );
    assert!(!drop.is_live());
    assert!(
        consumer
            .state()
            .node_by_tree_local_id(editor_id, TreeId::ROOT)
            .is_none()
    );
    assert!(
        consumer
            .state()
            .node_by_tree_local_id(button_id, TreeId::ROOT)
            .is_none()
    );
    let new_editor_id = accesskit::NodeId(ui.tree.semantics_id(editor));
    assert_eq!(
        consumer
            .state()
            .node_by_tree_local_id(new_editor_id, TreeId::ROOT)
            .unwrap()
            .raw_value(),
        Some("replacement A")
    );

    let caption = pool.row_path(&"A", "caption").unwrap();
    let revision = ui.tree.text_edit(editor).unwrap().doc_revision();
    send(&mut ui, up);
    transport.complete(drop);
    let mut app = App;
    for request in stale {
        assert!(!ui.accessibility_action(SurfaceId::ROOT, &mut app, &bridge, request));
    }
    assert!(!ui.tree.pending_actions().iter().any(
        |action| matches!(action, UiAction::Trigger { action, .. } if *action == old_completion)
    ));
    ui.tree
        .resolve_action_queue_with_provenance(|tree, mut actions, mut stamps| {
            assert!(!stale_stamp.occupants_are_current(tree));
            stale_stamp.offset = actions.len();
            actions.push(stale_completion);
            stamps.push(stale_stamp);
            (actions, stamps)
        });
    // Service the retired FLIP's scheduled wake and verify its completion cannot run.
    let _ = ui.tree.tick_animations_for_frame(3, 0.5);
    assert_eq!(wake_sources(&ui), 0);
    assert_eq!(
        ui.tree.surface_wake_demand(root, 1_000_000_000).demand,
        WakeDemand::Parked
    );
    assert_eq!(ui.tree.text_edit(editor).unwrap().doc_revision(), revision);
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "replacement A");
    assert_eq!(ui.store.get(caption), Some(&"replacement A".into()));
    assert_eq!(ui.store.get(amount), Some(&20.0.into()));
    let actions = ui.store.drain_actions(&mut ui.tree);
    assert_eq!(actions.len(), 2, "{actions:?}");
    assert!(actions.iter().any(|action| matches!(action, UiAction::SetPath { tx, phase: EditPhase::Cancel, .. } if tx.0 == edit.tx)));
    assert!(actions.iter().any(|action| matches!(action, UiAction::DragCancel { payload, .. } if payload.handles.as_slice() == [44])));

    assert!(ui.tree.set_focus_in(root, editor));
    ui.tree.set_text_editing(editor, true);
    assert!(settle(&mut native_ime, &ui, &mut text).is_empty());
    assert!(native_ime.finish_event_batch());
    assert!(
        settle(&mut native_ime, &ui, &mut text)
            .iter()
            .any(|update| matches!(update, ImeUpdate::Enable(_)))
    );
    assert!(native_ime.admit_event(SURFACE, &ui, &late_ime).is_none());
    let new_session = enable(&mut native_ime, &mut ui);
    assert_eq!(new_session.occupant.node, old_session.occupant.node);
    assert_ne!(new_session.occupant.epoch, old_session.occupant.epoch);
    assert_ne!(native_ime.stamp(SURFACE, &ui), Some(old_session));
    assert_eq!(ui.tree.text_edit(editor).unwrap().doc_revision(), revision);

    // Positive completion on the replacement occupant uses the same physical node and handler.
    ui.tree
        .node_mut(row)
        .unwrap()
        .edit_style(|style| style.margin.start = fret_core::layout::Length::Px(12.0))
        .unwrap();
    ui.layout(surface, &mut text);
    assert_eq!(wake_sources(&ui), 1);
    assert!(!pool.set_guarded(
        &ui.tree,
        &mut ui.store,
        old_slot,
        caption,
        "stale wake callback".into()
    ));
    let ticks = ui.tree.animation_tick_count();
    assert!(ui.tree.tick_animations_for_frame(3, 0.5));
    assert_eq!(
        ui.tree.animation_tick_count(),
        ticks,
        "retired frame epoch advanced motion"
    );
    assert_eq!(wake_sources(&ui), 1);
    let _ = ui.tree.tick_animations_for_frame(4, 0.5);
    let completion = ui.store.action_interner_mut().intern("flip_complete");
    assert!(matches!(ui.store.drain_actions(&mut ui.tree).as_slice(),
        [UiAction::Trigger { action, source, source_kind: ChangeSource::Programmatic, .. }] if *action == completion && *source == row));
    println!(
        "(b) same 5 NodeIds, row epochs {epochs:?}, 1 edit Cancel, 1 drop Cancel, 3 rejected old AX actions, 1 rejected IME credential, 1 rejected TransitionEnd, 1 rejected wake replay, 1 fresh FLIP completion"
    );
}
