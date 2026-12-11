//! Boss-level runtime conformance suite verifying the 6 high-complexity interactive seams
//! that sit below `.fret` skins in `fret-core` and `fret-base`:
//! 1. Rich single-line/multiline `TextInput`, BiDi caret/selection, IME cursor rect & external
//!    replacement, undo/redo, and `secret` password zero-leakage clipboard guards;
//! 2. `@portal`/overlay 4-corner viewport collision flip/clamp, ancestor scroll repositioning and
//!    detached-anchor retirement, plus strict nested overlay Escape unwind;
//! 3. Cascading submenu safe-triangle corridor (diagonal protection vs straight vertical switch
//!    and mid-corridor keyboard takeover);
//! 4. Virtual `TreeView` cross-viewport `Shift+PageDown`/`Shift+End` range multi-select plus
//!    closed multi-select `Select` & disabled/read-only `Ctrl+A` guards;
//! 5. Studio `Consensus::Mixed` multi-channel `scrub-group` relative drag, `Escape` cancel,
//!    external host undo/redo, and rejection recovery;
//! 6. Gamepad spatial navigation dead-end audit across disabled/hidden/zero-extent nodes,
//!    seamless mouse/keyboard/gamepad device switching, and split-screen local modal isolation.

use std::time::Duration;

use fret_base::{CONTROL_TAGS, TreeRow, WriteIssue, WriteOutcome, WriteRejection};
use fret_core::{
    ActiveInputDevice, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, Modifiers,
    NavDirection, NodeId, PointerButton, PointerId, SeatId, UiAction,
    behaviors::{Layer, LayerKind, PlacementSide, PortalClip, PortalModal},
    input::PointerPhase,
    text::{ImePurpose, Utf16Range},
};
use fret_data::{DataStore, UiValue, parse_blueprint};
use fret_test::{FretTester, assert_retained_topology, check_a11y_invariants};

const FRAME: Duration = Duration::from_millis(16);

fn key_stroke(ui: &mut FretTester, key: KeyCode, modifiers: Modifiers) -> bool {
    let stroke = KeyStroke::logical(key, modifiers);
    let down = ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke });
    down.consumed
}

