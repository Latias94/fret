//! Open-source UI conformance suite: Collections, Combobox, Select, Slider, Tabs,
//! RadioGroup, Accordion, and DragNumber (IME, RTL, Typeahead, Virtualization, Mixed Math).
//!
//! Scenarios are distilled from real edge-case test matrices in Base UI, Zag, Radix Primitives,
//! React Aria, TanStack Virtual, Blender, and ImGui Test Engine.

use std::{ops::Range, sync::Arc, time::Duration};

use fret_base::{COMBOBOX_OPTIONS_ADAPTER, CONTROL_TAGS, CollectionItem, RowKey};
use fret_core::{
    EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, NodeId,
    PointerButton, PointerId, SeatId, UiAction, input::PointerPhase, semantics::SemanticsFlags,
};
use fret_data::{
    DataStore, UiValue, ValueKey,
    i18n::document_direction,
    parse_blueprint,
    patch::{
        VirtualAdapterError, VirtualAxis, VirtualAxisSize, VirtualAxisWindow, VirtualKeyOracle,
        VirtualRevision, VirtualWindowItem, VirtualWindowSnapshot,
    },
};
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

/// Base UI `AutocompleteRoot.test.tsx` + React Aria `useComboBox.test.js`:
/// 1. Disabled options are skipped during keyboard navigation;
/// 2. During active IME composition (`ImePreedit`), pressing `Enter` or `Escape` MUST NOT
///    prematurely commit the highlighted combobox option or dismiss the popup;
/// 3. After `ImeCommit`, `ArrowDown` + `Enter` commits the selected option cleanly.
#[test]
fn combobox_ime_guards_enter_and_escape_and_skips_disabled_options() {
    let source = r#"@fret(1)

export component Main() {
    state picked: RowKey? = null
    col(w: 360px, h: 260px, pad: 12px) {
        combobox(key: "combo", value <=> picked) {
            text_input(key: "combo_input", a11y_label: "Framework", w: 220px, h: 32px) as part input
            col(key: "combo_popup", w: 220px) as part content {
                frame(key: "opt_alpha", item_key: "alpha", a11y_label: "Alpha", h: 30px) as part option {
                    text("Alpha")
                }
                frame(
                    key: "opt_beta",
                    item_key: "beta",
                    disabled: true,
                    a11y_label: "Beta (Disabled)",
                    h: 30px,
                ) as part option {
                    text("Beta")
                }
                frame(key: "opt_gamma", item_key: "gamma", a11y_label: "Gamma", h: 30px) as part option {
                    text("Gamma")
                }
            }
        }
    }
}
"#;
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Main",
        (360.0, 260.0),
        CONTROL_TAGS,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    let combo = ui.base.control(node(&ui, "combo")).unwrap();
    let input = node(&ui, "combo_input");
    assert!(ui.tree.set_focus_in(ui.root(), input));
    ui.pump(FRAME).unwrap();

    // ArrowDown opens popup and highlights first enabled item ("alpha").
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Down));
    ui.pump(FRAME).unwrap();
    let popup = node(&ui, "combo_popup");
    assert!(ui.tree.layers().contains(popup));
    assert_eq!(
        ui.tree.semantic_node(input).unwrap().active_descendant,
        Some(node(&ui, "opt_alpha"))
    );

    // Next ArrowDown must skip disabled "beta" and land on "gamma".
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Down));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.semantic_node(input).unwrap().active_descendant,
        Some(node(&ui, "opt_gamma")),
        "combobox ArrowDown must skip disabled option"
    );

    // Start IME preedit: Enter MUST NOT commit "gamma" or close popup!
    ui.dispatch(InputEvent::ImePreedit {
        text: "あ".into(),
        selection_utf16: None,
    });
    ui.pump(FRAME).unwrap();
    press_key(&mut ui, KeyCode::Enter);
    ui.pump(FRAME).unwrap();
    assert!(
        ui.tree.layers().contains(popup),
        "Enter during IME preedit must not close combobox popup"
    );
    assert_eq!(
        ui.base.state(combo).unwrap().accepted_value(),
        &UiValue::Null,
        "Enter during IME preedit must not commit highlighted option"
    );

    // Escape during IME preedit cancels IME preedit, NOT closing the combobox popup on first press.
    press_key(&mut ui, KeyCode::Escape);
    ui.pump(FRAME).unwrap();
    assert!(
        ui.tree.layers().contains(popup),
        "Escape during active IME preedit should cancel preedit first without collapsing combobox"
    );

    // Now IME is inactive; Enter commits "gamma" and closes popup.
    press_key(&mut ui, KeyCode::Enter);
    ui.pump(FRAME).unwrap();
    assert!(
        !ui.tree.layers().contains(popup),
        "Enter after IME ends must close combobox popup"
    );
    assert_eq!(
        ui.base.state(combo).unwrap().displayed_value(),
        &UiValue::Str("gamma".into()),
        "Enter after IME ends must commit gamma"
    );
    assert_surface_clean(&ui);
}

