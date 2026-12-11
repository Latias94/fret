use fret_a11y::accesskit::{Orientation, Role};
use fret_core::{
    InputEvent, NodeId, PointerButton, PointerId, input::PointerPhase, semantics::SemanticsRole,
    text::TextContent,
};
use fret_data::UiValue;
use fret_test::{Finder, FretTester, VisualRange, check_range_ratio_parity};

use super::{
    Projection, SIZE, advance, center, control, frame, mount_at, move_pointer, one, part, parts,
    set,
};

const RANGE_SLIDER: &str = r#"@fret(1)

import { AppTokens } from "@fret_ui/app/themes/light.fret"

import { high_contrast } from "@fret_ui/app/themes/high_contrast.fret"

import { RangeSlider } from "@fret_ui/app/components/slider.fret"

import { ScrollArea } from "@fret_ui/app/components/scroll_area.fret"

extern values: List<Number>

extern axis: String

extern collision: String

extern rtl: Bool

export component Main() {
    col(w: 100%, h: 100%, pad: 16px, direction: rtl ? .rtl : .ltr)
        @theme(apply: $env.prefers_high_contrast ? high_contrast : AppTokens) {
        ScrollArea(label: "Player settings", visibility: "always", w: 280px, h: 230px) {
            col(h: 520px, pad: 22px) {
                RangeSlider(
                    value <=> values,
                    step: 5,
                    orientation: axis,
                    collision: collision,
                    min_steps_between_values: 1,
                )
                text("Further settings")
            }
        }
    }
}
"#;

fn pair(lower: f64, upper: f64) -> UiValue {
    UiValue::List([lower.into(), upper.into()].into())
}

#[test]
fn track_drag_across_range_thumbs_keeps_active_paint_on_the_captured_thumb() {
    for (axis, direction, orientation) in [
        ("horizontal", "ltr", Orientation::Horizontal),
        ("horizontal", "rtl", Orientation::Horizontal),
        ("vertical", "rtl", Orientation::Vertical),
    ] {
        for (collision, expected, swaps) in [
            ("none", pair(55.0, 60.0), false),
            ("push", pair(85.0, 90.0), false),
            ("swap", pair(60.0, 85.0), true),
        ] {
            let baseline = pair(20.0, 60.0);
            let mut ui = mount_at(
                RANGE_SLIDER,
                &[
                    ("values", baseline.clone()),
                    ("axis", axis.into()),
                    ("collision", collision.into()),
                    ("rtl", (direction == "rtl").into()),
                ],
                SIZE,
                |env| env.high_contrast = true,
            );
            let (low, high) = {
                let mut thumbs = parts(control(&ui, "slider"), "thumb");
                (thumbs.next().unwrap(), thumbs.next().unwrap())
            };
            let track = part(&ui, "slider", "track");
            let viewport = part(&ui, "scroll_area", "viewport");
            let native = Projection::new(&ui);
            for (thumb, number) in [(low, 20.0), (high, 60.0)] {
                let native = native.node(thumb);
                assert_eq!(native.role(), Role::Slider);
                assert_eq!(native.orientation(), Some(orientation));
                assert_eq!(native.numeric_value(), Some(number));
            }
            assert!(ui.tree.scroll_limit(viewport)[1] > 0.0);
            assert_eq!(
                ui.tree.resolved_layout_direction(track).is_rtl(),
                direction == "rtl"
            );

            let [lx, ly] = center(&ui, low);
            let [hx, hy] = center(&ui, high);
            assert!(if axis == "vertical" {
                hy < ly
            } else {
                (hx < lx) == (direction == "rtl")
            });
            let point = |value: f32| {
                let fraction = (value - 20.0) / 40.0;
                [lx + (hx - lx) * fraction, ly + (hy - ly) * fraction]
            };
            let id = PointerId::Mouse;
            let start = point(35.0);
            assert_eq!(ui.tree.hit_test(ui.root(), start), Some(track));
            ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(id, start));
            move_pointer(&mut ui, id, start, point(45.0));
            assert_eq!(ui.tree.pointer_capture(id).unwrap().target, low);
            assert_eq!(ui.tree.state_attr(low, "data-active"), Some("true"));

            move_pointer(&mut ui, id, point(45.0), point(85.0));
            let (captured, idle) = if swaps { (high, low) } else { (low, high) };
            assert_eq!(ui.tree.pointer_capture(id).unwrap().target, captured);
            assert!(ui.tree.controller_capture_token(id).is_some());
            assert_eq!(ui.tree.state_attr(captured, "data-active"), Some("true"));
            assert_ne!(ui.tree.state_attr(idle, "data-active"), Some("true"));
            assert_ne!(
                ui.tree.style(captured).unwrap().background,
                ui.tree.style(idle).unwrap().background
            );
            assert_eq!(
                control(&ui, "slider").displayed_value(),
                &expected,
                "{axis} {direction} {collision}"
            );
            assert_eq!(ui.tree.scroll_offset(viewport), [0.0, 0.0]);

            ui.dispatch(InputEvent::PointerCancel { id });
            frame(&mut ui);
            assert!(ui.tree.pointer_capture(id).is_none());
            assert!(ui.tree.controller_capture_token(id).is_none());
            for thumb in [low, high] {
                assert_ne!(ui.tree.state_attr(thumb, "data-active"), Some("true"));
            }
            assert!(control(&ui, "slider").draft_value().is_none());
            assert_eq!(control(&ui, "slider").displayed_value(), &baseline);
        }
    }
}