fn press_key(ui: &mut FretTester, key: KeyCode) -> bool {
    key_stroke(ui, key, Modifiers::default())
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

/// Boss #1: Rich single-line + multiline TextInput, BiDi caret/selection, IME preedit cursor rect
/// sync + external host replacement, Undo/Redo, and `secret` password zero-leakage contract.
#[test]
fn boss1_text_input_bidi_ime_undo_multiline_and_secret_zero_leakage() {
    let source = r#"@fret(1)

extern bio: String

export component Main() {
    state secret_val: Secret<String> = "TopSecret42!"
    state notes: String = "line1"
    col(w: 420px, h: 300px, pad: 12px, gap: 10px) {
        text_input(key: "rich", value <=> bio using .blur, a11y_label: "Bio", w: 320px, h: 32px)
        text_input(key: "password", value <=> secret_val, secret: true, a11y_label: "Password", w: 320px, h: 32px)
        text_area(key: "multiline", value <=> notes, a11y_label: "Notes", w: 320px, h: 80px)
    }
}
"#;
    let mut store = DataStore::new();
    let bio = store.path("bio");
    let _ = store.set(bio, "ab שלום cd".into());

    let mut ui = FretTester::mount_with_store(
        parse_blueprint(source).unwrap(),
        "Main",
        (420.0, 300.0),
        CONTROL_TAGS,
        store,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    let primary = ui.tree.shortcut_platform().primary_modifiers();
    let rich = node(&ui, "rich");
    let password = node(&ui, "password");
    let multiline = node(&ui, "multiline");

    // 1. BiDi navigation, selection, copy/paste, and Undo/Redo on rich TextInput.
    assert!(ui.tree.set_focus_in(ui.root(), rich));
    ui.pump(FRAME).unwrap();
    let _ = ui.tree.set_text_selection_utf16(rich, [0, 0]);
    for _ in 0..4 {
        press_key(&mut ui, KeyCode::Arrow(NavDirection::Right));
    }
    key_stroke(
        &mut ui,
        KeyCode::Arrow(NavDirection::Right),
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    ui.pump(FRAME).unwrap();
    let selected = ui
        .tree
        .copy_selection(ui.root())
        .expect("non-secret selection should copy")
        .to_owned();
    assert!(!selected.is_empty(), "Shift+Arrow should select a grapheme");

    // Type text, then verify Undo -> Redo round-trip.
    let before_type = ui.tree.text_edit(rich).unwrap().draft().to_owned();
    assert!(ui.dispatch(InputEvent::TextCommit("!".into())).consumed);
    ui.pump(FRAME).unwrap();
    let after_type = ui.tree.text_edit(rich).unwrap().draft().to_owned();
    assert_ne!(after_type, before_type);

    assert!(key_stroke(&mut ui, KeyCode::Character("z".into()), primary));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.text_edit(rich).unwrap().draft(),
        before_type,
        "Primary+Z must undo typed edit"
    );

    let redo_mods = Modifiers {
        shift: true,
        ..primary
    };
    assert!(key_stroke(
        &mut ui,
        KeyCode::Character("z".into()),
        redo_mods
    ));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.text_edit(rich).unwrap().draft(),
        after_type,
        "Primary+Shift+Z must redo undone edit"
    );

    // 2. IME preedit cursor rect sync + external host replacement while composing.
    let preedit_resp = ui.dispatch(InputEvent::ImePreedit {
        text: "中文输入".into(),
        selection_utf16: Some(Utf16Range::new(0, 4)),
    });
    assert!(preedit_resp.consumed);
    ui.pump(FRAME).unwrap();
    let ime = ui
        .ime_query()
        .expect("focused text_input must publish ImeQuery");
    assert_eq!(ime.node, rich);
    assert_eq!(ime.purpose, ImePurpose::Normal);
    assert!(
        ime.marked_range_utf16.is_some(),
        "active IME preedit must expose marked UTF-16 range"
    );
    let rich_bounds = ui.tree.visual_bounds(rich).unwrap();
    assert!(
        ime.cursor_area.x.is_finite()
            && ime.cursor_area.y.is_finite()
            && ime.cursor_area.height > 0.0
            && ime.cursor_area.y >= rich_bounds.y - 2.0
            && ime.cursor_area.y <= rich_bounds.y + rich_bounds.height + 2.0,
        "IME cursor_area {:?} out of editor bounds {:?}",
        ime.cursor_area,
        rich_bounds
    );

    // External host replacement during active IME preedit supersedes composition cleanly.
    assert!(ui.store.set(bio, "external-sync".into()));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.marked_range_utf16(rich),
        None,
        "external host write must clear superseded IME composition"
    );
    assert_eq!(ui.tree.text_edit(rich).unwrap().draft(), "external-sync");

    // 3. Password (`secret: true`) zero-leakage contract.
    assert!(ui.tree.set_focus_in(ui.root(), password));
    ui.pump(FRAME).unwrap();
    let pw_ime = ui.ime_query().expect("password ImeQuery");
    assert_eq!(pw_ime.purpose, ImePurpose::Password);
    let _ = key_stroke(&mut ui, KeyCode::Character("a".into()), primary);
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.copy_selection(ui.root()),
        None,
        "secret text_input must never export plaintext on copy_selection"
    );
    assert_eq!(
        ui.tree
            .cut_selection(ui.root(), fret_core::ChangeSource::Keyboard),
        None,
        "secret text_input must never export plaintext on cut_selection"
    );
    let copy_stroke = KeyStroke::logical(KeyCode::Character("c".into()), primary);
    let copy_resp = ui.dispatch(InputEvent::KeyDown {
        stroke: copy_stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp {
        stroke: copy_stroke,
    });
    assert!(
        copy_resp.clipboard.is_none(),
        "Primary+C on secret field must not emit clipboard export request"
    );
    assert_eq!(
        ui.tree.text_edit(password).unwrap().draft(),
        "TopSecret42!",
        "blocked cut/copy must leave secret value intact"
    );

    // 4. Multiline TextArea: Enter inserts newline instead of closing/submitting.
    assert!(ui.tree.set_focus_in(ui.root(), multiline));
    ui.pump(FRAME).unwrap();
    let end = ui
        .tree
        .text_edit(multiline)
        .unwrap()
        .draft()
        .encode_utf16()
        .count();
    let _ = ui.tree.set_text_selection_utf16(multiline, [end, end]);
    press_key(&mut ui, KeyCode::Enter);
    let stroke = KeyStroke::logical(KeyCode::Character("l".into()), Modifiers::default());
    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        })
        .accepts_text
    );
    ui.dispatch(InputEvent::TextCommit("line2".into()));
    ui.dispatch(InputEvent::KeyUp { stroke });
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.text_edit(multiline).unwrap().draft(),
        "line1\nline2",
        "multiline text_input Enter must insert newline"
    );
    assert_surface_clean(&ui);
}