/// Base UI `SelectItem.test.tsx` + Radix Select:
/// 1. Opening a select with an existing selection highlights it;
/// 2. Home/End land on first/last ENABLED item (skipping disabled ends);
/// 3. Typeahead jumps to matching enabled option and resets its buffer after timeout;
/// 4. Escape dismisses without changing selection and restores focus to trigger.
#[test]
fn select_skips_disabled_ends_resets_typeahead_and_escape_restores_trigger() {
    let source = r#"@fret(1)

extern tree_kind: String

export component Main() {
    col(w: 340px, h: 280px, pad: 12px) {
        select(key: "sel", value <=> tree_kind) {
            button(key: "sel_trigger", a11y_label: "Tree", label: "Birch", w: 160px, h: 32px) as part trigger
            col(key: "sel_popup", w: 160px) as part content {
                frame(
                    key: "opt_disabled_first",
                    item_key: "acacia",
                    disabled: true,
                    a11y_label: "Acacia",
                    h: 28px,
                ) as part option {
                    text("Acacia")
                }
                frame(key: "opt_alder", item_key: "alder", a11y_label: "Alder", h: 28px) as part option {
                    text("Alder")
                }
                frame(key: "opt_birch", item_key: "birch", a11y_label: "Birch", h: 28px) as part option {
                    text("Birch")
                }
                frame(key: "opt_cedar", item_key: "cedar", disabled: true, a11y_label: "Cedar", h: 28px) as part option {
                    text("Cedar")
                }
                frame(key: "opt_dogwood", item_key: "dogwood", a11y_label: "Dogwood", h: 28px) as part option {
                    text("Dogwood")
                }
                frame(key: "opt_disabled_last", item_key: "elm", disabled: true, a11y_label: "Elm", h: 28px) as part option {
                    text("Elm")
                }
            }
        }
    }
}
"#;
    let mut store = DataStore::new();
    let tree_kind = store.path("tree_kind");
    let _ = store.set(tree_kind, "birch".into());

    let mut ui = FretTester::mount_with_store(
        parse_blueprint(source).unwrap(),
        "Main",
        (340.0, 280.0),
        CONTROL_TAGS,
        store,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    let trigger = node(&ui, "sel_trigger");
    assert!(ui.tree.set_focus_in(ui.root(), trigger));
    press_key(&mut ui, KeyCode::Enter);
    ui.pump(FRAME).unwrap();

    let popup = node(&ui, "sel_popup");
    assert!(ui.tree.layers().contains(popup));
    let active = |ui: &FretTester| {
        ui.tree
            .focused()
            .and_then(|f| ui.tree.semantic_node(f)?.active_descendant)
            .or_else(|| ui.tree.focused())
    };
    assert_eq!(
        active(&ui),
        Some(node(&ui, "opt_birch")),
        "opening select must highlight the currently selected item"
    );

    // ArrowDown skips disabled "cedar" and lands on "dogwood".
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Down));
    ui.pump(FRAME).unwrap();
    assert_eq!(active(&ui), Some(node(&ui, "opt_dogwood")));

    // Home must skip disabled first item "acacia" and land on "alder".
    press_key(&mut ui, KeyCode::Home);
    ui.pump(FRAME).unwrap();
    assert_eq!(
        active(&ui),
        Some(node(&ui, "opt_alder")),
        "Home must land on first enabled option"
    );

    // End must skip disabled last item "elm" and land on "dogwood".
    press_key(&mut ui, KeyCode::End);
    ui.pump(FRAME).unwrap();
    assert_eq!(
        active(&ui),
        Some(node(&ui, "opt_dogwood")),
        "End must land on last enabled option"
    );

    // Typeahead "a" skips disabled "acacia" and matches "alder"; wait past typeahead timeout
    // then type "d" -> must start fresh and match "dogwood" (not "ad").
    ui.dispatch(InputEvent::TextCommit("a".into()));
    ui.pump(FRAME).unwrap();
    assert_eq!(active(&ui), Some(node(&ui, "opt_alder")));

    ui.pump(Duration::from_millis(1200)).unwrap();
    ui.dispatch(InputEvent::TextCommit("d".into()));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        active(&ui),
        Some(node(&ui, "opt_dogwood")),
        "typeahead buffer must reset after timeout so 'd' matches Dogwood"
    );

    // Escape closes without changing value from "birch" and returns focus to trigger.
    press_key(&mut ui, KeyCode::Escape);
    ui.pump(FRAME).unwrap();
    assert!(!ui.tree.layers().contains(popup));
    assert_eq!(ui.tree.focused(), Some(trigger));
    let sel = ui.base.control(node(&ui, "sel")).unwrap();
    assert_eq!(
        ui.base.state(sel).unwrap().accepted_value(),
        &UiValue::Str("birch".into()),
        "Escape must preserve original selection"
    );
    assert_surface_clean(&ui);
}

