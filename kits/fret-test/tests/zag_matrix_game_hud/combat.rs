//! Activation gates and host-sampled combat state in the official skins.

use super::{
    AccessKitFrame, ActionResult, FretTester, InputEvent, NodeId, P1, P2, PointerId, UiValue,
    assert_parked, center, click, confirm, focus, labelled, labelled_role, mount, present, set,
    silent, store, take_trigger,
};
use fret_a11y::accesskit::{Action, AriaCurrent, Live, Role};
use fret_core::{CursorIcon, layout::Direction, semantics::SemanticsRole};
use fret_render::BorderStyle;

const SIZE: (f32, f32) = (680.0, 380.0);
const BARS: &str = r#"@fret(1)

import { Hotbar } from "@fret_ui/hud_recipes/hotbar.fret"

import { CrossHotbar, CrossTrigger } from "@fret_ui/hud_recipes/cross_hotbar.fret"

extern cooldown: Number

extern oom: Bool

extern locked: Bool

extern right_active: Bool

extern queue_allowed: Bool

action used(RowKey)

action left_used(RowKey)

action right_used(RowKey)

export component Scene() {
    col(w: 100%, h: 100%, gap: 12px, pad: 12px, align_x: .start) {
        Hotbar(
            current: 7u64,
            allow_cooldown_queue: queue_allowed,
            slots: [
            { id: 7u64, label: "Dash", cooldown: cooldown, insufficient_resource: oom, disabled: locked },
            { id: 8u64, label: "Guard" },
        ],
        ) {
            on activate(id) => emit used(id)
        }
        CrossHotbar(
            active: right_active ? CrossTrigger::Right : CrossTrigger::Left,
            allow_cooldown_queue: queue_allowed,
            left: { west: { id: 7u64, label: "Ward", cooldown: cooldown, insufficient_resource: oom, disabled: locked } },
            right: { east: { id: 8u64, label: "Roll" } },
        ) {
            on activate(trigger, ability) => {
                if (trigger == CrossTrigger::Right) { emit right_used(ability) }
                else { emit left_used(ability) }
            }
        }
    }
}
"#;

fn bars(direction: Direction) -> FretTester {
    let mut data = store([
        ("cooldown", 0.75.into()),
        ("oom", false.into()),
        ("locked", false.into()),
        ("right_active", false.into()),
        ("queue_allowed", false.into()),
    ]);
    if direction == Direction::Rtl {
        data.set_system_locale(Some("ar"), direction);
    }
    mount(BARS, data, SIZE, Default::default())
}

fn assert_blocked(ui: &mut FretTester, hot: NodeId, cross: NodeId, reason: &str) {
    let a11y = AccessKitFrame::new(ui);
    for (button, expected_label) in [
        (hot, format!("Dash, {reason}")),
        (cross, format!("X, LT, Ward, {reason}")),
    ] {
        let published = a11y.node(button);
        assert_eq!(published.label(), Some(expected_label.as_str()));
        assert!(published.is_disabled());
        assert!(!published.supports_action(Action::Click));
        assert_eq!(
            a11y.request(ui, button, Action::Click),
            ActionResult::Ignored
        );
        let point = center(ui, button);
        ui.dispatch(InputEvent::PointerMove {
            id: PointerId::Mouse,
            point,
            delta: [0.0; 2],
        });
        assert_eq!(ui.tree.cursor_icon(PointerId::Mouse), CursorIcon::Default);
        click(ui, button);
        silent(ui);
    }
}

fn painted_text_count(ui: &FretTester, needle: &str) -> usize {
    ui.mounted()
        .unwrap()
        .live_nodes()
        .filter(|&id| {
            ui.tree.is_painted(id)
                && matches!(ui.tree.text_content(id), Some(fret_core::text::TextContent::Plain(text)) if text == needle)
        })
        .count()
}

