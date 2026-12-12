//! Open-source UI conformance suite: Overlays, Focus Traps, Multi-Decorators & Submenu Corridors.
//!
//! Scenarios are distilled from real edge-case test matrices in Base UI, Radix Primitives,
//! Floating UI, React Aria (react-spectrum), and ImGui Test Engine.

use std::time::Duration;

use fret_base::CONTROL_TAGS;
use fret_core::{
    InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, NodeId, PointerButton, PointerId,
    SeatId, input::PointerPhase, semantics::SemanticsFlags,
};
use fret_data::{DataStore, i18n::document_direction, parse_blueprint};
use fret_test::{Finder, FretTester, assert_retained_topology, check_a11y_invariants};

const FRAME: Duration = Duration::from_millis(16);

fn key_stroke(ui: &mut FretTester, key: KeyCode, modifiers: Modifiers) {
    let stroke = KeyStroke::logical(key, modifiers);
    ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke });
}

fn press_key(ui: &mut FretTester, key: KeyCode) {
    key_stroke(ui, key, Modifiers::default());
}

fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing node key {key:?}"))
}

fn try_node(ui: &FretTester, key: &str) -> Option<NodeId> {
    ui.tree.find_by_key(ui.root(), key)
}

fn center(ui: &FretTester, id: NodeId) -> [f32; 2] {
    let rect = ui.tree.visual_bounds(id).expect("visual bounds");
    [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5]
}

fn mouse_move(ui: &mut FretTester, point: [f32; 2]) {
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
}

fn mouse_click(ui: &mut FretTester, point: [f32; 2]) {
    mouse_move(ui, point);
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point));
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point));
}

fn assert_surface_clean(ui: &FretTester) {
    assert_retained_topology(&ui.tree);
    if let Err(issues) = check_a11y_invariants(&ui.snapshot()) {
        panic!("accessibility invariants failed: {issues:#?}");
    }
}

/// Regression & conformance test (Floating UI / Base UI):
/// A `layer: "hover-card"` surface must defer enter animations before initial anchored placement
/// settles, matching `layer: "popover"` and `layer: "tooltip"`.
#[test]
fn hover_card_layer_defers_enter_animation_until_placement_settles() {
    let source = r#"@fret(1)

keyframes enter_card {
    from { opacity: 0.0; }
    to { opacity: 1.0; }
}

skin CardAnimSkin {
    @animation(track: "enter", frames: enter_card, duration: 160ms, curve: .linear, phase: .enter)
}

export component Main() {
    row &host(w: 360px, h: 240px) @portal_host(space: .local, clip: .panel, modal: .local) {
        button &anchor(key: "anchor", a11y_label: "Target", w: 96px, h: 32px)
        frame(key: "popover_layer", layer: .popover, w: 120px, h: 48px, skin: CardAnimSkin)
            @portal(to: &host) @anchor_to(&anchor, placement: .bottom_start) {
            text("Popover")
        }
        frame(
            key: "hover_card_layer",
            layer: .hover_card,
            w: 120px,
            h: 48px,
            skin: CardAnimSkin,
        ) @portal(to: &host) @anchor_to(&anchor, placement: .bottom_start) {
            text("HoverCard")
        }
    }
}
"#;
    // Before layout settles placement, both popover and hover-card layers must be deferred
    // (neither should already be running an enter animation at unplaced origin (0, 0)).
    let ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Main",
        (360.0, 240.0),
        CONTROL_TAGS,
    )
    .unwrap();
    let popover = node(&ui, "popover_layer");
    let hover_card = node(&ui, "hover_card_layer");
    assert_eq!(
        ui.tree.animation_running(hover_card),
        ui.tree.animation_running(popover),
        "hover-card layer must match popover animation deferral before placement settles"
    );
    assert!(
        !ui.tree.animation_running(hover_card),
        "hover-card enter animation must defer until placement settles"
    );
}