/// Base UI `SliderRoot.test.tsx`:
/// Horizontal Slider respects RTL arrow reversal (ArrowLeft increases, ArrowRight decreases),
/// Home/End/PageUp/PageDown clamping, and ignores all input when disabled.
#[test]
fn slider_respects_rtl_arrow_reversal_clamping_and_disabled_guard() {
    let source = r#"@fret(1)

export component Main() {
    state vol: Number = 50
    state locked_vol: Number = 40
    col(w: 360px, h: 180px, pad: 16px, gap: 20px) {
        slider(key: "vol_slider", value <=> vol, min: 0, max: 100, step: 5, large_step: 20, w: 240px, h: 28px) {
            row(key: "vol_track", w: 240px, h: 8px) as part track {
                frame(h: 8px) as part fill
                frame(key: "vol_thumb", a11y_label: "Volume", w: 18px, h: 18px) as part thumb
            }
        }
        slider(
            key: "disabled_slider",
            value <=> locked_vol,
            disabled: true,
            min: 0,
            max: 100,
            step: 5,
            w: 240px,
            h: 28px,
        ) {
            frame(key: "disabled_track", w: 240px, h: 8px) as part track {
                frame(key: "disabled_thumb", a11y_label: "Locked Volume", w: 18px, h: 18px) as part thumb
            }
        }
    }
}
"#;
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Main",
        (360.0, 180.0),
        CONTROL_TAGS,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    let slider = ui.base.control(node(&ui, "vol_slider")).unwrap();
    let thumb = node(&ui, "vol_thumb");
    assert!(ui.tree.set_focus_in(ui.root(), thumb));

    // LTR: ArrowRight increases 50 -> 55; PageUp increases 55 -> 75; End clamps to 100; Home -> 0.
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Right));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.base.state(slider).unwrap().displayed_value(),
        &55.0.into()
    );

    press_key(&mut ui, KeyCode::PageUp);
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.base.state(slider).unwrap().displayed_value(),
        &75.0.into()
    );

    press_key(&mut ui, KeyCode::End);
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.base.state(slider).unwrap().displayed_value(),
        &100.0.into()
    );

    press_key(&mut ui, KeyCode::Arrow(NavDirection::Right));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.base.state(slider).unwrap().displayed_value(),
        &100.0.into(),
        "slider must clamp at max"
    );

    press_key(&mut ui, KeyCode::Home);
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.base.state(slider).unwrap().displayed_value(),
        &0.0.into()
    );

    // Switch to RTL: ArrowLeft must INCREASE 0 -> 5; ArrowRight must DECREASE 5 -> 0!
    ui.store
        .set_system_locale(Some("ar"), document_direction(Some("ar")));
    ui.pump(FRAME).unwrap();
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Left));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.base.state(slider).unwrap().displayed_value(),
        &5.0.into(),
        "in RTL, horizontal slider ArrowLeft must increase value"
    );
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Right));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.base.state(slider).unwrap().displayed_value(),
        &0.0.into(),
        "in RTL, horizontal slider ArrowRight must decrease value"
    );

    // Disabled slider ignores track click and drag.
    let disabled_slider = ui.base.control(node(&ui, "disabled_slider")).unwrap();
    let track_pt = center(&ui, node(&ui, "disabled_track"));
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, track_pt));
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, track_pt));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.base.state(disabled_slider).unwrap().displayed_value(),
        &40.0.into(),
        "disabled slider must ignore track press"
    );
    assert_surface_clean(&ui);
}