#[test]
fn hotbar_and_cross_hotbar_share_cooldown_resource_and_disabled_gates() {
    let mut ui = bars(Direction::Ltr);
    let hot = labelled(&ui, "Dash, Cooldown");
    let cross = labelled(&ui, "X, LT, Ward, Cooldown");
    assert_blocked(&mut ui, hot, cross, "Cooldown");

    set(&mut ui, "cooldown", 0.0);
    present(&mut ui);
    assert_eq!(labelled_role(&ui, "Dash", SemanticsRole::Button), hot);
    assert_eq!(
        labelled_role(&ui, "X, LT, Ward", SemanticsRole::Button),
        cross
    );
    AccessKitFrame::new(&ui).click(&mut ui, hot);
    take_trigger(&mut ui, "used", P1, Some(7_u64.into()));
    focus(&mut ui, P2, cross);
    confirm(&mut ui, P2);
    take_trigger(&mut ui, "left_used", P2, Some(7_u64.into()));

    set(&mut ui, "oom", true);
    present(&mut ui);
    assert_blocked(&mut ui, hot, cross, "Insufficient resource");
    assert_eq!(painted_text_count(&ui, "OOM"), 2);
    set(&mut ui, "oom", false);
    present(&mut ui);
    click(&mut ui, hot);
    take_trigger(&mut ui, "used", P1, Some(7_u64.into()));
    AccessKitFrame::new(&ui).click(&mut ui, cross);
    take_trigger(&mut ui, "left_used", P1, Some(7_u64.into()));

    set(&mut ui, "locked", true);
    set(&mut ui, "oom", true);
    set(&mut ui, "cooldown", 0.75);
    present(&mut ui);
    assert_blocked(&mut ui, hot, cross, "Disabled");
    assert_eq!(painted_text_count(&ui, "Disabled"), 2);
}

#[test]
fn cross_hotbar_bank_switch_updates_current_while_rtl_preserves_physical_banks() {
    let mut ui = bars(Direction::Rtl);
    let left = labelled_role(&ui, "LT", SemanticsRole::Group);
    let right = labelled_role(&ui, "RT", SemanticsRole::Group);
    let roll = labelled(&ui, "B, RT, Roll");
    assert!(ui.tree.root_direction().is_rtl());
    assert!(center(&ui, left)[0] < center(&ui, right)[0]);
    let a11y = AccessKitFrame::new(&ui);
    assert_eq!(a11y.node(left).aria_current(), Some(AriaCurrent::True));
    assert_eq!(a11y.node(right).aria_current(), Some(AriaCurrent::False));
    let inactive = ui.tree.style(right).unwrap().border_color;
    set(&mut ui, "right_active", true);
    present(&mut ui);
    let a11y = AccessKitFrame::new(&ui);
    assert_eq!(a11y.node(left).aria_current(), Some(AriaCurrent::False));
    assert_eq!(a11y.node(right).aria_current(), Some(AriaCurrent::True));
    eprintln!(
        "diagnostic cross hotbar left {:?}, right {:?}",
        ui.tree.visual_bounds(left),
        ui.tree.visual_bounds(right)
    );
    assert_eq!(center(&ui, left)[1], center(&ui, right)[1]);
    assert_ne!(ui.tree.style(right).unwrap().border_color, inactive);
    silent(&mut ui);
    a11y.click(&mut ui, roll);
    take_trigger(&mut ui, "right_used", P1, Some(8_u64.into()));
}

#[test]
fn cooldown_queue_opt_in_keeps_feedback_and_respects_resource_priority() {
    let mut ui = bars(Direction::Ltr);
    set(&mut ui, "queue_allowed", true);
    present(&mut ui);
    let hot = labelled(&ui, "Dash, Cooldown, queue available");
    let cross = labelled(&ui, "X, LT, Ward, Cooldown, queue available");
    let a11y = AccessKitFrame::new(&ui);
    for available in [hot, cross] {
        assert!(!a11y.node(available).is_disabled());
        assert!(a11y.node(available).supports_action(Action::Click));
    }
    click(&mut ui, hot);
    take_trigger(&mut ui, "used", P1, Some(7_u64.into()));
    a11y.click(&mut ui, cross);
    take_trigger(&mut ui, "left_used", P1, Some(7_u64.into()));
    set(&mut ui, "oom", true);
    present(&mut ui);
    assert_blocked(&mut ui, hot, cross, "Insufficient resource");
}

