//! Typed transfer keys, input ownership, and spatial inventory receipts.

use fret_a11y::accesskit::{Action, Role};
use fret_base::RowKey;
use fret_core::semantics::SemanticsRole;
use fret_core::{CursorIcon, TransactionSink, layout::Direction};
use fret_game::inventory::{
    GridCell, InventoryGrid, InventoryMove, InventoryPlaceError, InventoryPlacement,
};
use fret_render::BorderStyle;

use super::{
    AccessKitFrame, ActionResult, DOWN, FretTester, KeyCode, NavDirection, NodeId, P1, P2,
    PointerId, PointerPhase, UP, UiValue, cancel, center, confirm, focus, key, labelled,
    labelled_role, mount, navigate, node, present, record, set, silent, store, take_trigger,
};

const SIZE: (f32, f32) = (480.0, 260.0);
const OFFICIAL: &str = r#"@fret(1)

import { InventoryTransfer, TransferIntent, TransferSlotItem } from "@fret_ui/hud_recipes/inventory_transfer.fret"

import { InventorySlotCard } from "@fret_ui/game/components/inventory_grid.fret"

extern slots: List<TransferSlotItem>

extern accepted: Bool

action picked(RowKey)

action moved(TransferIntent)

action cancelled(RowKey)

export component Scene() {
    col(w: 100%, h: 100%, align_x: .start, gap: 12px, pad: 12px) {
        InventoryTransfer(slots: slots, wrap: false, label: "Inventory transfer") {
            on pickup(id) => emit picked(id)
            on transfer(move) => emit moved(move)
            on cancel(id) => emit cancelled(id)
        }
        InventorySlotCard(label: "Equipped shield", quantity: 2, selected: accepted)
    }
}
"#;

fn slots(include_source: bool) -> UiValue {
    let mut items = Vec::new();
    if include_source {
        items.push(record([
            ("id", UiValue::U64(7)),
            ("label", "Source slot".into()),
        ]));
    }
    items.push(record([
        ("id", 8_u64.into()),
        ("label", "Target slot".into()),
    ]));
    UiValue::List(items.into_iter().collect())
}

fn inventory() -> FretTester {
    mount(
        OFFICIAL,
        store([("slots", slots(true)), ("accepted", false.into())]),
        SIZE,
        Default::default(),
    )
}

fn transfer(from: UiValue, to: UiValue) -> Option<UiValue> {
    Some(record([("from", from), ("to", to)]))
}

fn picked(ui: &FretTester, root: NodeId) -> Option<&RowKey> {
    ui.base
        .slot_transfer_picked_row_key(ui.base.control(root).unwrap())
}

#[test]
fn pointer_transfer_preserves_typed_keys_and_commits_only_on_release() {
    let mut ui = inventory();
    let source = labelled_role(&ui, "Source slot", SemanticsRole::Button);
    let dest = labelled_role(&ui, "Target slot", SemanticsRole::Button);
    let controller = labelled(&ui, "Inventory transfer");
    let equipped = labelled_role(&ui, "Equipped shield", SemanticsRole::Button);
    let a11y = AccessKitFrame::new(&ui);
    assert_eq!(a11y.node(source).role(), Role::Button);
    assert_eq!(a11y.node(dest).role(), Role::Button);
    assert_ne!(a11y.address(source), a11y.address(dest));

    let [from, to] = [source, dest].map(|node| center(&ui, node));
    ui.dispatch(DOWN.at(PointerId::Mouse, from));
    assert_eq!(picked(&ui, controller), Some(&RowKey::Uint(7)));
    assert_eq!(ui.tree.state_attr(source, "data-picked"), Some("true"));
    take_trigger(&mut ui, "picked", P1, Some(UiValue::U64(7)));
    ui.dispatch(PointerPhase::Move([to[0] - from[0], 0.0]).at(PointerId::Mouse, to));
    present(&mut ui);
    assert_eq!(ui.tree.state_attr(dest, "data-drop-target"), Some("true"));
    assert_eq!(AccessKitFrame::new(&ui).node(equipped).is_selected(), None);
    silent(&mut ui);

    ui.dispatch(UP.at(PointerId::Mouse, to));
    take_trigger(
        &mut ui,
        "moved",
        P1,
        transfer(UiValue::U64(7), 8_u64.into()),
    );
    assert_eq!(picked(&ui, controller), None);
    assert_eq!(ui.tree.state_attr(dest, "data-drop-target"), None);
    set(&mut ui, "accepted", true);
    present(&mut ui);
    assert_eq!(
        AccessKitFrame::new(&ui).node(equipped).is_selected(),
        Some(true)
    );
    ui.dispatch(UP.at(PointerId::Mouse, to));
    silent(&mut ui);
}