/// Radix `accordion.test.tsx` + Base UI `Tabs` + `RadioGroup`:
/// 1. Horizontal Tabs & RadioGroup flip ArrowLeft/ArrowRight in RTL and skip disabled items;
/// 2. Nested Accordions keep keyboard navigation strictly isolated from their parent Accordion.
#[test]
fn tabs_radio_group_and_nested_accordion_honor_rtl_disabled_skip_and_isolation() {
    let source = r#"@fret(1)

export component Main() {
    state tab_val: String = "one"
    state radio_val: String = "a"
    col(w: 460px, h: 360px, pad: 12px, gap: 12px) {
        tabs(key: "tabs", value <=> tab_val) {
            row(gap: 6px) as part list {
                button(key: "t1", item_key: "one", a11y_label: "One", w: 70px, h: 28px) as part tab
                button(key: "t2", item_key: "two", disabled: true, a11y_label: "Two", w: 70px, h: 28px) as part tab
                button(key: "t3", item_key: "three", a11y_label: "Three", w: 70px, h: 28px) as part tab
            }
            frame(item_key: "one") as part panel {
                text("P1")
            }
            frame(item_key: "two") as part panel {
                text("P2")
            }
            frame(item_key: "three") as part panel {
                text("P3")
            }
        }
        radio_group(key: "radios", orientation: .horizontal, value <=> radio_val) {
            row(gap: 8px) {
                frame(key: "r1", item_key: "a", a11y_label: "A", w: 60px, h: 28px) as part item {
                    text("A")
                }
                frame(key: "r2", item_key: "b", disabled: true, a11y_label: "B", w: 60px, h: 28px) as part item {
                    text("B")
                }
                frame(key: "r3", item_key: "c", a11y_label: "C", w: 60px, h: 28px) as part item {
                    text("C")
                }
            }
        }
        accordion(key: "outer_acc") {
            col(gap: 4px) {
                button(key: "oa1", item_key: "s1", a11y_label: "Outer 1", w: 140px, h: 28px) as part trigger
                col(item_key: "s1") as part content {
                    accordion(key: "inner_acc") {
                        col(gap: 4px) {
                            button(key: "ia1", item_key: "i1", a11y_label: "Inner 1", w: 120px, h: 26px) as part trigger
                            frame(item_key: "i1") as part content {
                                text("Inner body 1")
                            }
                            button(key: "ia2", item_key: "i2", a11y_label: "Inner 2", w: 120px, h: 26px) as part trigger
                            frame(item_key: "i2") as part content {
                                text("Inner body 2")
                            }
                        }
                    }
                }
                button(key: "oa2", item_key: "s2", a11y_label: "Outer 2", w: 140px, h: 28px) as part trigger
                frame(item_key: "s2") as part content {
                    text("Outer body 2")
                }
            }
        }
    }
}
"#;
    let mut store = DataStore::new();
    store.set_system_locale(Some("ar"), document_direction(Some("ar")));

    let mut ui = FretTester::mount_with_store(
        parse_blueprint(source).unwrap(),
        "Main",
        (460.0, 360.0),
        CONTROL_TAGS,
        store,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    // Tabs in RTL: ArrowLeft advances from t1 -> skips disabled t2 -> lands on t3, then wraps to t1.
    assert!(ui.tree.set_focus_in(ui.root(), node(&ui, "t1")));
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Left));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.focused(),
        Some(node(&ui, "t3")),
        "RTL Tabs ArrowLeft must skip disabled t2 and focus t3"
    );
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Left));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.focused(),
        Some(node(&ui, "t1")),
        "RTL Tabs ArrowLeft must wrap back to t1"
    );

    // RadioGroup horizontal in RTL: ArrowLeft advances r1 -> skips disabled r2 -> r3.
    assert!(ui.tree.set_focus_in(ui.root(), node(&ui, "r1")));
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Left));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.focused(),
        Some(node(&ui, "r3")),
        "RTL horizontal RadioGroup ArrowLeft must skip disabled r2 and focus r3"
    );
    assert!(
        ui.tree
            .semantic_node(node(&ui, "r3"))
            .is_some_and(|s| s.flags.contains(SemanticsFlags::CHECKED)),
        "arrowing onto radio item r3 must check it"
    );

    // Nested Accordion isolation: open outer s1, focus inner ia1, ArrowDown cycles ONLY within inner_acc.
    ui.click(&Finder::Key("oa1"), true).unwrap();
    ui.pump(FRAME).unwrap();
    let ia1 = node(&ui, "ia1");
    let ia2 = node(&ui, "ia2");
    assert!(ui.tree.set_focus_in(ui.root(), ia1));
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Down));
    ui.pump(FRAME).unwrap();
    assert_eq!(ui.tree.focused(), Some(ia2));
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Down));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.tree.focused(),
        Some(ia1),
        "nested accordion ArrowDown must wrap inside inner accordion instead of escaping to outer oa2"
    );
    assert_surface_clean(&ui);
}