const METERS: &str = r#"@fret(1)

import { AppTokens } from "@fret_ui/app/themes/light.fret"

import { high_contrast } from "@fret_ui/app/themes/high_contrast.fret"

import { Progress, SparkBar, CapacityMeter } from "@fret_ui/app/components/progress.fret"

extern reading: Number?

extern ceiling: Number

export component Main() {
    col(w: 100%, h: 100%, pad: 12px, gap: 10px, direction: .rtl)
        @theme(apply: $env.prefers_high_contrast ? high_contrast : AppTokens) {
        Progress(
            value: reading == null ? null : (reading ?? 0) * 100 / ceiling,
            label: "Download",
            busy_label: "Calculating",
        )
        SparkBar(value: reading ?? 0, max: ceiling, bar_width: 120, label: "Throughput")
        CapacityMeter(value: reading ?? 0, max: ceiling, label: "Storage")
    }
}
"#;

fn fill_fraction(ui: &FretTester, track: NodeId, fill: NodeId) -> f64 {
    let width = ui.tree.local_bounds(track).unwrap().width;
    assert!(width > 0.0);
    f64::from(ui.tree.visual_bounds(fill).map_or(0.0, |rect| rect.width) / width)
}

fn painted_percent(ui: &FretTester, container: NodeId) -> f64 {
    ui.tree
        .children(container)
        .iter()
        .find_map(|&child| {
            let TextContent::Plain(text) = ui.tree.text_content(child)? else {
                return None;
            };
            text.strip_suffix('%')?.parse().ok()
        })
        .expect("a visible percent reading")
}

#[test]
fn progress_sparkbar_and_capacity_match_their_rendered_ratios_under_rtl_and_hc() {
    for (value, max, percent) in [
        (50.0, 50.0, 100.0),
        (50.0, 200.0, 25.0),
        (-25.0, 200.0, 0.0),
        (250.0, 200.0, 100.0),
    ] {
        let mut ui = mount_at(
            METERS,
            &[("reading", value.into()), ("ceiling", max.into())],
            SIZE,
            |env| env.high_contrast = true,
        );
        advance(&mut ui, 200);
        let native = Projection::new(&ui);
        let progress = one(
            &ui,
            Finder::Role(SemanticsRole::ProgressIndicator).and(Finder::Label("Download")),
        );
        let spark = one(
            &ui,
            Finder::Role(SemanticsRole::Meter).and(Finder::Label("Throughput")),
        );
        let capacity = one(
            &ui,
            Finder::Role(SemanticsRole::Meter).and(Finder::Label("Storage")),
        );
        let [progress_header, progress_track] = ui.tree.children(progress) else {
            panic!("progress header and track")
        };
        let [spark_track, ..] = ui.tree.children(spark) else {
            panic!("spark track")
        };
        let [capacity_header, capacity_track] = ui.tree.children(capacity) else {
            panic!("capacity header and track")
        };
        let progress_fill = ui.tree.children(*progress_track)[0];
        let spark_fill = ui.tree.children(*spark_track)[0];
        let ticks = ui.tree.children(*capacity_track);
        assert_eq!(ticks.len(), 20);
        let inactive = ui.tree.style(*progress_track).unwrap().background;
        let lit = ticks
            .iter()
            .filter(|&&tick| ui.tree.style(tick).unwrap().background != inactive)
            .count();
        for (id, role, fraction, display) in [
            (
                progress,
                Role::ProgressIndicator,
                fill_fraction(&ui, *progress_track, progress_fill),
                painted_percent(&ui, *progress_header),
            ),
            (
                spark,
                Role::Meter,
                fill_fraction(&ui, *spark_track, spark_fill),
                painted_percent(&ui, spark),
            ),
            (
                capacity,
                Role::Meter,
                lit as f64 / ticks.len() as f64,
                painted_percent(&ui, *capacity_header),
            ),
        ] {
            let native = native.node(id);
            assert_eq!(native.role(), role);
            assert_eq!(
                native.numeric_value(),
                Some(percent),
                "{id:?} for {value}/{max}"
            );
            check_range_ratio_parity(
                native,
                VisualRange::Determinate {
                    fill_fraction: fraction,
                    displayed_percent: Some(display),
                },
                0.01,
            )
            .unwrap_or_else(|error| panic!("{role:?} for {value}/{max}: {error}"));
        }
        if percent == 25.0 {
            let filled = ui.tree.visual_bounds(spark_fill).unwrap();
            let track = ui.tree.bounds(*spark_track).unwrap();
            assert!(
                (filled.x + filled.width - track.x - track.width).abs() < 0.5,
                "RTL fill starts at the right edge"
            );
        }
    }
}