#[test]
fn keyboard_transfer_tracks_rtl_coordinates_and_escape_cancels_the_text_key() {
    let mut ui = inventory();
    ui.store.set_system_locale(Some("ar"), Direction::Rtl);
    present(&mut ui);
    let source = labelled_role(&ui, "Source slot", SemanticsRole::Button);
    let dest = labelled_role(&ui, "Target slot", SemanticsRole::Button);
    assert!(center(&ui, dest)[0] < center(&ui, source)[0]);
    focus(&mut ui, P1, source);
    key(&mut ui, KeyCode::Space);
    take_trigger(&mut ui, "picked", P1, Some(UiValue::U64(7)));
    key(&mut ui, KeyCode::Arrow(NavDirection::Left));
    assert_eq!(ui.tree.focused(), Some(dest));
    assert_eq!(ui.tree.state_attr(dest, "data-drop-target"), Some("true"));
    key(&mut ui, KeyCode::Enter);
    take_trigger(
        &mut ui,
        "moved",
        P1,
        transfer(UiValue::U64(7), 8_u64.into()),
    );

    key(&mut ui, KeyCode::Enter);
    let controller = labelled(&ui, "Inventory transfer");
    assert_eq!(picked(&ui, controller), Some(&RowKey::Uint(8)));
    take_trigger(&mut ui, "picked", P1, Some(8_u64.into()));
    key(&mut ui, KeyCode::Arrow(NavDirection::Right));
    assert_eq!(ui.tree.focused(), Some(source));
    key(&mut ui, KeyCode::Escape);
    take_trigger(&mut ui, "cancelled", P1, Some(8_u64.into()));
    assert_eq!(ui.tree.state_attr(source, "data-drop-target"), None);
    assert_eq!(ui.tree.state_attr(dest, "data-picked"), None);
}

#[test]
fn second_seat_owns_its_pick_and_drop_while_primary_keeps_its_own_focus() {
    let mut ui = inventory();
    let source = labelled_role(&ui, "Source slot", SemanticsRole::Button);
    let dest = labelled_role(&ui, "Target slot", SemanticsRole::Button);
    let controller = labelled(&ui, "Inventory transfer");
    focus(&mut ui, P2, source);
    focus(&mut ui, P1, source);
    confirm(&mut ui, P2);
    take_trigger(&mut ui, "picked", P2, Some(UiValue::U64(7)));
    navigate(&mut ui, P1, NavDirection::Right);
    assert_eq!(ui.tree.focused_for_seat(P1), Some(dest));
    assert_eq!(ui.tree.focused_for_seat(P2), Some(source));
    assert_eq!(ui.tree.state_attr(dest, "data-drop-target"), None);
    confirm(&mut ui, P1);
    cancel(&mut ui, P1);
    silent(&mut ui);
    assert_eq!(picked(&ui, controller), Some(&RowKey::Uint(7)));
    focus(&mut ui, P1, source);

    navigate(&mut ui, P2, NavDirection::Right);
    assert_eq!(ui.tree.focused_for_seat(P2), Some(dest));
    assert_eq!(ui.tree.state_attr(dest, "data-drop-target"), Some("true"));
    confirm(&mut ui, P2);
    take_trigger(
        &mut ui,
        "moved",
        P2,
        transfer(UiValue::U64(7), 8_u64.into()),
    );
    assert_eq!(ui.tree.focused_for_seat(P1), Some(source));
    assert_eq!(picked(&ui, controller), None);
}