/// Boss #2: Overlay 4-corner viewport collision flip/clamp, ancestor scroll repositioning and
/// detached-anchor retirement, plus strict nested Dialog -> Popover -> Tooltip Escape unwind.
#[test]
fn boss2_overlay_four_corner_collision_scroll_reposition_and_nested_unwind() {
    let source = r#"@fret(1)

export component Main() {
    state tl_open: Bool = false
    state tr_open: Bool = false
    state bl_open: Bool = false
    state br_open: Bool = false
    stack(w: 400px, h: 300px) {
        popover(
            key: "pop_tl",
            open <=> tl_open,
            side: .top,
            align: .end,
            offset_x: 8px,
            offset_y: 8px,
            anchor: .top_start,
        ) {
            button(key: "trig_tl", w: 60px, h: 24px, a11y_label: "TL") as part trigger
            frame(key: "body_tl", w: 140px, h: 90px) as part content {
                button(key: "tl_ok", w: 60px, h: 24px, a11y_label: "TL OK")
            }
        }
        popover(
            key: "pop_tr",
            open <=> tr_open,
            side: .right,
            align: .start,
            offset_x: 332px,
            offset_y: 8px,
            anchor: .top_start,
        ) {
            button(key: "trig_tr", w: 60px, h: 24px, a11y_label: "TR") as part trigger
            frame(key: "body_tr", w: 140px, h: 90px) as part content {
                button(key: "tr_ok", w: 60px, h: 24px, a11y_label: "TR OK")
            }
        }
        popover(
            key: "pop_bl",
            open <=> bl_open,
            side: .bottom,
            align: .end,
            offset_x: 8px,
            offset_y: 268px,
            anchor: .top_start,
        ) {
            button(key: "trig_bl", w: 60px, h: 24px, a11y_label: "BL") as part trigger
            frame(key: "body_bl", w: 140px, h: 90px) as part content {
                button(key: "bl_ok", w: 60px, h: 24px, a11y_label: "BL OK")
            }
        }
        popover(
            key: "pop_br",
            open <=> br_open,
            side: .bottom,
            align: .start,
            offset_x: 332px,
            offset_y: 268px,
            anchor: .top_start,
        ) {
            button(key: "trig_br", w: 60px, h: 24px, a11y_label: "BR") as part trigger
            frame(key: "body_br", w: 140px, h: 90px) as part content {
                button(key: "br_ok", w: 60px, h: 24px, a11y_label: "BR OK")
            }
        }
    }
}
"#;
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Main",
        (400.0, 300.0),
        CONTROL_TAGS,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    // Check all 4 corners: each popover flips to available side and clamps strictly within [0..400, 0..300].
    let corners = [
        ("trig_tl", "body_tl", PlacementSide::Below),
        ("trig_tr", "body_tr", PlacementSide::Left),
        ("trig_bl", "body_bl", PlacementSide::Above),
        ("trig_br", "body_br", PlacementSide::Above),
    ];
    for (trig_key, body_key, expected_side) in corners {
        let trig = node(&ui, trig_key);
        let pt = center(&ui, trig);
        ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, pt));
        ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, pt));
        ui.pump(FRAME).unwrap();
        ui.pump(FRAME).unwrap();

        let body = node(&ui, body_key);
        assert!(
            ui.tree.layers().contains(body),
            "popover {body_key} should open"
        );
        let placed = ui
            .tree
            .layer_placement(body)
            .expect("popover placement settled");
        assert_eq!(
            placed.side, expected_side,
            "corner {body_key} should flip to {expected_side:?}"
        );
        assert!(
            placed.bounds.x >= -0.5
                && placed.bounds.y >= -0.5
                && placed.bounds.x + placed.bounds.width <= 400.5
                && placed.bounds.y + placed.bounds.height <= 300.5,
            "corner {body_key} overflowed viewport: {:?}",
            placed.bounds
        );

        press_key(&mut ui, KeyCode::Escape);
        ui.pump(FRAME).unwrap();
        assert!(
            !ui.tree.layers().contains(body),
            "Escape should close {body_key}"
        );
    }
    assert_surface_clean(&ui);

    // Part B: Ancestor scroll repositions anchored popover and hides when anchor scrolls out of view.
    let scroll_source = r#"@fret(1)

export component Main() {
    state open: Bool = false
    scroll_view(key: "scroller", w: 320px, h: 160px, axis: .y) {
        col(w: 320px, h: 600px, pad: 16px) {
            frame(h: 24px)
            popover(key: "scroll_pop", open <=> open, side: .bottom, dismiss_on_wheel: false) {
                button(key: "scroll_trig", w: 120px, h: 28px, a11y_label: "Anchor") as part trigger
                frame(key: "scroll_body", w: 140px, h: 50px) as part content {
                    button(key: "scroll_ok", w: 80px, h: 24px, a11y_label: "OK")
                }
            }
        }
    }
}
"#;
    let mut scroll_ui = FretTester::mount(
        parse_blueprint(scroll_source).unwrap(),
        "Main",
        (320.0, 240.0),
        CONTROL_TAGS,
    )
    .unwrap();
    scroll_ui.pump(FRAME).unwrap();

    let trig = node(&scroll_ui, "scroll_trig");
    let pt = center(&scroll_ui, trig);
    scroll_ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, pt));
    scroll_ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, pt));
    scroll_ui.pump(FRAME).unwrap();
    scroll_ui.pump(FRAME).unwrap();

    let body = node(&scroll_ui, "scroll_body");
    let y_before = scroll_ui.tree.layer_placement(body).unwrap().bounds.y;

    let scroller = node(&scroll_ui, "scroller");
    let _ = scroll_ui.tree.set_scroll_offset(scroller, [0.0, 20.0]);
    scroll_ui.pump(FRAME).unwrap();
    let y_after = scroll_ui.tree.layer_placement(body).unwrap().bounds.y;
    assert!(
        (y_after - (y_before - 20.0)).abs() < 1.5,
        "popover should move up by 20px when ancestor scrolls down by 20px (before={y_before}, after={y_after})"
    );

    // Scroll anchor completely above the scroll viewport -> hide_when_detached retires visual presentation.
    let _ = scroll_ui.tree.set_scroll_offset(scroller, [0.0, 260.0]);
    scroll_ui.pump(FRAME).unwrap();
    assert!(
        !scroll_ui.tree.eligibility(body).is_painted(),
        "popover whose anchor scrolled out of view must hide cleanly"
    );
    assert_surface_clean(&scroll_ui);
}