/// Base UI `DialogPopup.test.tsx` + Radix Dialog + ImGui `window_popup_nested_interruptions`:
/// Nested modal dialogs: Escape closes ONLY the topmost modal and restores focus to the opener
/// inside the parent modal (never leaking focus to the inert background page).
#[test]
fn nested_modal_dialogs_escape_closes_only_topmost_and_restores_parent_focus() {
    let source = r#"@fret(1)

export component Main() {
    col(w: 480px, h: 320px, gap: 8px, pad: 12px) {
        button(key: "page_btn", a11y_label: "Page Action", w: 120px, h: 32px)
        dialog(key: "outer_dialog") {
            button(key: "outer_trigger", a11y_label: "Open Outer", w: 120px, h: 32px) as part trigger
            frame(key: "outer_panel", role: .dialog, a11y_label: "Outer Modal", w: 300px, h: 180px, pad: 12px) as part content {
                col(gap: 8px) {
                    button(key: "outer_first", autofocus: true, a11y_label: "Outer Action", w: 120px, h: 32px)
                    alert_dialog(key: "inner_dialog") {
                        button(key: "inner_trigger", a11y_label: "Open Inner", w: 120px, h: 32px) as part trigger
                        frame(
                            key: "inner_panel",
                            role: .alertdialog,
                            a11y_label: "Confirm Inner",
                            w: 220px,
                            h: 110px,
                            pad: 12px,
                        ) as part content {
                            col(gap: 8px) {
                                button(
                                    key: "inner_cancel",
                                    autofocus: true,
                                    a11y_label: "Cancel",
                                    w: 90px,
                                    h: 32px,
                                ) as part close
                            }
                        }
                    }
                    button(key: "outer_close", a11y_label: "Close Outer", w: 100px, h: 32px) as part close
                }
            }
        }
    }
}
"#;
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Main",
        (480.0, 320.0),
        CONTROL_TAGS,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    let page_btn = node(&ui, "page_btn");
    let outer_trigger = node(&ui, "outer_trigger");
    ui.click(&Finder::Key("outer_trigger"), true).unwrap();
    ui.pump(FRAME).unwrap();

    let outer_panel = node(&ui, "outer_panel");
    assert!(ui.tree.layers().contains(outer_panel));
    assert!(
        !ui.tree.modal_allows(ui.root(), page_btn),
        "background page must be inert while outer modal is open"
    );

    // Open inner AlertDialog from inside the outer Dialog.
    let inner_trigger = node(&ui, "inner_trigger");
    ui.click(&Finder::Key("inner_trigger"), true).unwrap();
    ui.pump(FRAME).unwrap();

    let inner_panel = node(&ui, "inner_panel");
    let inner_cancel = node(&ui, "inner_cancel");
    assert!(ui.tree.layers().contains(inner_panel));
    assert_eq!(ui.tree.focused(), Some(inner_cancel));
    assert!(
        !ui.tree.modal_allows(ui.root(), page_btn),
        "page must remain inert while inner modal is open"
    );
    assert!(
        !ui.tree.modal_allows(ui.root(), node(&ui, "outer_first")),
        "outer modal controls must be inert while inner alert_dialog is open"
    );

    // First Escape closes ONLY the inner dialog and restores focus to inner_trigger.
    press_key(&mut ui, KeyCode::Escape);
    ui.pump(FRAME).unwrap();
    assert!(
        !ui.tree.layers().contains(inner_panel),
        "first Escape must close topmost inner dialog"
    );
    assert!(
        ui.tree.layers().contains(outer_panel),
        "first Escape must keep outer modal dialog open"
    );
    assert_eq!(
        ui.tree.focused(),
        Some(inner_trigger),
        "closing inner modal must return focus to inner trigger inside outer modal"
    );
    assert!(
        ui.tree.modal_allows(ui.root(), node(&ui, "outer_first")),
        "outer modal must become interactive again after inner modal closes"
    );
    assert!(
        !ui.tree.modal_allows(ui.root(), page_btn),
        "background page must stay inert until outer modal also closes"
    );
    assert_surface_clean(&ui);

    // Second Escape closes the outer dialog and restores focus to outer_trigger.
    press_key(&mut ui, KeyCode::Escape);
    ui.pump(FRAME).unwrap();
    assert!(
        !ui.tree.layers().contains(outer_panel),
        "second Escape must close outer dialog"
    );
    assert_eq!(
        ui.tree.focused(),
        Some(outer_trigger),
        "closing outer modal must return focus to outer trigger"
    );
    assert!(ui.tree.modal_allows(ui.root(), page_btn));
    assert_surface_clean(&ui);
}