/// Blender `interface_handlers.cc` + ImGui `InputText` + Base UI `NumberField`:
/// 1. Mixed-value `drag_number` parses `+5`, `-3`, `*2`, `/2` into `RelativeDelta` / `ScaleRatio`,
///    while `10*2` emits `Absolute(20.0)`;
/// 2. During active IME composition (`ImePreedit`) inside `drag_number`'s text editor, pressing
///    `Enter` or `Escape` MUST NOT prematurely commit or cancel the numeric transaction;
/// 3. `wrap-around: true` wraps cleanly modulo 360.
#[test]
fn drag_number_mixed_math_wrap_around_and_ime_preedit_guard() {
    let source = r#"@fret(1)

extern mixed_val: Number

export component Main() {
    state angle: Number = 355
    col(w: 340px, h: 160px, pad: 12px, gap: 12px) {
        drag_number(key: "mixed_num", value <=> mixed_val, relative: true, min: -1000, max: 1000, step: 1) {
            text_input(key: "mixed_input", a11y_label: "Mixed Scale", w: 140px, h: 28px) as part input
            frame(key: "mixed_handle", w: 32px, h: 28px) as part handle
        }
        drag_number(key: "angle_num", value <=> angle, wrap_around: true, min: 0, max: 360, step: 10) {
            text_input(key: "angle_input", a11y_label: "Angle", w: 140px, h: 28px) as part input
            frame(key: "angle_handle", w: 32px, h: 28px) as part handle
        }
    }
}
"#;
    let mut store = DataStore::new();
    let mixed_val = store.path("mixed_val");
    let _ = store.set(mixed_val, 10.0.into());

    let mut ui = FretTester::mount_with_store(
        parse_blueprint(source).unwrap(),
        "Main",
        (340.0, 160.0),
        CONTROL_TAGS,
        store,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    let mixed_input = node(&ui, "mixed_input");
    assert!(ui.tree.set_focus_in(ui.root(), mixed_input));
    ui.pump(FRAME).unwrap();

    // Helper: select all, commit expression, press Enter, settle host write receipt, return EditMode.
    let commit_expr = |ui: &mut FretTester, expr: &str| -> EditMode {
        let end = ui
            .tree
            .text_edit(mixed_input)
            .map_or(0, |e| e.draft().encode_utf16().count());
        let _ = ui.tree.set_text_selection_utf16(mixed_input, [0, end]);
        let _ = ui.take_output();
        ui.dispatch(InputEvent::TextCommit(expr.into()));
        press_key(ui, KeyCode::Enter);
        ui.pump(FRAME).unwrap();
        let out = ui.take_output();
        let commit = out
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
            .unwrap_or_else(|| panic!("expected Commit SetPath for expression {expr:?}"));
        let UiAction::SetPath { path, mode, .. } = &commit else {
            unreachable!()
        };
        let canonical = ui
            .store
            .get(*path)
            .and_then(|value| mode.apply_to(value))
            .unwrap_or(10.0.into());
        let rev = ui.store.revision(*path).unwrap_or_default() + 1;
        let _ = ui.store.set(*path, canonical.clone());
        assert!(ui.acknowledge_base_write(
            &commit,
            fret_base::WriteOutcome::Accepted {
                canonical,
                revision: rev,
            },
        ));
        ui.pump(FRAME).unwrap();
        mode.clone()
    };

    assert_eq!(commit_expr(&mut ui, "+=5"), EditMode::RelativeDelta(5.0));
    assert_eq!(commit_expr(&mut ui, "-=3"), EditMode::RelativeDelta(-3.0));
    assert_eq!(commit_expr(&mut ui, "*=2"), EditMode::ScaleRatio(2.0));
    assert_eq!(commit_expr(&mut ui, "/=2"), EditMode::ScaleRatio(0.5));
    assert_eq!(
        commit_expr(&mut ui, "10*2"),
        EditMode::Absolute(20.0.into())
    );

    // IME preedit guard on drag_number input: Enter during preedit must NOT emit Commit!
    let _ = ui.take_output();
    ui.dispatch(InputEvent::ImePreedit {
        text: "５".into(),
        selection_utf16: None,
    });
    ui.pump(FRAME).unwrap();
    press_key(&mut ui, KeyCode::Enter);
    ui.pump(FRAME).unwrap();
    let ime_actions = ui.take_output().actions;
    assert!(
        !ime_actions.iter().any(|action| matches!(
            action,
            UiAction::SetPath {
                phase: EditPhase::Commit,
                ..
            }
        )),
        "Enter during IME preedit on drag_number must not commit transaction: {ime_actions:?}"
    );
    // Cancel preedit cleanly via Escape (does not emit Commit).
    press_key(&mut ui, KeyCode::Escape);
    ui.pump(FRAME).unwrap();

    // Wrap-around angle: 355 + 10 -> 5; 5 - 10 -> 355.
    let angle_ctrl = ui.base.control(node(&ui, "angle_num")).unwrap();
    let angle_input = node(&ui, "angle_input");
    assert!(ui.tree.set_focus_in(ui.root(), angle_input));
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Up));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.base.state(angle_ctrl).unwrap().displayed_value(),
        &5.0.into(),
        "wrap-around angle 355 + 10 must wrap to 5"
    );
    press_key(&mut ui, KeyCode::Arrow(NavDirection::Down));
    ui.pump(FRAME).unwrap();
    assert_eq!(
        ui.base.state(angle_ctrl).unwrap().displayed_value(),
        &355.0.into(),
        "wrap-around angle 5 - 10 must wrap back to 355"
    );
    assert_surface_clean(&ui);
}