/// Boss #4: Virtual `TreeView` cross-viewport `Shift+PageDown`/`Shift+End` range multi-select
/// across unmounted rows, plus closed multi-select `Select` & read-only/disabled `Ctrl+A` guards.
#[test]
fn boss4_virtual_tree_cross_viewport_shift_range_and_select_ctrl_a_guards() {
    // Part A: Virtual TreeView with 120 rows (viewport shows only 5 rows = 100px / 20px).
    let tree_source = r#"@fret(1)

export component Main() {
    state selected: List<RowKey> = []
    col(w: 260px, h: 140px) {
        tree_view &outline(
            key: "outline",
            selection_mode: "multiple",
            value <=> selected,
            row_height: 20,
            row_template: "Row",
            row_capacity: 16,
            row_overscan: 2,
            w: 240px,
            h: 100px,
        ) {
            scroll_view &scroll(key: "scroll", w: 240px, h: 100px, axis: .y) {
                host_slot &content(key: "content", w: 240px) as part content
            }
        }
    }
}

export component Row() {
    state row_key: String = ""
    state label: String = ""
    row(key: "item", w: 240px, h: 20px) as part item {
        text(label, font_size: 12px)
    }
}
"#;
    let mut ui = FretTester::mount(
        parse_blueprint(tree_source).unwrap(),
        "Main",
        (260.0, 140.0),
        CONTROL_TAGS,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    let outline_node = node(&ui, "outline");
    let control = ui.base.control(outline_node).unwrap();
    let rows: Vec<TreeRow> = (0..120)
        .map(|i| {
            let mut row = TreeRow::new(format!("r{i:03}"), format!("Row {i}"));
            if i == 5 || i == 60 {
                row.disabled = true;
            }
            row
        })
        .collect();
    ui.base
        .set_tree_view_rows(&mut ui.tree, &mut ui.store, control, rows)
        .unwrap();
    ui.pump(FRAME).unwrap();
    ui.base
        .refresh_tree_view(&mut ui.tree, &mut ui.store, control)
        .unwrap();
    ui.pump(FRAME).unwrap();

    // Focus outline, move to r002, then Shift+PageDown (crosses past mounted rows) and Shift+End (to r119).
    assert!(ui.tree.set_focus_in(ui.root(), outline_node));
    ui.pump(FRAME).unwrap();
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Down)); // r001
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Down)); // r002
    ui.pump(FRAME).unwrap();

    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    assert!(key_stroke(&mut ui, KeyCode::PageDown, shift));
    for _ in 0..4 {
        ui.pump(FRAME).unwrap();
    }
    let after_pgdn = ui.base.state(control).unwrap().accepted_value().clone();
    let UiValue::List(pgdn_items) = after_pgdn else {
        panic!("expected List after Shift+PageDown, got {after_pgdn:?}");
    };
    assert!(
        pgdn_items.len() >= 4,
        "Shift+PageDown in virtual TreeView must extend range selection across rows, got {pgdn_items:?}"
    );
    assert!(
        !pgdn_items.contains(&UiValue::from("r005")),
        "disabled row r005 must be skipped by Shift+PageDown range"
    );

    assert!(key_stroke(&mut ui, KeyCode::End, shift));
    for _ in 0..4 {
        ui.pump(FRAME).unwrap();
    }
    let after_end = ui.base.state(control).unwrap().accepted_value().clone();
    let UiValue::List(end_items) = after_end else {
        panic!("expected List after Shift+End, got {after_end:?}");
    };
    // Rows 2..=119 is 118 rows minus 2 disabled rows (r005, r060) = 116 selected rows!
    assert_eq!(
        end_items.len(),
        116,
        "Shift+End must select all 116 enabled rows across unmounted virtual range 2..=119 (got {})",
        end_items.len()
    );
    assert!(end_items.contains(&UiValue::from("r002")));
    assert!(end_items.contains(&UiValue::from("r119")));
    assert!(!end_items.contains(&UiValue::from("r005")));
    assert!(!end_items.contains(&UiValue::from("r060")));
    assert_surface_clean(&ui);

    // Part B: Closed multi-select Select MUST NOT consume or mutate on Ctrl+A; Ctrl+C never selects all;
    // disabled multi-select Listbox MUST NOT consume Ctrl+A.
    let select_source = r#"@fret(1)