#[test]
fn deleted_source_cancels_once_even_when_the_pointer_releases_over_a_live_slot() {
    let mut ui = inventory();
    let source = labelled_role(&ui, "Source slot", SemanticsRole::Button);
    let dest = labelled_role(&ui, "Target slot", SemanticsRole::Button);
    let controller = labelled(&ui, "Inventory transfer");
    let from = center(&ui, source);
    let occupant = ui.tree.occupant_id(source).unwrap();
    ui.dispatch(DOWN.at(PointerId::Mouse, from));
    take_trigger(&mut ui, "picked", P1, Some(UiValue::U64(7)));
    set(&mut ui, "slots", slots(false));
    present(&mut ui);
    assert!(!occupant.is_live_in(&ui.tree));
    assert_eq!(
        labelled_role(&ui, "Target slot", SemanticsRole::Button),
        dest
    );
    assert_eq!(picked(&ui, controller), None);
    take_trigger(&mut ui, "cancelled", P1, Some(UiValue::U64(7)));
    let to = center(&ui, dest);
    ui.dispatch(UP.at(PointerId::Mouse, to));
    silent(&mut ui);
    fret_test::assert_retained_topology(&ui.tree);
}

#[test]
fn recycled_source_retires_its_accesskit_identity_and_cannot_be_dropped() {
    let mut ui = inventory();
    let source = labelled_role(&ui, "Source slot", SemanticsRole::Button);
    let dest = labelled_role(&ui, "Target slot", SemanticsRole::Button);
    let controller = labelled(&ui, "Inventory transfer");
    let initial = AccessKitFrame::new(&ui);
    initial.click(&mut ui, source);
    take_trigger(&mut ui, "picked", P1, Some(UiValue::U64(7)));

    let occupant = ui.tree.occupant_id(source).unwrap();
    assert!(ui.tree.retire_occupant(source).is_some());
    assert!(!occupant.is_live_in(&ui.tree));
    assert_eq!(
        labelled_role(&ui, "Source slot", SemanticsRole::Button),
        source
    );
    assert_eq!(
        initial.request(&mut ui, source, Action::Click),
        ActionResult::Ignored
    );
    initial.click(&mut ui, dest);
    take_trigger(&mut ui, "cancelled", P1, Some(UiValue::U64(7)));
    assert_eq!(picked(&ui, controller), None);
    silent(&mut ui);
}

const OFFICIAL_PREVIEW: &str = r#"@fret(1)

import { InventoryTransfer, TransferIntent, TransferSlotItem } from "@fret_ui/hud_recipes/inventory_transfer.fret"

extern slots: List<TransferSlotItem>

extern enabled: Bool

extern preview_blocked: Bool

extern drop_blocked: Bool

action picked(RowKey)

action previewed(TransferIntent)

action moved(TransferIntent)

action cancelled(RowKey)

export component Scene() {
    col(w: 100%, h: 100%, pad: 12px, gap: 12px, align_x: .start) {
        InventoryTransfer(
            slots: slots,
            label: "Inventory transfer",
            wrap: false,
            enabled: enabled,
            preview_rejected: preview_blocked,
            drop_rejected: drop_blocked,
        ) {
            on pickup(id) => emit picked(id)
            on preview(proposal) => emit previewed(proposal)
            on transfer(move) => emit moved(move)
            on cancel(id) => emit cancelled(id)
        }
        button(a11y_label: "Done", key: "done", h: 28px)
    }
}
"#;

fn inventory_with_preview() -> FretTester {
    mount(
        OFFICIAL_PREVIEW,
        store([
            ("slots", slots(true)),
            ("enabled", true.into()),
            ("preview_blocked", false.into()),
            ("drop_blocked", false.into()),
        ]),
        SIZE,
        Default::default(),
    )
}