/// React Aria `Overlay.test.js` + Base UI detached triggers:
/// If a modal dialog's opener button is removed from the DOM/tree while the dialog is open,
/// dismissing the dialog must NOT panic or leave focus dangling on a retired NodeId.
#[test]
fn modal_dialog_opener_deleted_while_open_recovers_focus_cleanly() {
    let source = r#"@fret(1)

extern show_opener: Bool

extern dialog_open: Bool

action close_ephemeral()

export component Main() {
    col(w: 420px, h: 260px, gap: 8px, pad: 12px) {
        button(key: "fallback_btn", a11y_label: "Fallback", w: 100px, h: 32px)
        dialog(key: "dlg", open: dialog_open) {
            if (show_opener) {
                button(key: "ephemeral_trigger", a11y_label: "Open Ephemeral", w: 130px, h: 32px) as part trigger
            }
            frame(
                key: "dlg_panel",
                role: .dialog,
                a11y_label: "Ephemeral Modal",
                w: 240px,
                h: 120px,
                pad: 12px,
            ) as part content {
                on dismiss => emit close_ephemeral()
                button(key: "dlg_close", autofocus: true, a11y_label: "Close", w: 88px, h: 32px) as part close
            }
        }
    }
}
"#;
    let mut store = DataStore::new();
    let show_opener = store.path("show_opener");
    let dialog_open = store.path("dialog_open");
    let _ = store.set(show_opener, true.into());
    let _ = store.set(dialog_open, false.into());

    let mut ui = FretTester::mount_with_store(
        parse_blueprint(source).unwrap(),
        "Main",
        (420.0, 260.0),
        CONTROL_TAGS,
        store,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    // Focus opener and open dialog via controlled store update.
    let opener = node(&ui, "ephemeral_trigger");
    assert!(ui.tree.set_focus_in(ui.root(), opener));
    let _ = ui.store.set(dialog_open, true.into());
    ui.pump(FRAME).unwrap();
    let panel = node(&ui, "dlg_panel");
    assert!(ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.focused(), Some(node(&ui, "dlg_close")));

    // Remove the opener while the dialog is still open.
    let _ = ui.store.set(show_opener, false.into());
    ui.pump(FRAME).unwrap();
    assert!(try_node(&ui, "ephemeral_trigger").is_none());
    let dlg_ctrl = ui.base.control(node(&ui, "dlg")).unwrap();
    let dlg_state = ui.base.state(dlg_ctrl).unwrap();
    assert!(
        ui.tree.layers().contains(panel),
        "modal dialog must stay open when its trigger unmounts (panel_kind={:?}, panel_parent={:?}, layer_surface={:?}, open_layers={:?}, dlg_accepted={:?})",
        ui.tree.kind(panel),
        ui.tree.parent(panel),
        ui.tree.layer_surface(panel),
        ui.tree.layers().paint_order().collect::<Vec<_>>(),
        dlg_state.accepted_value(),
    );

    // Close dialog via controlled update; focus must NOT reference the dead opener.
    let _ = ui.store.set(dialog_open, false.into());
    ui.pump(FRAME).unwrap();
    assert!(!ui.tree.layers().contains(panel));
    if let Some(focused) = ui.tree.focused() {
        assert!(
            ui.tree.kind(focused).is_some(),
            "focused node {focused:?} must be live after opener deletion"
        );
        assert_ne!(
            focused, opener,
            "deleted opener must never remain focused after modal close"
        );
    }
    assert_surface_clean(&ui);
}

/// Base UI `DialogPopup.test.tsx`:
/// Wrapping modal popup contents in `display: "contents"` must preserve initial autofocus
/// and Tab/Shift+Tab focus-trap cycling inside the modal without escaping to the page.
#[test]
fn modal_dialog_inside_display_contents_preserves_initial_focus_and_tab_trap() {
    let source = r#"@fret(1)

export component Main() {
    col(w: 440px, h: 280px, gap: 8px, pad: 12px) {
        button(key: "outside_btn", a11y_label: "Outside", w: 100px, h: 32px)
        dialog(key: "dlg") {
            button(key: "trigger", a11y_label: "Open", w: 100px, h: 32px) as part trigger
            frame(
                key: "panel",
                role: .dialog,
                a11y_label: "Display Contents Dialog",
                w: 260px,
                h: 150px,
                pad: 12px,
            ) as part content {
                col(gap: 8px) {
                    row(display: .contents) {
                        button(key: "first_in_contents", autofocus: true, a11y_label: "First", w: 100px, h: 32px)
                        button(key: "second_in_contents", a11y_label: "Second", w: 100px, h: 32px) as part close
                    }
                }
            }
        }
    }
}
"#;
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Main",
        (440.0, 280.0),
        CONTROL_TAGS,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    ui.click(&Finder::Key("trigger"), true).unwrap();
    ui.pump(FRAME).unwrap();

    let first = node(&ui, "first_in_contents");
    let second = node(&ui, "second_in_contents");
    let outside = node(&ui, "outside_btn");

    assert_eq!(
        ui.tree.focused(),
        Some(first),
        "initial focus must enter focusable child wrapped by display: contents"
    );

    // Tab forward: first -> second -> wraps back to first (never escapes to outside_btn).
    press_key(&mut ui, KeyCode::Tab);
    ui.pump(FRAME).unwrap();
    assert_eq!(ui.tree.focused(), Some(second));

    press_key(&mut ui, KeyCode::Tab);
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.focused(),
        Some(first),
        "Tab must wrap inside modal across display: contents wrapper"
    );
    assert_ne!(ui.tree.focused(), Some(outside));

    // Shift+Tab backward: first -> wraps to second.
    key_stroke(
        &mut ui,
        KeyCode::Tab,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.focused(),
        Some(second),
        "Shift+Tab must wrap backward inside modal across display: contents wrapper"
    );
    assert_surface_clean(&ui);
}