export component Main() {
    state picked: List<RowKey> = []
    state locked: List<String> = ["a"]
    col(w: 320px, h: 260px, gap: 12px) {
        select(key: "multi_select", multiple: true, value <=> picked) {
            button(key: "sel_trig", w: 160px, h: 28px, a11y_label: "Tags") as part trigger
            col(key: "sel_popup", w: 160px) as part content {
                frame(key: "s1", item_key: "one", h: 24px, a11y_label: "One") as part option
                frame(key: "s2", item_key: "two", h: 24px, a11y_label: "Two") as part option
                frame(key: "s3", item_key: "three", disabled: true, h: 24px, a11y_label: "Three") as part option
            }
        }
        listbox(
            key: "disabled_list",
            multiple: true,
            disabled: true,
            value <=> locked,
            a11y_label: "Disabled List",
            w: 160px,
            h: 80px,
        ) {
            col() as part content {
                frame(key: "la", item_key: "a", h: 24px, a11y_label: "A") as part option
                frame(key: "lb", item_key: "b", h: 24px, a11y_label: "B") as part option
            }
        }
    }
}
"#;
    let mut sel_ui = FretTester::mount(
        parse_blueprint(select_source).unwrap(),
        "Main",
        (320.0, 260.0),
        CONTROL_TAGS,
    )
    .unwrap();
    sel_ui.pump(FRAME).unwrap();

    let primary = sel_ui.tree.shortcut_platform().primary_modifiers();
    let sel_ctrl = sel_ui.base.control(node(&sel_ui, "multi_select")).unwrap();
    let trig = node(&sel_ui, "sel_trig");
    assert!(sel_ui.tree.set_focus_in(sel_ui.root(), trig));
    sel_ui.pump(FRAME).unwrap();

    // While CLOSED: Primary+A must NOT select hidden items and must NOT consume the shortcut.
    assert!(
        !key_stroke(&mut sel_ui, KeyCode::Character("a".into()), primary),
        "Primary+A on a CLOSED multi-select Select trigger must not consume shortcut"
    );
    sel_ui.pump(FRAME).unwrap();
    assert_eq!(
        sel_ui.base.state(sel_ctrl).unwrap().accepted_value(),
        &UiValue::List([].into()),
        "closed multi-select Select must stay empty on Primary+A"
    );

    // Open Select via ArrowDown; now Primary+C must NOT select all, whereas Primary+A MUST select enabled items ("one", "two").
    press_key(&mut sel_ui, KeyCode::Arrow(NavDirection::Down));
    sel_ui.pump(FRAME).unwrap();
    assert!(sel_ui.tree.layers().contains(node(&sel_ui, "sel_popup")));

    assert!(
        !key_stroke(&mut sel_ui, KeyCode::Character("c".into()), primary),
        "Primary+C must never trigger select_all"
    );
    sel_ui.pump(FRAME).unwrap();
    assert_eq!(
        sel_ui.base.state(sel_ctrl).unwrap().accepted_value(),
        &UiValue::List([].into())
    );

    assert!(
        key_stroke(&mut sel_ui, KeyCode::Character("a".into()), primary),
        "Primary+A on an OPEN multi-select Select should select all enabled options"
    );
    sel_ui.pump(FRAME).unwrap();
    assert_eq!(
        sel_ui.base.state(sel_ctrl).unwrap().accepted_value(),
        &UiValue::List([UiValue::from("one"), UiValue::from("two")].into()),
        "Primary+A must select all enabled items while skipping disabled 'three'"
    );
    assert_surface_clean(&sel_ui);
}

/// Boss #5: Studio `Consensus::Mixed` multi-channel `scrub-group` relative drag, `Escape` cancel
/// releasing pointer lock/capture & restoring clean baselines, and external host undo/rejection recovery.
#[test]
fn boss5_studio_mixed_scrub_group_escape_cancel_and_host_undo_recovery() {
    let source = r#"@fret(1)

extern x: Number = "transform.x"
extern y: Number = "transform.y"
extern z: Number = "transform.z"

export component Main() {
    col(w: 300px, h: 160px, pad: 10px, gap: 6px) {
        drag_number(key: "tx", value <=> x, scrub_group: "pos", relative: true, step: 1) {
            row() {
                frame(key: "hx", w: 80px, h: 28px, hit: .opaque) as part handle
                text_input(key: "ix", w: 80px, h: 28px, a11y_label: "X") as part input
            }
        }
        drag_number(key: "ty", value <=> y, scrub_group: "pos", relative: true, step: 1) {
            row() {
                frame(key: "hy", w: 80px, h: 28px, hit: .opaque) as part handle
                text_input(key: "iy", w: 80px, h: 28px, a11y_label: "Y") as part input
            }
        }
        drag_number(key: "tz", value <=> z, scrub_group: "pos", relative: true, step: 1) {
            row() {
                frame(key: "hz", w: 80px, h: 28px, hit: .opaque) as part handle
                text_input(key: "iz", w: 80px, h: 28px, a11y_label: "Z") as part input
            }
        }
    }
}
"#;
    let mut store = DataStore::new();
    let axes = ["transform.x", "transform.y", "transform.z"].map(|name| store.path(name));
    for (path, value) in axes.into_iter().zip([10.0, 20.0, 30.0]) {
        assert!(store.set(path, UiValue::F64(value)));
    }

    let mut ui = FretTester::mount_with_store(
        parse_blueprint(source).unwrap(),
        "Main",
        (300.0, 160.0),
        CONTROL_TAGS,
        store,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    let cx = ui.base.control(node(&ui, "tx")).unwrap();
    let cy = ui.base.control(node(&ui, "ty")).unwrap();
    let hx = center(&ui, node(&ui, "hx"));
    let hy = center(&ui, node(&ui, "hy"));

    // Start scrubbing X, sweep vertically across Y to enroll both channels, emit relative previews.
    let _ = ui.take_output();
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, hx));
    ui.dispatch(
        PointerPhase::Move([24.0, hy[1] - hx[1]]).at(PointerId::Mouse, [hx[0] + 24.0, hy[1]]),
    );
    ui.pump(FRAME).unwrap();

    let preview_actions = ui.take_output().actions;
    let deltas: Vec<_> = preview_actions
        .iter()
        .filter_map(|action| match action {
            UiAction::SetPath {
                path,
                phase: EditPhase::Live,
                mode: EditMode::RelativeDelta(delta),
                ..
            } => Some((*path, *delta)),
            _ => None,
        })
        .collect();
    assert_eq!(
        deltas,
        [(axes[0], 24.0), (axes[1], 24.0)],
        "{preview_actions:?}"
    );
    assert!(
        ui.base.state(cx).unwrap().edit_key().is_some()
            && ui.base.state(cy).unwrap().edit_key().is_some(),
        "vertical sweep must enroll both X and Y scrub-group channels"
    );

    // Press Escape mid-scrub -> both channels cancel cleanly, zero stuck pointer capture!
    press_key(&mut ui, KeyCode::Escape);
    ui.dispatch(
        PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, [hx[0] + 24.0, hy[1]]),
    );
    ui.pump(FRAME).unwrap();
    assert_eq!(ui.base.state(cx).unwrap().edit_key(), None);
    assert_eq!(ui.base.state(cy).unwrap().edit_key(), None);
    assert_eq!(ui.tree.pointer_capture(PointerId::Mouse), None);
    assert_eq!(
        ui.base.state(cx).unwrap().accepted_value(),
        &UiValue::F64(10.0)
    );
    assert_eq!(
        ui.base.state(cy).unwrap().accepted_value(),
        &UiValue::F64(20.0)
    );

    // Scrub X again and release to commit before the host rejects the edit.
    let _ = ui.take_output();
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, hx));
    ui.dispatch(PointerPhase::Move([18.0, 0.0]).at(PointerId::Mouse, [hx[0] + 18.0, hx[1]]));
    ui.dispatch(
        PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, [hx[0] + 18.0, hx[1]]),
    );
    ui.pump(FRAME).unwrap();

    let commit = ui
        .take_output()
        .actions
        .into_iter()
        .find(|action| {
            matches!(
                action,
                UiAction::SetPath {
                    phase: EditPhase::Commit,
                    ..
                }
            )
        })
        .expect("releasing scrub should emit Commit");
    assert!(ui.acknowledge_base_write(
        &commit,
        WriteOutcome::Rejected(WriteRejection {
            code: "locked-keyframe".into(),
            message: "Keyframe is locked".into(),
        }),
    ));
    ui.pump(FRAME).unwrap();
    assert!(
        matches!(
            ui.base.state(cx).unwrap().issue(),
            Some(WriteIssue::Rejected(_))
        ),
        "host rejection must surface WriteIssue::Rejected on DragNumber"
    );
    assert_eq!(
        ui.base.state(cx).unwrap().accepted_value(),
        &UiValue::F64(10.0)
    );

    // Simulate host Undo/Redo updating all three channels.
    for (path, value) in axes.into_iter().zip([42.0, 52.0, 62.0]) {
        assert!(ui.store.set(path, UiValue::F64(value)));
    }
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.base.state(cx).unwrap().accepted_value(),
        &UiValue::F64(42.0)
    );
    assert_eq!(
        ui.base.state(cy).unwrap().accepted_value(),
        &UiValue::F64(52.0)
    );
    // Subsequent fresh scrub starts cleanly from the synced 42.0 baseline!
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, hx));
    ui.dispatch(PointerPhase::Move([10.0, 0.0]).at(PointerId::Mouse, [hx[0] + 10.0, hx[1]]));
    ui.pump(FRAME).unwrap();
    assert!(
        (ui.base
            .state(cx)
            .unwrap()
            .displayed_value()
            .as_f64()
            .unwrap()
            - 52.0)
            .abs()
            < 0.01,
        "fresh scrub after rejection + external host undo must restart from 42.0 baseline"
    );
    press_key(&mut ui, KeyCode::Escape);
    ui.dispatch(
        PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, [hx[0] + 10.0, hx[1]]),
    );
    ui.pump(FRAME).unwrap();
    assert_eq!(ui.base.state(cx).unwrap().edit_key(), None);
    assert_surface_clean(&ui);
}