#[test]
fn official_inventory_hot_disable_cancels_the_pick_and_blocks_slot_input() {
    let mut ui = inventory_with_preview();
    let source = labelled_role(&ui, "Source slot", SemanticsRole::Button);
    let target = labelled_role(&ui, "Target slot", SemanticsRole::Button);
    let root = labelled(&ui, "Inventory transfer");
    let [from, to] = [source, target].map(|node| center(&ui, node));
    assert!(
        AccessKitFrame::new(&ui)
            .node(source)
            .supports_action(Action::Click)
    );
    ui.dispatch(DOWN.at(PointerId::Mouse, from));
    take_trigger(&mut ui, "picked", P1, Some(UiValue::U64(7)));
    assert_eq!(picked(&ui, root), Some(&RowKey::Uint(7)));

    set(&mut ui, "enabled", false);
    present(&mut ui);
    take_trigger(&mut ui, "cancelled", P1, Some(UiValue::U64(7)));
    assert_eq!(picked(&ui, root), None);
    assert_eq!(ui.tree.pointer_capture(PointerId::Mouse), None);
    let access = AccessKitFrame::new(&ui);
    for slot in [source, target] {
        let semantic = access.node(slot);
        assert_eq!(semantic.role(), Role::Button);
        assert!(semantic.is_disabled());
        assert!(!semantic.supports_action(Action::Click));
        assert_eq!(
            access.request(&mut ui, slot, Action::Click),
            ActionResult::Ignored
        );
        assert_eq!(ui.tree.state_attr(slot, "data-picked"), None);
        let style = ui.tree.style(slot).unwrap();
        assert!(style.border_width > 0.0);
        assert_eq!(style.decoration.unwrap().border_style, BorderStyle::Dashed);
    }
    ui.dispatch(UP.at(PointerId::Mouse, to));
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, to));
    assert_eq!(ui.tree.cursor_icon(PointerId::Mouse), CursorIcon::Default);
    ui.dispatch(DOWN.at(PointerId::Mouse, to));
    ui.dispatch(UP.at(PointerId::Mouse, to));
    key(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(node(&ui, "done")));
    key(&mut ui, KeyCode::Enter);
    assert_eq!(picked(&ui, root), None);
    silent(&mut ui);
}

#[test]
fn official_rtl_inventory_rejection_marks_the_target_and_retries_by_pointer_and_keyboard() {
    for (pointer, veto, attr) in [
        (true, "preview_blocked", "data-preview-rejected"),
        (false, "preview_blocked", "data-preview-rejected"),
        (true, "drop_blocked", "data-drop-rejected"),
        (false, "drop_blocked", "data-drop-rejected"),
    ] {
        let mut ui = inventory_with_preview();
        ui.store.set_system_locale(Some("ar"), Direction::Rtl);
        present(&mut ui);
        let source = labelled_role(&ui, "Source slot", SemanticsRole::Button);
        let target = labelled_role(&ui, "Target slot", SemanticsRole::Button);
        let root = labelled(&ui, "Inventory transfer");
        let [from, to] = [source, target].map(|node| center(&ui, node));
        assert!(to[0] < from[0]);
        let begin = |ui: &mut FretTester| {
            if pointer {
                ui.dispatch(DOWN.at(PointerId::Mouse, from));
            } else {
                assert_eq!(ui.tree.focused(), Some(source));
                key(ui, KeyCode::Space);
            }
            take_trigger(ui, "picked", P1, Some(UiValue::U64(7)));
            if pointer {
                ui.dispatch(PointerPhase::Move([to[0] - from[0], 0.0]).at(PointerId::Mouse, to));
            } else {
                key(ui, KeyCode::Arrow(NavDirection::Left));
            }
            take_trigger(ui, "previewed", P1, transfer(UiValue::U64(7), 8_u64.into()));
            present(ui);
            assert_eq!(ui.tree.state_attr(target, "data-drop-target"), Some("true"));
        };
        let finish = |ui: &mut FretTester| {
            if pointer {
                ui.dispatch(UP.at(PointerId::Mouse, to));
            } else {
                key(ui, KeyCode::Enter);
            }
            present(ui);
        };
        focus(&mut ui, P1, source);
        begin(&mut ui);
        let source_style = ui.tree.style(source).unwrap();
        let target_color = ui.tree.style(target).unwrap().border_color;
        set(&mut ui, veto, true);
        present(&mut ui);
        assert_eq!(ui.tree.state_attr(source, attr), None);
        let after = ui.tree.style(source).unwrap();
        assert_eq!(after.border_color, source_style.border_color);
        assert_eq!(after.decoration, source_style.decoration);
        assert_eq!(ui.tree.state_attr(target, attr), Some("true"));
        assert_eq!(ui.tree.state_attr(target, "data-drop-target"), None);
        let rejected = ui.tree.style(target).unwrap();
        assert!(rejected.border_width > 0.0);
        assert_ne!(rejected.border_color, target_color);
        assert_eq!(
            rejected.decoration.unwrap().border_style,
            BorderStyle::Dashed
        );
        silent(&mut ui);
        finish(&mut ui);
        take_trigger(&mut ui, "cancelled", P1, Some(UiValue::U64(7)));
        assert_eq!(picked(&ui, root), None);
        assert_eq!(ui.tree.state_attr(target, attr), None);
        assert_eq!(
            ui.tree.focused(),
            Some(if pointer { source } else { target })
        );
        if pointer {
            key(&mut ui, KeyCode::Arrow(NavDirection::Left));
        }
        assert_eq!(ui.tree.focused(), Some(target));
        key(&mut ui, KeyCode::Arrow(NavDirection::Right));
        assert_eq!(ui.tree.focused(), Some(source));
        silent(&mut ui);

        set(&mut ui, veto, false);
        present(&mut ui);
        begin(&mut ui);
        assert_eq!(ui.tree.state_attr(target, attr), None);
        finish(&mut ui);
        take_trigger(
            &mut ui,
            "moved",
            P1,
            transfer(UiValue::U64(7), 8_u64.into()),
        );
        assert_eq!(picked(&ui, root), None);
        assert_eq!(ui.tree.state_attr(target, "data-drop-target"), None);
        silent(&mut ui);
    }
}