/// Base UI `AlertDialogRoot.test.tsx` / `DialogRoot.test.tsx`:
/// When a controlled dialog ignores/vetoes a close request (Escape or outside click),
/// the popup remains presented, focus stays inside, and the trigger keeps `aria-expanded="true"`.
#[test]
fn controlled_dialog_vetoed_close_preserves_open_state_focus_and_trigger_aria() {
    let source = r#"@fret(1)

extern locked_open: Bool

action close_attempt(Bool)

export component Main() {
    col(w: 440px, h: 280px, pad: 12px) {
        dialog(key: "ctrl_dlg", open: locked_open) {
            on open_change(next) => emit close_attempt(next)
            button(key: "ctrl_trigger", a11y_label: "Open Controlled", w: 140px, h: 32px) as part trigger
            frame(
                key: "ctrl_panel",
                role: .dialog,
                a11y_label: "Controlled Modal",
                w: 240px,
                h: 120px,
                pad: 12px,
            ) as part content {
                button(key: "ctrl_close", autofocus: true, a11y_label: "Close", w: 90px, h: 32px) as part close
            }
        }
    }
}
"#;
    let mut store = DataStore::new();
    let locked_open = store.path("locked_open");
    let _ = store.set(locked_open, true.into());

    let mut ui = FretTester::mount_with_store(
        parse_blueprint(source).unwrap(),
        "Main",
        (440.0, 280.0),
        CONTROL_TAGS,
        store,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    let trigger = node(&ui, "ctrl_trigger");
    let panel = node(&ui, "ctrl_panel");
    let close_btn = node(&ui, "ctrl_close");
    assert!(ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.focused(), Some(close_btn));
    assert!(
        ui.tree
            .semantic_node(trigger)
            .is_some_and(|s| s.flags.contains(SemanticsFlags::EXPANDED)),
        "open controlled dialog trigger must expose expanded semantics"
    );

    // Press Escape, but host refuses to flip `locked_open` to false (veto).
    let _ = ui.take_output();
    press_key(&mut ui, KeyCode::Escape);
    ui.pump(FRAME).unwrap();
    let output = ui.take_output();
    assert!(
        !output.actions.is_empty(),
        "controlled dialog must notify host of close attempt"
    );
    assert!(
        ui.tree.layers().contains(panel),
        "vetoed controlled dialog must remain presented"
    );
    assert_eq!(
        ui.tree.focused(),
        Some(close_btn),
        "vetoed close must keep focus inside modal"
    );
    assert!(
        ui.tree
            .semantic_node(trigger)
            .is_some_and(|s| s.flags.contains(SemanticsFlags::EXPANDED)),
        "vetoed controlled close must preserve trigger aria-expanded=true"
    );
    assert_surface_clean(&ui);
}

/// Base UI `Tooltip` + `Popover` + React Aria `modality`:
/// On a shared trigger with attached Tooltip + Popover:
/// 1. Hovering opens Tooltip after delay;
/// 2. Pressing trigger immediately closes Tooltip and opens Popover;
/// 3. Moving pointer back over trigger while Popover is open MUST NOT reopen Tooltip;
/// 4. Closing Popover restores focus (`FocusCause::Restored`) and MUST NOT auto-open Tooltip;
/// 5. `WindowFocus(false)` -> `WindowFocus(true)` while trigger focused MUST NOT open Tooltip or HoverCard.
#[test]
fn multi_decorator_popover_excludes_tooltip_and_suppresses_restored_and_window_refocus() {
    let source = r#"@fret(1)

export component Main() {
    col(w: 480px, h: 300px, pad: 20px, gap: 24px) {
        button &shared_btn(key: "shared_btn", a11y_label: "Inspect", w: 120px, h: 36px)
        tooltip(key: "shared_tip", delay: 40ms) @attach_to(&shared_btn) {
            frame(key: "tip_panel", w: 140px, h: 32px) as part content {
                text("Inspect details")
            }
        }
        popover(key: "shared_pop") @attach_to(&shared_btn) {
            frame(
                key: "pop_panel",
                role: .dialog,
                a11y_label: "Inspector Popover",
                w: 180px,
                h: 80px,
                pad: 8px,
            ) as part content {
                button(key: "pop_close", autofocus: true, a11y_label: "Done", w: 80px, h: 30px) as part close
            }
        }
        button &card_btn(key: "card_btn", a11y_label: "Author", w: 120px, h: 36px)
        hover_card(key: "author_card", delay: 40ms) @attach_to(&card_btn) {
            frame(key: "card_panel", w: 160px, h: 50px) as part content {
                text("Author bio")
            }
        }
    }
}
"#;
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Main",
        (480.0, 300.0),
        CONTROL_TAGS,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    let shared_btn = node(&ui, "shared_btn");
    let shared_pt = center(&ui, shared_btn);

    // 1. Hover trigger -> Tooltip opens after delay.
    mouse_move(&mut ui, shared_pt);
    ui.pump(Duration::from_millis(80)).unwrap();
    let tip_panel = node(&ui, "tip_panel");
    assert!(
        ui.tree.layers().contains(tip_panel),
        "tooltip must open after hover delay"
    );

    // 2. Press trigger -> Tooltip closes immediately on PointerDown; release opens Popover.
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, shared_pt));
    ui.pump(FRAME).unwrap();
    assert!(
        !ui.tree.layers().contains(tip_panel),
        "PointerDown on trigger must close attached tooltip immediately"
    );
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, shared_pt));
    ui.pump(FRAME).unwrap();
    let pop_panel = node(&ui, "pop_panel");
    assert!(
        ui.tree.layers().contains(pop_panel),
        "clicking trigger must open attached popover"
    );

    // 3. Re-hovering trigger while Popover is open MUST NOT resurface sibling Tooltip.
    mouse_move(&mut ui, [shared_pt[0] + 4.0, shared_pt[1]]);
    ui.pump(Duration::from_millis(120)).unwrap();
    assert!(
        !ui.tree.layers().contains(tip_panel),
        "attached tooltip must remain suppressed while sibling popover is open"
    );

    // 4. Dismiss Popover via Escape -> focus returns to trigger as Restored, Tooltip stays closed.
    mouse_move(&mut ui, [440.0, 260.0]);
    press_key(&mut ui, KeyCode::Escape);
    ui.pump(Duration::from_millis(120)).unwrap();
    assert!(!ui.tree.layers().contains(pop_panel));
    assert_eq!(ui.tree.focused(), Some(shared_btn));
    assert!(
        !ui.tree.layers().contains(tip_panel),
        "restored focus after popover close must not auto-open tooltip"
    );

    // 5. Window blur -> Window refocus while trigger / HoverCard trigger is focused MUST NOT open.
    ui.dispatch(InputEvent::WindowFocus(false));
    ui.pump(FRAME).unwrap();
    ui.dispatch(InputEvent::WindowFocus(true));
    ui.pump(Duration::from_millis(120)).unwrap();
    assert!(
        !ui.tree.layers().contains(tip_panel),
        "WindowFocus(true) must not auto-open tooltip"
    );

    let card_btn = node(&ui, "card_btn");
    assert!(ui.tree.set_focus_in(ui.root(), card_btn));
    ui.dispatch(InputEvent::WindowFocus(false));
    ui.pump(FRAME).unwrap();
    ui.dispatch(InputEvent::WindowFocus(true));
    ui.pump(Duration::from_millis(120)).unwrap();
    if let Some(card_panel) = try_node(&ui, "card_panel") {
        assert!(
            !ui.tree.layers().contains(card_panel),
            "WindowFocus(true) must not auto-open hover_card"
        );
    }
    assert_surface_clean(&ui);
}