#[test]
fn progress_removes_the_numeric_accesskit_readout_when_it_becomes_indeterminate() {
    let mut ui = mount_at(
        METERS,
        &[("reading", 50.0.into()), ("ceiling", 100.0.into())],
        SIZE,
        |env| env.reduced_motion = Some(true),
    );
    let progress = one(&ui, Finder::Role(SemanticsRole::ProgressIndicator));
    let [header, track] = ui.tree.children(progress) else {
        panic!("progress header and track")
    };
    let (header, fill) = (*header, ui.tree.children(*track)[0]);
    check_range_ratio_parity(
        Projection::new(&ui).node(progress),
        VisualRange::Determinate {
            fill_fraction: fill_fraction(&ui, *track, fill),
            displayed_percent: Some(painted_percent(&ui, header)),
        },
        0.01,
    )
    .unwrap();

    set(&mut ui, "reading", UiValue::Null);
    advance(&mut ui, 160);
    assert_eq!(
        one(&ui, Finder::Role(SemanticsRole::ProgressIndicator)),
        progress
    );
    assert!(ui.tree.children(header).iter().any(|&child| matches!(
        ui.tree.text_content(child),
        Some(TextContent::Plain("Calculating"))
    )));
    let native = Projection::new(&ui);
    let progress = native.node(progress);
    assert_eq!(progress.label(), Some("Download"));
    assert_eq!(progress.value(), Some("Calculating"));
    check_range_ratio_parity(progress, VisualRange::Indeterminate, 0.0).unwrap();
}

#[test]
fn slider_track_commit_normalizes_and_disabled_thumb_drag_rolls_back() {
    for (axis, direction) in [
        ("horizontal", "ltr"),
        ("horizontal", "rtl"),
        ("vertical", "ltr"),
    ] {
        let mut ui = super::mount(
            r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { Slider } from "@fret_ui/app/components/slider.fret"

extern reading: Number

extern locked: Bool

extern axis: String

extern rtl: Bool

export component Main() {
    col(w: 100%, h: 100%, pad: 24px, direction: rtl ? .rtl : .ltr, disabled: locked) {
        Slider(value <=> reading, step: 5, orientation: axis, w: 280px)
    }
}
"#,
            &[
                ("reading", 25.0.into()),
                ("locked", false.into()),
                ("axis", axis.into()),
                ("rtl", (direction == "rtl").into()),
            ],
        );
        let thumb = part(&ui, "slider", "thumb");
        let track = part(&ui, "slider", "track");
        let mouse = PointerId::Mouse;
        let bounds = ui.tree.visual_bounds(track).unwrap();
        let handle = ui.tree.visual_bounds(thumb).unwrap();
        let point = |value: f32| {
            if axis == "vertical" {
                [
                    bounds.x + bounds.width * 0.5,
                    bounds.y
                        + handle.height * 0.5
                        + (bounds.height - handle.height) * (1.0 - value),
                ]
            } else {
                [
                    bounds.x
                        + handle.width * 0.5
                        + (bounds.width - handle.width)
                            * if direction == "rtl" {
                                1.0 - value
                            } else {
                                value
                            },
                    bounds.y + bounds.height * 0.5,
                ]
            }
        };
        let middle = point(0.5);
        assert_eq!(
            ui.tree.hit_test(ui.root(), middle),
            Some(track),
            "{axis} {direction} {bounds:?}, thumb {:?}",
            ui.tree.visual_bounds(thumb)
        );
        ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(mouse, middle));
        ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(mouse, middle));
        frame(&mut ui);
        let requested = super::commit(&mut ui, "reading", 50.0.into());
        super::reject(&mut ui, &requested);
        assert_eq!(Projection::new(&ui).node(thumb).numeric_value(), Some(25.0));

        let farther = point(0.7);
        ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(mouse, farther));
        ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(mouse, farther));
        frame(&mut ui);
        let requested = super::commit(&mut ui, "reading", 70.0.into());
        super::accept(&mut ui, &requested, 45.0.into());
        assert_eq!(Projection::new(&ui).node(thumb).numeric_value(), Some(45.0));

        let start = center(&ui, thumb);
        let end = point(0.7);
        ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(mouse, start));
        move_pointer(&mut ui, mouse, start, end);
        assert_eq!(ui.tree.pointer_capture(mouse).unwrap().target, thumb);
        assert!(control(&ui, "slider").draft_value().is_some());
        set(&mut ui, "locked", true);
        assert!(ui.tree.pointer_capture(mouse).is_none());
        assert!(control(&ui, "slider").draft_value().is_none());
        ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(mouse, end));
        frame(&mut ui);
        assert!(ui.take_output().actions.iter().all(|action| !matches!(
            action,
            fret_core::UiAction::SetPath {
                phase: fret_core::EditPhase::Commit,
                ..
            }
        )));
        assert_eq!(Projection::new(&ui).node(thumb).numeric_value(), Some(45.0));
    }
}