const REJECTION: &str = r#"@fret(1)

struct TransferIntent { from: RowKey; to: RowKey }
extern source_key: RowKey

extern preview_blocked: Bool

extern drop_blocked: Bool

action picked(RowKey)

action previewed(TransferIntent)

action moved(TransferIntent)

action cancelled(RowKey)

export component Scene() {
    slot_transfer(key: "transfer", preview_rejected: preview_blocked, drop_rejected: drop_blocked) {
        on pickup(id) => emit picked(id)
        on preview(from: source, to: target) => emit previewed({ from: source, to: target })
        on transfer(from: source, to: target) => emit moved({ from: source, to: target })
        on cancel(id) => emit cancelled(id)
        row() {
            frame(key: "source", item_key: source_key, w: 72px, h: 48px, a11y_label: "Source") as part slot
            frame(key: "target", item_key: 8u64, w: 72px, h: 48px, a11y_label: "Target") as part slot
        }
    }
}
"#;

#[test]
fn base_transfer_refusal_suppresses_drop_and_in_place_rekey_retires_the_pick() {
    let mut ui = mount(
        REJECTION,
        store([
            ("source_key", UiValue::U64(7)),
            ("preview_blocked", false.into()),
            ("drop_blocked", false.into()),
        ]),
        SIZE,
        Default::default(),
    );
    let root = node(&ui, "transfer");
    let source = node(&ui, "source");
    let dest = node(&ui, "target");
    for (path, attr) in [
        ("preview_blocked", "data-preview-rejected"),
        ("drop_blocked", "data-drop-rejected"),
    ] {
        focus(&mut ui, P1, source);
        confirm(&mut ui, P1);
        take_trigger(&mut ui, "picked", P1, Some(UiValue::U64(7)));
        navigate(&mut ui, P1, NavDirection::Right);
        take_trigger(
            &mut ui,
            "previewed",
            P1,
            transfer(UiValue::U64(7), 8_u64.into()),
        );
        assert_eq!(ui.tree.state_attr(dest, "data-drop-target"), Some("true"));
        set(&mut ui, path, true);
        present(&mut ui);
        assert_eq!(ui.tree.state_attr(dest, attr), Some("true"));
        assert_eq!(ui.tree.state_attr(dest, "data-drop-target"), None);
        confirm(&mut ui, P1);
        take_trigger(&mut ui, "cancelled", P1, Some(UiValue::U64(7)));
        assert_eq!(picked(&ui, root), None);
        set(&mut ui, path, false);
        present(&mut ui);
        assert_eq!(ui.tree.state_attr(root, attr), None);
    }

    focus(&mut ui, P1, source);
    confirm(&mut ui, P1);
    take_trigger(&mut ui, "picked", P1, Some(UiValue::U64(7)));
    set(&mut ui, "source_key", UiValue::U64(9));
    present(&mut ui);
    assert_eq!(node(&ui, "source"), source);
    assert_eq!(picked(&ui, root), None);
    take_trigger(&mut ui, "cancelled", P1, Some(UiValue::U64(7)));

    focus(&mut ui, P1, source);
    confirm(&mut ui, P1);
    take_trigger(&mut ui, "picked", P1, Some(UiValue::U64(9)));
    navigate(&mut ui, P1, NavDirection::Right);
    take_trigger(
        &mut ui,
        "previewed",
        P1,
        transfer(UiValue::U64(9), 8_u64.into()),
    );
    confirm(&mut ui, P1);
    take_trigger(
        &mut ui,
        "moved",
        P1,
        transfer(UiValue::U64(9), 8_u64.into()),
    );
    silent(&mut ui);
}