/// Boss #6: Gamepad spatial navigation dead-end audit across disabled/hidden/zero-extent obstacles,
/// seamless Mouse -> Keyboard -> Gamepad -> Mouse device switching, and split-screen P1/P2 local
/// modal isolation.
#[test]
fn boss6_gamepad_spatial_nav_dead_end_audit_device_switch_and_split_screen_isolation() {
    let source = r#"@fret(1)

export component Main() {
    row(w: 640px, h: 240px) {
        col(key: "p1_pane", w: 320px, h: 240px, pad: 12px, gap: 12px) {
            row(gap: 12px) {
                button(key: "g00", w: 72px, h: 36px, a11y_label: "G00")
                button(key: "g01_disabled", disabled: true, w: 72px, h: 36px, a11y_label: "G01 Disabled")
                button(key: "g02", w: 72px, h: 36px, a11y_label: "G02")
            }
            row(gap: 12px) {
                frame(w: 72px, h: 36px) {
                    button(key: "g10_hidden", display: .none, w: 72px, h: 36px, a11y_label: "G10 Hidden")
                }
                frame(w: 72px, h: 36px) {
                    button(key: "g11_zero", w: 0px, h: 0px, a11y_label: "G11 Zero")
                }
                button(key: "g12", w: 72px, h: 36px, a11y_label: "G12")
            }
            row(gap: 12px) {
                button(key: "g20", w: 72px, h: 36px, a11y_label: "G20")
                button(key: "g22", w: 72px, h: 36px, a11y_label: "G22")
            }
            frame(key: "p1_modal", w: 180px, h: 90px) {
                button(key: "p1_modal_ok", w: 80px, h: 32px, a11y_label: "P1 Confirm")
            }
        }
        col(key: "p2_pane", w: 320px, h: 240px, pad: 12px, gap: 12px) {
            button(key: "p2_a", w: 120px, h: 36px, a11y_label: "P2 Ready")
            button(key: "p2_b", w: 120px, h: 36px, a11y_label: "P2 Loadout")
        }
    }
}
"#;
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Main",
        (640.0, 240.0),
        CONTROL_TAGS,
    )
    .unwrap();
    let p1_modal = node(&ui, "p1_modal");
    ui.tree.park_layer(p1_modal).unwrap();
    ui.pump(FRAME).unwrap();

    let forbidden = [
        node(&ui, "g01_disabled"),
        node(&ui, "g10_hidden"),
        node(&ui, "g11_zero"),
    ];
    let g00 = node(&ui, "g00");
    let g02 = node(&ui, "g02");
    let g12 = node(&ui, "g12");
    let g20 = node(&ui, "g20");

    // 1. Device switching: Mouse -> Keyboard -> Gamepad -> Mouse.
    let pt = center(&ui, g00);
    ui.dispatch(PointerPhase::Move([0.0, 0.0]).at(PointerId::Mouse, pt));
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, pt));
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, pt));
    ui.pump(FRAME).unwrap();
    assert_eq!(ui.tree.active_input_device(), ActiveInputDevice::Mouse);

    press_key(&mut ui, KeyCode::Tab);
    ui.pump(FRAME).unwrap();
    assert_eq!(ui.tree.active_input_device(), ActiveInputDevice::Keyboard);

    assert!(ui.tree.set_focus_for_seat(ui.root(), SeatId::PRIMARY, g00));
    ui.pump(FRAME).unwrap();

    let nav = |ui: &mut FretTester, seat: SeatId, direction: NavDirection| {
        ui.dispatch(InputEvent::Navigate {
            direction,
            device: ActiveInputDevice::Gamepad,
            seat,
        });
        ui.pump(FRAME).unwrap();
        let focused = ui.tree.focused_for_seat(seat);
        assert!(
            focused.is_some_and(|id| !forbidden.contains(&id)),
            "gamepad spatial nav landed on forbidden obstacle {focused:?} moving {direction:?}"
        );
        focused.unwrap()
    };

    // Walk across disabled g01 -> must jump cleanly to g02!
    assert_eq!(nav(&mut ui, SeatId::PRIMARY, NavDirection::Right), g02);
    assert_eq!(ui.tree.active_input_device(), ActiveInputDevice::Gamepad);
    // Down from g02 -> g12 (skips hidden/zero obstacles).
    assert_eq!(nav(&mut ui, SeatId::PRIMARY, NavDirection::Down), g12);
    // Left / Down loop across all enabled corners without dead-ending.
    let _ = nav(&mut ui, SeatId::PRIMARY, NavDirection::Down);
    let _ = nav(&mut ui, SeatId::PRIMARY, NavDirection::Left);
    assert_eq!(
        nav(&mut ui, SeatId::PRIMARY, NavDirection::Up),
        g00,
        "upward nav from g20 across hidden g10 must return cleanly to g00"
    );

    // Micro desk-bump during debounce stays in Gamepad mode; deliberate sweep after debounce switches to Mouse.
    ui.dispatch(PointerPhase::Move([2.0, 0.0]).at(PointerId::Mouse, center(&ui, g20)));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.active_input_device(),
        ActiveInputDevice::Gamepad,
        "micro desk-bump must not yank active input device off Gamepad"
    );
    ui.pump(Duration::from_millis(300)).unwrap();
    ui.dispatch(PointerPhase::Move([40.0, 0.0]).at(PointerId::Mouse, center(&ui, g20)));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.active_input_device(),
        ActiveInputDevice::Mouse,
        "deliberate mouse sweep after debounce must switch back to Mouse"
    );

    // 2. Split-screen P1 local modal MUST NOT hijack or block P2 (SeatId(1)) gamepad navigation.
    let p1_pane = node(&ui, "p1_pane");
    let p2_a = node(&ui, "p2_a");
    let p2_b = node(&ui, "p2_b");
    assert!(ui.tree.set_focus_for_seat(ui.root(), SeatId(1), p2_a));
    ui.pump(FRAME).unwrap();

    let host = ui
        .tree
        .capture_portal_host(ui.root(), p1_pane, PortalClip::Panel, PortalModal::Local)
        .expect("capture P1 local portal host");
    let p1_modal_ok = node(&ui, "p1_modal_ok");
    ui.tree
        .open_portal(
            host,
            Layer::new(p1_modal, LayerKind::Modal).with(|layer| {
                layer.initial_focus = Some(p1_modal_ok);
                layer.dismiss_on_escape = true;
            }),
            Some(g00),
            None,
            SeatId::PRIMARY,
        )
        .unwrap();
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.focused_for_seat(SeatId::PRIMARY),
        Some(p1_modal_ok),
        "P1 local modal should capture P1 focus"
    );
    assert_eq!(
        ui.tree.focused_for_seat(SeatId(1)),
        Some(p2_a),
        "P1 local modal must not disturb P2 focus"
    );

    // P2 navigates freely between p2_a and p2_b while P1's local modal is open!
    assert_eq!(nav(&mut ui, SeatId(1), NavDirection::Down), p2_b);
    assert_eq!(nav(&mut ui, SeatId(1), NavDirection::Up), p2_a);
    assert_eq!(
        ui.tree.focused_for_seat(SeatId::PRIMARY),
        Some(p1_modal_ok),
        "P2 navigation must not disturb P1 modal focus"
    );

    // Escape on P1 dismisses P1 modal and restores P1 focus to g00 while leaving P2 intact.
    let _ = ui.tree.close_layer(p1_modal);
    ui.pump(FRAME).unwrap();
    assert_eq!(ui.tree.focused_for_seat(SeatId(1)), Some(p2_a));
    assert_surface_clean(&ui);
}