const VITALS: &str = r#"@fret(1)

import { VitalBar } from "@fret_ui/game/components/combat_vitals.fret"

extern health: Number

extern shield: Number

export component Scene() {
    VitalBar(current: health, shield: shield, segmented: true, w: 360px)
}
"#;

#[test]
fn combat_vital_shield_adds_a_separate_fill_and_critical_health_clears_after_heal() {
    let mut ui = mount(
        VITALS,
        store([("health", 0.8.into()), ("shield", 0.0.into())]),
        SIZE,
        Default::default(),
    );
    let health = labelled_role(&ui, "Health", SemanticsRole::ProgressIndicator);
    let track = crate::package_fixtures::part(&ui, "track");
    let segments = ui.tree.children(track).to_vec();
    assert_eq!(segments.len(), 4);
    let assert_no_shields = |ui: &FretTester| {
        assert!(
            segments
                .iter()
                .all(|&segment| ui.tree.children(segment).len() == 2)
        );
    };
    assert_no_shields(&ui);
    assert_eq!(
        AccessKitFrame::new(&ui).node(health).numeric_value(),
        Some(80.0)
    );
    set(&mut ui, "health", 0.2);
    set(&mut ui, "shield", 0.45);
    present(&mut ui);
    assert_eq!(
        labelled_role(&ui, "Health, Critical", SemanticsRole::ProgressIndicator),
        health
    );
    let a11y = AccessKitFrame::new(&ui);
    assert_eq!(a11y.node(health).role(), Role::ProgressIndicator);
    assert_eq!(a11y.node(health).numeric_value(), Some(20.0));
    assert_eq!(ui.tree.children(track), segments);
    for (&segment, expected) in segments.iter().zip([1.0, 0.8, 0.0, 0.0]) {
        let fill_fraction = match ui.tree.children(segment) {
            [_, _] => 0.0,
            [_, _, shield] => {
                let width = ui
                    .tree
                    .visual_bounds(*shield)
                    .map_or(0.0, |rect| rect.width);
                let full_width = ui.tree.local_bounds(*shield).unwrap().width;
                assert!(full_width > 0.0);
                width / full_width
            }
            children => {
                panic!("expected current and ghost fills and an optional shield: {children:?}")
            }
        };
        assert!(
            (fill_fraction - expected).abs() < 0.02,
            "shield fraction {fill_fraction}, expected {expected}"
        );
    }
    for &segment in &segments {
        let style = ui.tree.style(segment).unwrap();
        let border = style
            .decoration
            .map_or(BorderStyle::Solid, |paint| paint.border_style);
        assert_eq!(border, BorderStyle::Dashed);
    }

    set(&mut ui, "health", 0.6);
    set(&mut ui, "shield", 0.0);
    present(&mut ui);
    let recovered = AccessKitFrame::new(&ui);
    assert_eq!(recovered.node(health).label(), Some("Health"));
    assert_eq!(recovered.node(health).numeric_value(), Some(60.0));
    assert_no_shields(&ui);
    assert_parked(&ui);
}

const CAST: &str = r#"@fret(1)

import { CastBar, CastStatus } from "@fret_ui/game/components/cast_bar.fret"

extern phase: Int

export component Scene() {
    let status = match (phase) {
        0 => CastStatus::Casting,
        1 => CastStatus::Interrupted,
        2 => CastStatus::Failed,
        _ => CastStatus::Completed,
    }
    CastBar(
        spell: "Recall",
        status: status,
        progress: 0.25,
        remaining_seconds: 1.5,
        channel_ticks: [{ id: 1, fraction: 0.5 }],
        interruptible: false,
    )
}
"#;