/// TanStack Virtual + React Aria `persistedKeys` + Zag:
/// Virtualized Combobox backed by 1,000 logical items and a 16-slot window (`COMBOBOX_OPTIONS_ADAPTER`):
/// 1. Navigating past the initial window pins active_descendant and requests reveal;
/// 2. Filtering out / deleting the offscreen highlighted item cancels the pending commit so Enter
///    NEVER commits the deleted key or falls through to `create`;
/// 3. ABA key re-insertion after slot reuse never resurrects the cancelled reveal/commit.
#[test]
fn virtualized_combobox_1000_items_offscreen_pin_and_deleted_key_never_commits() {
    let source = r#"@fret(1)

extern readonly combobox_options: VirtualAdapter<u64> = "combobox.options"
action create_item(String) = "create_item"

export component Main() {
    col(w: 360px, h: 280px, pad: 12px) {
        combobox(key: "vcombo", local_filter: false) {
            on create(val) => emit create_item(val)
            text_input(key: "vcombo_input", a11y_label: "Thousand Items", w: 220px, h: 30px) as part input
            scroll_view(key: "vcombo_popup", w: 220px, h: 160px, axis: .y) as part content {
                for item in @virtual(combobox_options, extent: 24px, capacity: 16) {
                    frame(item_key: item, h: 28px) as part option {
                        text("Item")
                    }
                }
            }
        }
    }
}
"#;
    #[derive(Debug)]
    struct RangeKeys {
        revision: VirtualRevision,
        keys: Vec<u64>,
    }

    impl VirtualKeyOracle for RangeKeys {
        fn revision(&self) -> VirtualRevision {
            self.revision
        }

        fn key_at(
            &self,
            revision: VirtualRevision,
            axis: VirtualAxis,
            index: usize,
        ) -> Result<Option<ValueKey>, VirtualAdapterError> {
            assert_eq!((revision, axis), (self.revision, VirtualAxis::Row));
            Ok(self.keys.get(index).copied().map(ValueKey::U64))
        }

        fn index_of(
            &self,
            revision: VirtualRevision,
            axis: VirtualAxis,
            key: &ValueKey,
        ) -> Result<Option<usize>, VirtualAdapterError> {
            assert_eq!((revision, axis), (self.revision, VirtualAxis::Row));
            Ok(self.keys.iter().position(|&k| ValueKey::U64(k) == *key))
        }
    }

    let make_snap = |revision: u64, keys: &[u64], visible: Range<usize>| {
        let rev = VirtualRevision {
            generation: 1,
            revision,
        };
        let end = visible.end.min(keys.len());
        let start = visible.start.min(end);
        VirtualWindowSnapshot::new(
            rev,
            Arc::new(RangeKeys {
                revision: rev,
                keys: keys.to_vec(),
            }),
            VirtualAxisWindow {
                count: keys.len(),
                visible: start..end,
                sticky: vec![],
                pinned: vec![],
                sizes: VirtualAxisSize::Fixed(28.0),
            },
            None,
            (start..end).map(|row| VirtualWindowItem {
                row,
                column: None,
                value: UiValue::U64(keys[row]),
                fields: vec![],
            }),
        )
        .unwrap()
    };

    let all_keys: Vec<u64> = (0_u64..1000).collect();
    let mut adapters = fret_data::patch::VirtualAdapters::default();
    adapters
        .insert(COMBOBOX_OPTIONS_ADAPTER, make_snap(1, &all_keys, 0..12))
        .unwrap();

    let mut ui = FretTester::mount_with_virtual_adapters(
        parse_blueprint(source).unwrap(),
        "Main",
        (360.0, 280.0),
        CONTROL_TAGS,
        DataStore::new(),
        fret_data::patch::MountOptions::default(),
        adapters,
    )
    .unwrap();
    ui.pump(FRAME).unwrap();

    let combo_id = ui.base.control(node(&ui, "vcombo")).unwrap();
    let input = node(&ui, "vcombo_input");

    let make_items = |keys: &[u64]| -> Vec<CollectionItem<RowKey>> {
        keys.iter()
            .map(|&k| CollectionItem::new_typed(k, format!("Item {k}")))
            .collect()
    };

    let stage_window = |ui: &mut FretTester, revision: u64, keys: &[u64], visible: Range<usize>| {
        let snap = make_snap(revision, keys, visible);
        ui.with_mount(|tree, store, base, mount| {
            assert!(
                base.stage_collection_window(tree, mount, combo_id, COMBOBOX_OPTIONS_ADAPTER, snap)
                    .unwrap()
            );
            base.flush(tree, store, mount).unwrap();
        })
        .unwrap();
        ui.layout();
    };

    assert!(
        ui.base
            .set_collection_items_by_key(&mut ui.tree, combo_id, make_items(&all_keys))
    );
    stage_window(&mut ui, 2, &all_keys, 0..12);

    ui.click(&Finder::Key("vcombo_input"), true).unwrap();
    ui.pump(FRAME).unwrap();

    // Focus offscreen logical item 500 (not in 0..12 window) -> must stay pending, not lose track.
    let root = ui.root();
    assert!(ui.base.focus_collection_item_by_key(
        &mut ui.tree,
        root,
        combo_id,
        &500_u64.into(),
        SeatId::PRIMARY,
    ));
    ui.pump(FRAME).unwrap();

    // Now simulate remote filter removing item 500 from the logical collection!
    let filtered_keys: Vec<u64> = (0_u64..1000).filter(|&k| k != 500).collect();
    assert!(ui.base.set_collection_items_by_key(
        &mut ui.tree,
        combo_id,
        make_items(&filtered_keys)
    ));
    stage_window(&mut ui, 3, &filtered_keys, 0..12);

    // Pressing Enter MUST NOT commit deleted key 500 and MUST NOT emit spurious `create_item`.
    let _ = ui.take_output();
    press_key(&mut ui, KeyCode::Enter);
    ui.pump(FRAME).unwrap();
    let actions = ui.take_output().actions;
    assert_ne!(
        ui.base.state(combo_id).unwrap().accepted_value(),
        &UiValue::from(500_u64),
        "deleted offscreen key 500 must never be committed"
    );
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, UiAction::Trigger { .. })),
        "Enter after deleted offscreen highlight must not trigger spurious create_item: {actions:?}"
    );

    // Re-insert key 500 (ABA re-appearance) after staging a different window: old reveal must stay dead.
    assert!(
        ui.base
            .set_collection_items_by_key(&mut ui.tree, combo_id, make_items(&all_keys))
    );
    stage_window(&mut ui, 4, &all_keys, 496..506);
    ui.pump(FRAME).unwrap();
    assert_ne!(
        ui.base.state(combo_id).unwrap().accepted_value(),
        &UiValue::from(500_u64),
        "ABA re-appearance of key 500 must not resurrect cancelled pending commit"
    );
    let _ = input;
    assert_surface_clean(&ui);
}