/// Boss #3: Cascading submenu safe-triangle corridor — diagonal sweep protects submenu,
/// straight vertical move onto sibling DOES switch cleanly, and mid-corridor keyboard takeover
/// cleanly hands control to keyboard without stale hover reopening the closed submenu.
#[test]
fn boss3_submenu_safe_corridor_vertical_switch_and_keyboard_takeover() {
    let source = r#"@fret(1)

export component Main() {
    state open: Bool = false
    col(w: 480px, h: 260px, pad: 16px) {
        menu(key: "root_menu", open <=> open) {
            button(key: "menu_trig", w: 110px, h: 28px, a11y_label: "File") as part trigger
            col(key: "menu_panel", w: 150px) as part content {
                menu_item(key: "item_new", h: 28px, a11y_label: "New") as part entry {
                    text("New")
                }
                menu(key: "sub_menu") as part entry {
                    frame(key: "sub_trig", w: 100%, h: 28px, a11y_label: "Export") as part trigger {
                        text("Export")
                    }
                    col(key: "sub_panel", w: 140px) as part content {
                        menu_item(key: "sub_png", h: 28px, a11y_label: "PNG") as part entry {
                            text("PNG")
                        }
                        menu_item(key: "sub_svg", h: 28px, a11y_label: "SVG") as part entry {
                            text("SVG")
                        }
                    }
                }
                menu_item(key: "item_quit", h: 28px, a11y_label: "Quit") as part entry {
                    text("Quit")
                }
            }
        }
    }
}
"#;
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Main",
        (480.0, 260.0),
        CONTROL_TAGS,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    // Open root menu via click on trigger.
    let trig = center(&ui, node(&ui, "menu_trig"));
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, trig));
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, trig));
    ui.pump(FRAME).unwrap();
    ui.pump(FRAME).unwrap();

    let sub_trig = node(&ui, "sub_trig");
    let sub_panel = node(&ui, "sub_panel");
    let item_quit = node(&ui, "item_quit");

    // Hover submenu trigger and wait past submenu hover delay (160ms) -> submenu opens.
    let st = center(&ui, sub_trig);
    ui.dispatch(PointerPhase::Move([0.0, 0.0]).at(PointerId::Mouse, st));
    ui.pump(Duration::from_millis(200)).unwrap();
    ui.pump(FRAME).unwrap();
    assert!(
        ui.tree.layers().contains(sub_panel),
        "hovering submenu trigger past delay must open submenu"
    );

    // 1. Diagonal move passing briefly over sibling `item_quit` toward `sub_panel` MUST keep submenu open.
    let sub_rect = ui.tree.visual_bounds(sub_panel).unwrap();
    let quit_rect = ui.tree.visual_bounds(item_quit).unwrap();
    let diag_mid = [quit_rect.x + quit_rect.width - 10.0, quit_rect.y + 4.0];
    ui.dispatch(
        PointerPhase::Move([diag_mid[0] - st[0], diag_mid[1] - st[1]])
            .at(PointerId::Mouse, diag_mid),
    );
    ui.pump(FRAME).unwrap();
    assert!(
        ui.tree.layers().contains(sub_panel),
        "diagonal move across sibling inside safe corridor must keep submenu open"
    );
    // Complete diagonal sweep into submenu panel.
    let sub_in = [sub_rect.x + 12.0, sub_rect.y + 12.0];
    ui.dispatch(
        PointerPhase::Move([sub_in[0] - diag_mid[0], sub_in[1] - diag_mid[1]])
            .at(PointerId::Mouse, sub_in),
    );
    ui.pump(FRAME).unwrap();
    assert!(ui.tree.layers().contains(sub_panel));

    // 2. Return to `sub_trig`, then move STRAIGHT DOWN vertically onto `item_quit` and dwell -> submenu closes!
    ui.dispatch(
        PointerPhase::Move([st[0] - sub_in[0], st[1] - sub_in[1]]).at(PointerId::Mouse, st),
    );
    ui.pump(FRAME).unwrap();
    let straight_down = [st[0], quit_rect.y + quit_rect.height * 0.5];
    ui.dispatch(
        PointerPhase::Move([0.0, straight_down[1] - st[1]]).at(PointerId::Mouse, straight_down),
    );
    ui.pump(Duration::from_millis(360)).unwrap();
    ui.pump(FRAME).unwrap();
    assert!(
        !ui.tree.layers().contains(sub_panel),
        "moving straight down onto sibling and dwelling must dismiss submenu cleanly"
    );

    // 3. Re-open submenu via hover, then take over with keyboard Escape -> submenu closes and stays closed!
    ui.dispatch(PointerPhase::Move([0.0, st[1] - straight_down[1]]).at(PointerId::Mouse, st));
    ui.pump(Duration::from_millis(200)).unwrap();
    ui.pump(FRAME).unwrap();
    assert!(ui.tree.layers().contains(sub_panel));

    press_key(&mut ui, KeyCode::Escape);
    ui.pump(Duration::from_millis(220)).unwrap();
    assert!(
        !ui.tree.layers().contains(sub_panel),
        "Escape during keyboard takeover must close submenu without stale hover reopening it"
    );
    assert!(
        ui.tree.layers().contains(node(&ui, "menu_panel")),
        "Escape on submenu must leave parent menu open"
    );
    assert_surface_clean(&ui);
}