#[test]
fn cast_terminal_states_replace_progress_and_ticks_with_distinct_statuses() {
    let mut data = store([("phase", 0_i64.into())]);
    data.set_system_locale(Some("ar"), Direction::Rtl);
    let mut ui = mount(CAST, data, SIZE, Default::default());
    let cast = labelled(&ui, "Recall, Shielded, 1.5 s");
    let [_, track, _] = ui.tree.children(cast).try_into().unwrap();
    let [fill, tick] = ui.tree.children(track).try_into().unwrap();
    let a11y = AccessKitFrame::new(&ui);
    assert_eq!(a11y.node(cast).role(), Role::ProgressIndicator);
    assert_eq!(a11y.node(cast).numeric_value(), Some(25.0));
    let start = ui.tree.visual_bounds(fill).unwrap();
    let rail = ui.tree.visual_bounds(track).unwrap();
    assert!((start.width / rail.width - 0.25).abs() < 0.01);
    eprintln!(
        "diagnostic cast fill={start:?}, track={rail:?}, rtl={}",
        ui.tree.resolved_layout_direction(fill).is_rtl()
    );
    assert!((start.x + start.width - rail.x - rail.width).abs() < 0.01);
    assert!(ui.tree.is_painted(tick));

    let mut colors = Vec::new();
    for (phase, label, fraction) in [
        (1_i64, "Recall, Interrupted", 0.25),
        (2, "Recall, Failed", 0.25),
        (3, "Recall, Completed", 1.0),
    ] {
        set(&mut ui, "phase", phase);
        present(&mut ui);
        assert_eq!(labelled(&ui, label), cast);
        let status = AccessKitFrame::new(&ui);
        assert_eq!(status.node(cast).role(), Role::Status);
        assert_eq!(status.node(cast).label(), Some(label));
        assert_eq!(status.node(cast).live(), Some(Live::Polite));
        assert_eq!(status.node(cast).numeric_value(), None);
        assert_eq!(ui.tree.children(track), &[fill]);
        let width = ui.tree.visual_bounds(fill).unwrap().width;
        let full = ui.tree.visual_bounds(track).unwrap().width;
        assert!((width / full - fraction).abs() < 0.01);
        let ink = ui.tree.style(fill).unwrap().background;
        assert!(!colors.contains(&ink));
        colors.push(ink);
    }
    assert_parked(&ui);
}

const AURAS: &str = r#"@fret(1)

import { AuraStrip } from "@fret_ui/game/components/aura_strip.fret"

extern remaining: Number

extern urgent: Bool

extern stacks: Int

export component Scene() {
    AuraStrip(effects: [
        { id: 1u64, label: "Haste", stacks: stacks, remaining_seconds: remaining, expiring: urgent },
        { id: 2u64, label: "Ward" },
    ])
}
"#;

#[test]
fn aura_expiry_updates_duration_stacks_and_border_without_rekeying_effects() {
    let mut ui = mount(
        AURAS,
        store([
            ("remaining", 5.0.into()),
            ("urgent", false.into()),
            ("stacks", 3_i64.into()),
        ]),
        SIZE,
        Default::default(),
    );
    let haste = labelled(&ui, "Buff: Haste, 3 stacks, 5.0 seconds remaining");
    let ward = labelled(&ui, "Buff: Ward, 1 stack");
    let strip = labelled(&ui, "Active effects");
    let a11y = AccessKitFrame::new(&ui);
    assert_eq!(a11y.node(strip).role(), Role::List);
    assert_eq!(a11y.node(haste).role(), Role::ListItem);
    assert_eq!(
        a11y.node(haste).label(),
        Some("Buff: Haste, 3 stacks, 5.0 seconds remaining")
    );
    assert_eq!(a11y.node(ward).label(), Some("Buff: Ward, 1 stack"));
    assert_eq!(painted_text_count(&ui, "×3"), 1);
    let normal_border = ui.tree.style(haste).unwrap().border_color;
    set(&mut ui, "remaining", 0.5);
    set(&mut ui, "urgent", true);
    present(&mut ui);
    assert_eq!(
        AccessKitFrame::new(&ui).node(haste).label(),
        Some("Buff: Haste, 3 stacks, 0.5 seconds remaining, Expiring")
    );
    let warning_border = ui.tree.style(haste).unwrap().border_color;
    assert_ne!(warning_border, normal_border);

    set(&mut ui, "remaining", -1.0);
    set(&mut ui, "stacks", 1_i64);
    present(&mut ui);
    assert_eq!(
        labelled_role(
            &ui,
            "Buff: Haste, 1 stack, 0.0 seconds remaining, Expired",
            SemanticsRole::ListItem,
        ),
        haste
    );
    let expired = AccessKitFrame::new(&ui);
    assert_eq!(
        expired.node(haste).label(),
        Some("Buff: Haste, 1 stack, 0.0 seconds remaining, Expired")
    );
    assert_eq!(expired.node(ward).label(), Some("Buff: Ward, 1 stack"));
    let paint = ui.tree.style(haste).unwrap();
    assert_eq!(paint.decoration.unwrap().border_style, BorderStyle::Dashed);
    assert_ne!(paint.border_color, warning_border);
    assert_eq!(painted_text_count(&ui, "×3"), 0);
    silent(&mut ui);
    assert_parked(&ui);
}