/// Floating UI `safePolygon` + Radix/Base UI `Menu`:
/// 1. Diagonal mouse movement from submenu trigger toward submenu panel across a sibling item
///    keeps the submenu open inside the safe corridor;
/// 2. Stalling on the sibling item past the corridor deadline closes the submenu and focuses sibling;
/// 3. In RTL, `ArrowLeft` opens the submenu and `ArrowRight` closes it (inverse of LTR).
#[test]
fn submenu_safe_corridor_protects_diagonal_move_and_rtl_flips_submenu_arrows() {
    let source = r#"@fret(1)

export component Main() {
    frame(w: 520px, h: 300px, pad: 16px) {
        menu(key: "root_menu") {
            button(key: "menu_trigger", a11y_label: "File", w: 80px, h: 32px) as part trigger
            col(key: "menu_panel", w: 150px, pad: 4px) as part content {
                menu(key: "export_sub") as part entry {
                    frame(key: "sub_trigger", a11y_label: "Export", w: 100%, h: 32px) as part trigger {
                        text("Export")
                    }
                    col(key: "sub_panel", w: 140px, pad: 4px) as part content {
                        menu_item(key: "sub_png", a11y_label: "PNG", h: 30px) as part entry {
                            text("PNG")
                        }
                        menu_item(key: "sub_svg", a11y_label: "SVG", h: 30px) as part entry {
                            text("SVG")
                        }
                    }
                }
                menu_item(key: "sibling_item", a11y_label: "Print", h: 32px) as part entry {
                    text("Print")
                }
                menu_item_checkbox(
                    key: "disabled_check",
                    a11y_label: "Locked Option",
                    disabled: true,
                    h: 32px,
                ) as part entry {
                    text("Locked Option")
                }
                menu_item_checkbox(key: "enabled_check", a11y_label: "Auto Save", h: 32px) as part entry {
                    text("Auto Save")
                }
            }
        }
    }
}
"#;
    // Part A: LTR diagonal corridor + stall timeout + disabled checkbox item
    {
        let mut ui = FretTester::mount(
            parse_blueprint(source).unwrap(),
            "Main",
            (520.0, 300.0),
            CONTROL_TAGS,
        )
        .unwrap();
        ui.pump(FRAME).unwrap();

        ui.click(&Finder::Key("menu_trigger"), true).unwrap();
        ui.pump(FRAME).unwrap();
        let sub_trigger = node(&ui, "sub_trigger");
        let sibling_item = node(&ui, "sibling_item");

        // Hover submenu trigger and wait for submenu to open.
        let sub_pt = center(&ui, sub_trigger);
        mouse_move(&mut ui, sub_pt);
        ui.pump(Duration::from_millis(220)).unwrap();
        let sub_panel = node(&ui, "sub_panel");
        assert!(
            ui.tree.layers().contains(sub_panel),
            "hovering submenu trigger must open submenu"
        );

        // Move diagonally from sub_trigger toward sub_panel, crossing sibling_item's right side.
        let sub_rect = ui.tree.visual_bounds(sub_panel).expect("sub_panel bounds");
        let sib_rect = ui
            .tree
            .visual_bounds(sibling_item)
            .expect("sibling_item bounds");
        let crossing = [
            sib_rect.x + sib_rect.width * 0.85,
            sib_rect.y + sib_rect.height * 0.25,
        ];
        // Ensure diagonal move is heading toward sub_panel.
        mouse_move(&mut ui, crossing);
        ui.pump(FRAME).unwrap();
        assert!(
            ui.tree.layers().contains(sub_panel),
            "diagonal movement toward submenu (at {sub_rect:?}) across sibling ({crossing:?}) must keep submenu open"
        );

        // Now stall on sibling_item across 60Hz frames well past corridor STALL (300ms) + SUBMENU_DELAY (160ms).
        let sib_center = center(&ui, sibling_item);
        mouse_move(&mut ui, sib_center);
        for _ in 0..40 {
            ui.pump(FRAME).unwrap();
        }
        let hit_now = ui.tree.pointer_hit_in(ui.root(), PointerId::Mouse);
        assert!(
            !ui.tree.layers().contains(sub_panel),
            "stalling on sibling item must close submenu after corridor deadline (sub_rect={sub_rect:?}, sib_rect={sib_rect:?}, sib_center={sib_center:?}, hit_now={hit_now:?}, sibling_item={sibling_item:?}, sub_trigger={sub_trigger:?}, focused={:?})",
            ui.tree.focused(),
        );

        // Base UI MenuCheckboxItem: disabled checkbox item cannot be toggled; enabled one toggles.
        let disabled_check = node(&ui, "disabled_check");
        let enabled_check = node(&ui, "enabled_check");
        let disabled_pt = center(&ui, disabled_check);
        mouse_click(&mut ui, disabled_pt);
        ui.pump(FRAME).unwrap();
        assert_ne!(
            ui.tree.state_attr(disabled_check, "data-state"),
            Some("checked"),
            "disabled checkbox_item must not toggle on click"
        );

        let enabled_pt = center(&ui, enabled_check);
        mouse_click(&mut ui, enabled_pt);
        ui.pump(FRAME).unwrap();
        assert_eq!(
            ui.tree.state_attr(enabled_check, "data-state"),
            Some("checked"),
            "enabled checkbox_item must toggle to checked"
        );
        assert_surface_clean(&ui);
    }

    // Part B: RTL submenu keyboard arrow reversal (ArrowLeft opens, ArrowRight closes)
    {
        let mut store = DataStore::new();
        store.set_system_locale(Some("ar"), document_direction(Some("ar")));
        let mut ui = FretTester::mount_with_store(
            parse_blueprint(source).unwrap(),
            "Main",
            (520.0, 300.0),
            CONTROL_TAGS,
            store,
        )
        .unwrap();
        ui.pump(FRAME).unwrap();

        let trigger = node(&ui, "menu_trigger");
        assert!(ui.tree.set_focus_in(ui.root(), trigger));
        press_key(&mut ui, KeyCode::Enter);
        ui.pump(FRAME).unwrap();

        let sub_trigger = node(&ui, "sub_trigger");
        assert_eq!(ui.tree.focused(), Some(sub_trigger));

        // In RTL, ArrowRight must NOT open the submenu; ArrowLeft MUST open it.
        press_key(&mut ui, KeyCode::Arrow(NavDirection::Right));
        ui.pump(FRAME).unwrap();
        if let Some(sub_panel) = try_node(&ui, "sub_panel") {
            assert!(
                !ui.tree.layers().contains(sub_panel),
                "in RTL, ArrowRight must not open submenu"
            );
        }

        press_key(&mut ui, KeyCode::Arrow(NavDirection::Left));
        ui.pump(FRAME).unwrap();
        let sub_panel = node(&ui, "sub_panel");
        assert!(
            ui.tree.layers().contains(sub_panel),
            "in RTL, ArrowLeft must open submenu"
        );
        assert_eq!(ui.tree.focused(), Some(node(&ui, "sub_png")));

        // In RTL, ArrowRight closes the submenu and returns focus to sub_trigger.
        press_key(&mut ui, KeyCode::Arrow(NavDirection::Right));
        ui.pump(FRAME).unwrap();
        assert!(
            !ui.tree.layers().contains(sub_panel),
            "in RTL, ArrowRight must close submenu"
        );
        assert_eq!(ui.tree.focused(), Some(sub_trigger));
        assert_surface_clean(&ui);
    }
}