struct PlacementHost {
    placement: InventoryPlacement,
    reject: bool,
    calls: Vec<InventoryMove>,
}

impl TransactionSink<InventoryMove> for PlacementHost {
    type Receipt = InventoryMove;
    type Rejection = &'static str;

    fn apply(&mut self, proposal: InventoryMove) -> Result<Self::Receipt, Self::Rejection> {
        assert_eq!(proposal.item, 7);
        assert_eq!(proposal.from, self.placement);
        self.calls.push(proposal);
        if self.reject {
            return Err("reserved destination");
        }
        self.placement = proposal.to;
        Ok(proposal)
    }
}

#[test]
fn inventory_grid_veto_restores_all_cells_and_retry_commits_one_atomic_move() {
    let mut ui = inventory();
    let mut grid = InventoryGrid::new(4, 2).unwrap();
    let from = InventoryPlacement::new(GridCell { row: 0, column: 0 }, [2, 1]);
    let to = InventoryPlacement::new(GridCell { row: 1, column: 1 }, [2, 1]);
    grid.set_item(7, from).unwrap();
    let mut host = PlacementHost {
        placement: from,
        reject: true,
        calls: Vec::new(),
    };

    assert!(grid.pick_in(&ui.tree, P2));
    assert!(grid.set_cursor(to.anchor));
    assert_eq!(grid.preview().unwrap().placement, to);
    assert_eq!(grid.occupant(from.anchor), Some(7));
    assert_eq!(grid.occupant(to.anchor), None);
    assert_eq!(
        grid.place_in(&ui.tree, &mut host),
        Err(InventoryPlaceError::HostRejected("reserved destination"))
    );
    assert_eq!(host.calls.len(), 1);
    assert_eq!(host.calls[0].seat, P2);
    assert_eq!(grid.placement(7), Some(from));
    assert_eq!(grid.cursor(), from.anchor);
    assert_eq!(grid.preview(), None);
    assert_eq!(grid.occupant(to.anchor), None);

    host.reject = false;
    assert!(grid.pick_in(&ui.tree, P2));
    assert!(grid.set_cursor(to.anchor));
    let receipt = grid.place_in(&ui.tree, &mut host).unwrap().unwrap();
    assert_eq!(host.calls.as_slice(), &[host.calls[0], receipt]);
    assert_ne!(host.calls[0].tx, receipt.tx);
    assert_eq!((receipt.from, receipt.to, receipt.seat), (from, to, P2));
    assert_eq!(grid.placement(7), Some(host.placement));
    assert_eq!(grid.occupant(from.anchor), None);
    assert_eq!(grid.occupant(GridCell { row: 1, column: 2 }), Some(7));

    assert!(grid.pick_in(&ui.tree, P2));
    ui.tree.retire_input_seat(P2);
    assert_eq!(
        grid.place_in(&ui.tree, &mut host),
        Err(InventoryPlaceError::NoGrab)
    );
    assert_eq!(grid.preview(), None);
    assert_eq!(host.calls.len(), 2);
}