const REPLACE_SLOT: &str = r#"@fret(1)

import { CrossHotbar, CrossHotbarAction, CrossTrigger } from "@fret_ui/hud_recipes/cross_hotbar.fret"

extern ability: CrossHotbarAction?

action used(RowKey)

export component Scene() {
    CrossHotbar(left: { west: ability }, allow_cooldown_queue: true) {
        on activate(trigger, ability) => { if (trigger == CrossTrigger::Left) { emit used(ability) } }
    }
}
"#;

fn cross_hotbar_ability(id: u64, label: &str, cooldown: f64) -> UiValue {
    super::record([
        ("id", id.into()),
        ("label", label.into()),
        ("cooldown", cooldown.into()),
        ("disabled", false.into()),
        ("insufficient_resource", false.into()),
    ])
}

#[test]
fn cross_hotbar_release_belongs_to_the_ability_that_received_the_press() {
    for direction in [Direction::Ltr, Direction::Rtl] {
        for (replacement, label, retained, activation) in [
            (
                cross_hotbar_ability(8, "Bolt", 0.0),
                "X, LT, Bolt",
                false,
                Some(8_u64.into()),
            ),
            (UiValue::Null, "X, LT, Empty, Disabled", false, None),
            (
                cross_hotbar_ability(7, "Ward", 0.5),
                "X, LT, Ward, Cooldown, queue available",
                true,
                Some(7_u64.into()),
            ),
        ] {
            let mut data = store([("ability", cross_hotbar_ability(7, "Ward", 0.0))]);
            data.set_system_locale(Some("en-US"), direction);
            let mut ui = mount(REPLACE_SLOT, data, SIZE, Default::default());
            let pressed = labelled(&ui, "X, LT, Ward");
            let slot = ui.tree.parent(pressed).unwrap();
            let point = center(&ui, pressed);
            ui.dispatch(super::DOWN.at(PointerId::Mouse, point));
            silent(&mut ui);

            set(&mut ui, "ability", replacement);
            present(&mut ui);
            let current = ui
                .mounted()
                .unwrap()
                .live_nodes()
                .find(|&candidate| {
                    ui.tree
                        .semantic_node(candidate)
                        .is_some_and(|semantic| semantic.label.as_deref() == Some(label))
                        && ui.tree.parent(candidate) == Some(slot)
                })
                .unwrap_or_else(|| panic!("missing {label} in the original slot"));
            assert_eq!(pressed == current, retained, "{label}");
            if !retained {
                assert!(ui.tree.kind(pressed).is_none());
            }
            ui.dispatch(super::UP.at(PointerId::Mouse, point));
            present(&mut ui);
            if retained {
                take_trigger(&mut ui, "used", P1, activation);
            } else {
                silent(&mut ui);
                click(&mut ui, current);
                if activation.is_some() {
                    take_trigger(&mut ui, "used", P1, activation);
                } else {
                    silent(&mut ui);
                }
            }
        }
    }
}