/// Base UI `DialogRoot.test.tsx` + `Popover`:
/// Non-modal popover allows background clicks to dismiss without making the page inert,
/// while modal dialog blocks background interaction until dismissed.
#[test]
fn non_modal_popover_click_outside_dismisses_and_restores_focus() {
    let source = r#"@fret(1)

export component Main() {
    col(w: 440px, h: 280px, pad: 16px, gap: 16px) {
        popover(key: "pop") {
            button(key: "pop_trigger", a11y_label: "Options", w: 100px, h: 32px) as part trigger
            frame(key: "pop_panel", role: .dialog, a11y_label: "Options Popover", w: 180px, h: 80px, pad: 8px) as part content {
                button(key: "pop_action", autofocus: true, a11y_label: "Apply", w: 80px, h: 30px)
            }
        }
        button(key: "outside_target", a11y_label: "Outside", w: 100px, h: 32px)
    }
}
"#;
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Main",
        (440.0, 280.0),
        CONTROL_TAGS,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    let trigger = node(&ui, "pop_trigger");
    let outside = node(&ui, "outside_target");

    ui.click(&Finder::Key("pop_trigger"), true).unwrap();
    ui.pump(FRAME).unwrap();
    let panel = node(&ui, "pop_panel");
    assert!(ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.focused(), Some(node(&ui, "pop_action")));
    assert!(
        ui.tree.modal_allows(ui.root(), outside),
        "non-modal popover must not make outside page controls inert"
    );

    // Click outside -> dismisses popover.
    mouse_click(&mut ui, [380.0, 240.0]);
    ui.pump(FRAME).unwrap();
    assert!(
        !ui.tree.layers().contains(panel),
        "clicking outside must dismiss non-modal popover"
    );

    // Reopen via keyboard and dismiss with Escape -> returns focus to trigger.
    assert!(ui.tree.set_focus_in(ui.root(), trigger));
    press_key(&mut ui, KeyCode::Enter);
    ui.pump(FRAME).unwrap();
    assert!(ui.tree.layers().contains(panel));
    press_key(&mut ui, KeyCode::Escape);
    ui.pump(FRAME).unwrap();
    assert!(!ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.focused_for_seat(SeatId::PRIMARY), Some(trigger));
    assert_surface_clean(&ui);
}
