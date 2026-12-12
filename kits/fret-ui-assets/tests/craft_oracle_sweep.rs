//! Pillar 3: Automated CPU craft-oracle sweep across official App, Studio, and Game registries.
//!
//! Runs without a GPU feature gate so layout overlaps, shrinkable scroll children, resting
//! invalid borders, default selection states, dialog alignment, and RTL geometry regressions
//! fail immediately in standard `cargo test --manifest-path kits/Cargo.toml --workspace`.

use std::{sync::Arc, time::Duration};

use fret_core::{
    InputEvent, KeyCode, KeyStroke, Modifiers, NodeId, NodeKind, PseudoState, UiTree,
    layout::{Direction, Display, ViewportMetrics},
    semantics::SemanticsRole,
    text::{Blob, TextContent},
};
use fret_data::{
    DataStore, SurfaceEnvironment,
    patch::{EnvironmentScope, MountOptions},
};
use fret_render::Rect;
use fret_test::{Finder, FretTester};
use fret_tooling::{
    oracle::{LayoutInput, LayoutIssueKind, LayoutPolicy, inspect_layout_in_viewport},
    standard_tags,
};

#[path = "fixtures/packages.rs"]
mod package_fixtures;

const INTER: &[u8] = include_bytes!("../assets/fret-ui-app/fonts/InterVariable.ttf");
const MONO: &[u8] = include_bytes!("../assets/fret-ui-app/fonts/JetBrainsMonoVariable.ttf");

fn mount_cpu_scene(
    source: &str,
    viewport: [u32; 2],
    direction: Direction,
    font_scale: f32,
) -> FretTester {
    let blueprint = package_fixtures::fixture(source);
    let mut store = DataStore::new();
    let locale = if direction == Direction::Rtl {
        "ar"
    } else {
        "en-US"
    };
    store.set_system_locale(Some(locale), direction);
    let size = (viewport[0] as f32, viewport[1] as f32);
    let mut env = SurfaceEnvironment::new(ViewportMetrics::new(size.into()), 1.0, font_scale);
    env.reduced_motion = Some(true);
    let tags = standard_tags();
    let mut ui = FretTester::mount_with_options(
        blueprint,
        "Scene",
        size,
        &tags,
        store,
        MountOptions {
            environment: EnvironmentScope::Initial(env),
            ..MountOptions::default()
        },
    )
    .unwrap();
    ui.set_viewport(env.viewport);
    ui.tree.set_reduced_motion(true);
    ui.text_cache().font_collection_mut().clear();
    for bytes in [INTER, MONO] {
        assert_eq!(
            ui.text_cache()
                .register_font_blob(Blob::new(Arc::new(bytes))),
            1
        );
    }
    ui.set_screen_overlay(true);
    ui.pump(Duration::ZERO).unwrap();
    ui.pump(Duration::from_millis(16)).unwrap();
    ui
}

fn rects_overlap(a: Rect, b: Rect, eps: f32) -> bool {
    a.x + a.width > b.x + eps
        && b.x + b.width > a.x + eps
        && a.y + a.height > b.y + eps
        && b.y + b.height > a.y + eps
}

fn find_plain_text(tree: &UiTree, text: &str) -> Option<NodeId> {
    tree.node_ids().find(|&id| {
        matches!(tree.text_content(id), Some(TextContent::Plain(s)) if s == text)
            && tree
                .bounds(id)
                .is_some_and(|b| b.width > 0.0 && b.height > 0.0)
    })
}

fn collect_property_rows(ui: &FretTester) -> Vec<NodeId> {
    ui.mounted()
        .unwrap()
        .live_nodes()
        .filter(|&id| {
            ui.mounted().unwrap().part(id) == Some("property")
                && ui.tree.eligibility(id).is_painted()
                && ui.tree.bounds(id).is_some_and(|b| b.height > 0.0)
        })
        .collect()
}

#[test]
fn studio_gallery_property_rows_never_overlap_across_viewports_themes_and_text_scales() {
    for theme in ["studio_light", "studio_dark", "studio_high_contrast"] {
        let theme_module = match theme {
            "studio_light" => "@fret_ui/studio/themes/light.fret",
            "studio_dark" => "@fret_ui/studio/themes/dark.fret",
            _ => "@fret_ui/studio/themes/high_contrast.fret",
        };
        let source = format!(
            r#"@fret(1)

import {{ Gallery }} from "@fret_ui/studio/gallery.fret"
import {{ {theme} }} from "{theme_module}"

export component Scene() {{
    Gallery(w: 100%, h: 100%) @theme(apply: {theme})
}}
"#
        );
        for (viewport, scale) in [([672, 560], 1.0), ([1220, 860], 1.0), ([672, 560], 2.0)] {
            let mut ui = mount_cpu_scene(&source, viewport, Direction::Ltr, scale);
            let label = format!("{theme} {}x{} @{scale}x", viewport[0], viewport[1]);

            // 1. No invalid rects in shared layout oracle.
            let vp = Rect::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32);
            let mut text = std::mem::take(ui.text_cache());
            let inspection = inspect_layout_in_viewport(
                LayoutInput {
                    tree: &ui.tree,
                    root: ui.root(),
                    source: None,
                    text: &mut text,
                    text_scale: scale,
                    policy: LayoutPolicy::Preview,
                },
                vp,
            );
            *ui.text_cache() = text;
            let invalid: Vec<_> = inspection
                .issues
                .iter()
                .filter(|issue| matches!(issue.kind, LayoutIssueKind::InvalidRect))
                .collect();
            assert!(
                invalid.is_empty(),
                "{label}: invalid layout rects: {invalid:?}"
            );

            // 2. Adjacent PropertyRow siblings inside the same parent must never overlap vertically.
            let rows = collect_property_rows(&ui);
            assert!(
                rows.len() >= 3,
                "{label}: expected Studio property rows, got {}",
                rows.len()
            );
            for (i, &a) in rows.iter().enumerate() {
                let pa = ui.tree.parent(a);
                let ba = ui.tree.bounds(a).unwrap();
                for &b in &rows[i + 1..] {
                    if ui.tree.parent(b) == pa {
                        let bb = ui.tree.bounds(b).unwrap();
                        assert!(
                            !rects_overlap(ba, bb, 0.5),
                            "{label}: sibling PropertyRows overlap: {ba:?} vs {bb:?}"
                        );
                    }
                }
            }

            // 3. Explicit regression guard for the narrow Studio Inspector "Keyed" / "Focal length" trap.
            if let (Some(keyed), Some(focal)) = (
                find_plain_text(&ui.tree, "Keyed"),
                find_plain_text(&ui.tree, "Focal length"),
            ) {
                let kb = ui.tree.bounds(keyed).unwrap();
                let fb = ui.tree.bounds(focal).unwrap();
                assert!(
                    kb.y + kb.height <= fb.y + 0.25,
                    "{label}: 'Keyed' ({kb:?}) overlaps 'Focal length' ({fb:?})"
                );
            }
        }
    }
}

#[test]
fn app_gallery_craft_defaults_and_layout_hold_across_themes_directions_and_scales() {
    for (theme, module) in [
        ("light", "@fret_ui/app/themes/light.fret"),
        ("dark", "@fret_ui/app/themes/dark.fret"),
        ("high_contrast", "@fret_ui/app/themes/high_contrast.fret"),
    ] {
        let source = format!(
            r#"@fret(1)

import {{ Gallery }} from "@fret_ui/app/gallery.fret"
import {{ {theme} }} from "{module}"

export component Scene() {{
    Gallery(w: 100%, h: 100%) @theme(apply: {theme})
}}
"#
        );
        for (viewport, dir, scale) in [
            ([1220, 860], Direction::Ltr, 1.0),
            ([672, 560], Direction::Ltr, 1.0),
            ([1220, 860], Direction::Rtl, 1.0),
            ([1220, 860], Direction::Ltr, 2.0),
        ] {
            let mut ui = mount_cpu_scene(&source, viewport, dir, scale);
            let label = format!("{theme} {dir:?} {}x{} @{scale}x", viewport[0], viewport[1]);

            let vp = Rect::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32);
            let mut text = std::mem::take(ui.text_cache());
            let inspection = inspect_layout_in_viewport(
                LayoutInput {
                    tree: &ui.tree,
                    root: ui.root(),
                    source: None,
                    text: &mut text,
                    text_scale: scale,
                    policy: LayoutPolicy::Preview,
                },
                vp,
            );
            *ui.text_cache() = text;
            let invalid: Vec<_> = inspection
                .issues
                .iter()
                .filter(|issue| matches!(issue.kind, LayoutIssueKind::InvalidRect))
                .collect();
            assert!(
                invalid.is_empty(),
                "{label}: invalid layout rects: {invalid:?}"
            );

            // RenderQuality default: Balanced is checked with visible dot; Draft/High unchecked.
            let radio = |name| {
                let matches = Finder::Label(name)
                    .and(Finder::Role(SemanticsRole::RadioButton))
                    .within(
                        Finder::Label("Render quality")
                            .and(Finder::Role(SemanticsRole::RadioGroup)),
                    )
                    .find(&ui.snapshot());
                assert_eq!(matches.len(), 1, "{label}: missing radio {name}");
                matches[0]
            };
            let balanced = radio("Balanced");
            assert!(
                ui.tree
                    .pseudo_state(balanced)
                    .contains(PseudoState::CHECKED),
                "{label}: Balanced must start checked"
            );
            let dot = ui.tree.find_by_key(balanced, "radio_dot").unwrap();
            assert_eq!(
                ui.tree.style(dot).unwrap().opacity,
                1.0,
                "{label}: Balanced dot"
            );
            for other_name in ["Draft", "High"] {
                let other = radio(other_name);
                assert!(
                    !ui.tree.pseudo_state(other).contains(PseudoState::CHECKED),
                    "{label}: {other_name} must start unchecked"
                );
                let other_dot = ui.tree.find_by_key(other, "radio_dot").unwrap();
                assert_eq!(
                    ui.tree.style(other_dot).unwrap().opacity,
                    0.0,
                    "{label}: {other_name} dot"
                );
            }

            // Form submit button spans full form width in Gallery.
            let [submit]: [_; 1] = Finder::Label("Apply settings")
                .and(Finder::Role(SemanticsRole::Button))
                .find(&ui.snapshot())
                .try_into()
                .expect("Apply settings button");
            let submit_bounds = ui.tree.bounds(submit).unwrap();
            let form_bounds = ui.tree.bounds(ui.tree.parent(submit).unwrap()).unwrap();
            assert!(
                submit_bounds.width >= form_bounds.width * 0.85,
                "{label}: Apply settings ({submit_bounds:?}) should span form ({form_bounds:?})"
            );
        }
    }
}

#[test]
fn app_component_craft_dialog_footer_ghost_close_invalid_borders_and_carousel_caption() {
    let source = r#"@fret(1)

import { AppTokens, light } from "@fret_ui/app/themes/light.fret"
import { Button } from "@fret_ui/app/components/button.fret"
import { Carousel } from "@fret_ui/app/components/carousel.fret"
import { Dialog } from "@fret_ui/app/components/dialog.fret"
import { SegmentedControl } from "@fret_ui/app/components/segmented_control.fret"
import { Switch } from "@fret_ui/app/components/switch.fret"

export component Scene() {
    state writing: Bool = true
    state segment: RowKey? = 1u64
    state page: Int = 1
    col(w: 100%, h: 100%, pad: $AppTokens.space.lg, gap: $AppTokens.space.md, bg: $AppTokens.surface.base) @theme(apply: light) {
        Switch(checked <=> writing, label: "Write", aria_invalid: true)
        SegmentedControl(
            items: [{ id: 1u64, label: "Summary" }, { id: 2u64, label: "Details" }],
            selected <=> segment,
            aria_invalid: true,
        )
        Carousel(
            page <=> page,
            autoplay: 1500,
            slides: [{ id: 1u64, label: "Morning" }, { id: 2u64, label: "Evening" }],
        )
        Dialog(open: true, title: "Project settings") {
            fill body { text("Body copy") }
            fill footer {
                Button(label: "Cancel", variant: .Secondary)
                Button(label: "Save", variant: .Solid)
            }
        }
    }
}
"#;
    let ui = mount_cpu_scene(source, [720, 560], Direction::Ltr, 1.0);

    // 1. Resting invalid Switch and checked SegmentedControl both show a visible danger border.
    for (name, role) in [
        ("Write", SemanticsRole::Switch),
        ("Summary", SemanticsRole::RadioButton),
    ] {
        let [node]: [_; 1] = Finder::Label(name)
            .and(Finder::Role(role))
            .find(&ui.snapshot())
            .try_into()
            .unwrap();
        let style = ui.tree.style(node).unwrap();
        let has_border = style.border_width > 0.0
            || style
                .border_width_overrides
                .into_iter()
                .flatten()
                .any(|w| w > 0.0);
        assert!(
            has_border,
            "{name}: invalid control must have non-zero resting border width"
        );
        assert!(
            style.border_color.r > style.border_color.g && style.border_color.a > 0.7,
            "{name}: invalid resting border must be danger-tinted, got {:?}",
            style.border_color
        );
    }

    // 2. Dialog footer spans panel width and right-aligns buttons; close button is ghost (no resting border/fill).
    let [dialog]: [_; 1] = Finder::Role(SemanticsRole::Dialog)
        .find(&ui.snapshot())
        .try_into()
        .unwrap();
    let dialog_bounds = ui.tree.bounds(dialog).unwrap();
    let [cancel]: [_; 1] = Finder::Label("Cancel")
        .and(Finder::Role(SemanticsRole::Button))
        .find(&ui.snapshot())
        .try_into()
        .unwrap();
    let cancel_bounds = ui.tree.bounds(cancel).unwrap();
    assert!(
        cancel_bounds.x > dialog_bounds.x + dialog_bounds.width * 0.4,
        "Dialog footer Cancel ({cancel_bounds:?}) must align toward logical end of panel ({dialog_bounds:?})"
    );
    let close = ui
        .tree
        .find_by_key(dialog, "dialog_close")
        .expect("Dialog close button");
    let close_style = ui.tree.style(close).unwrap();
    assert_eq!(
        close_style.background.a, 0.0,
        "Dialog close button should use ghost transparent resting background"
    );
    assert_eq!(
        close_style.border_color.a, 0.0,
        "Dialog close button should use ghost transparent resting border"
    );

    // 3. Carousel autoplay toggle updates both visible caption and a11y_label on activation.
    let toggle = ui
        .mounted()
        .unwrap()
        .live_nodes()
        .find(|&n| ui.mounted().unwrap().part(n) == Some("autoplay_toggle"))
        .expect("Carousel autoplay_toggle part");
    let visible_text = |ui: &FretTester| {
        ui.tree
            .children(toggle)
            .iter()
            .copied()
            .filter(|&c| {
                ui.tree.style(c).is_some_and(|s| {
                    s.display != Display::None
                        && s.display_mode != fret_core::layout::DisplayMode::None
                })
            })
            .find_map(|c| match ui.tree.text_content(c) {
                Some(TextContent::Plain(t)) => Some(t.to_owned()),
                _ => None,
            })
    };
    let visible_icon_count = |ui: &FretTester| {
        ui.tree
            .children(toggle)
            .iter()
            .copied()
            .filter(|&c| {
                matches!(ui.tree.kind(c), Some(NodeKind::Icon { .. }))
                    && ui.tree.style(c).is_some_and(|s| {
                        s.display != Display::None
                            && s.display_mode != fret_core::layout::DisplayMode::None
                    })
            })
            .count()
    };
    assert_eq!(visible_text(&ui).as_deref(), Some("Pause slide rotation"));
    assert_eq!(visible_icon_count(&ui), 1);

    // Focus toggle directly (Dialog is modal, so activate via programmatic focus + Enter or direct press on a non-modal scene).
    let carousel_only = r#"@fret(1)

import { AppTokens, light } from "@fret_ui/app/themes/light.fret"
import { Carousel } from "@fret_ui/app/components/carousel.fret"

export component Scene() {
    state page: Int = 1
    col(w: 100%, h: 100%, pad: $AppTokens.space.lg, bg: $AppTokens.surface.base) @theme(apply: light) {
        Carousel(
            page <=> page,
            autoplay: 1500,
            slides: [{ id: 1u64, label: "Morning" }, { id: 2u64, label: "Evening" }],
        )
    }
}
"#;
    let mut c_ui = mount_cpu_scene(carousel_only, [440, 180], Direction::Ltr, 1.0);
    let c_toggle = c_ui
        .mounted()
        .unwrap()
        .live_nodes()
        .find(|&n| c_ui.mounted().unwrap().part(n) == Some("autoplay_toggle"))
        .unwrap();
    assert!(c_ui.tree.set_focus_in(c_ui.root(), c_toggle));
    c_ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Enter, Modifiers::default()),
        repeat: false,
    });
    c_ui.pump(Duration::ZERO).unwrap();
    let visible_after = c_ui
        .tree
        .children(c_toggle)
        .iter()
        .copied()
        .filter(|&c| {
            c_ui.tree.style(c).is_some_and(|s| {
                s.display != Display::None && s.display_mode != fret_core::layout::DisplayMode::None
            })
        })
        .find_map(|c| match c_ui.tree.text_content(c) {
            Some(TextContent::Plain(t)) => Some(t.to_owned()),
            _ => None,
        });
    assert_eq!(visible_after.as_deref(), Some("Start slide rotation"));
    assert_eq!(
        c_ui.tree.semantic_node(c_toggle).unwrap().label.as_deref(),
        Some("Start slide rotation")
    );
}

#[test]
fn game_hud_vitals_and_cast_bars_preserve_geometry_in_ltr_and_rtl() {
    let source = r#"@fret(1)

import { GameTokens } from "@fret_ui/game/tokens.fret"
import { CastBar } from "@fret_ui/game/components/cast_bar.fret"
import { VitalBar } from "@fret_ui/game/components/combat_vitals.fret"

export component Scene() {
    col(w: 100%, h: 100%, pad: 16px, gap: 12px, bg: $GameTokens.curtain) {
        VitalBar(label: "Health", current: 0.36, ghost: 0.64, shield: 0.28, readout: "36 / 100", w: 100%)
        VitalBar(label: "Ward", current: 0.36, ghost: 0.64, shield: 0.28, segmented: true, w: 100%)
        row(w: 100%, gap: 8px) {
            CastBar(spell: "Recall", status: .Interrupted, progress: 0.47, w: 1fr)
            CastBar(spell: "Blink", status: .Failed, progress: 0.3, w: 1fr)
            CastBar(spell: "Beacon", status: .Completed, progress: 0.93, w: 1fr)
        }
    }
}
"#;
    for dir in [Direction::Ltr, Direction::Rtl] {
        let ui = mount_cpu_scene(source, [480, 220], dir, 1.0);
        let [ward]: [_; 1] = Finder::Label("Ward")
            .and(Finder::Role(SemanticsRole::ProgressIndicator))
            .find(&ui.snapshot())
            .try_into()
            .unwrap();
        let segments = ui.tree.children(ui.tree.children(ward)[1]);
        assert_eq!(segments.len(), 4);
        let b0 = ui.tree.visual_bounds(segments[0]).unwrap();
        let b1 = ui.tree.visual_bounds(segments[1]).unwrap();
        assert!(b0.width > 10.0 && b0.height > 4.0);
        if dir == Direction::Rtl {
            assert!(b0.x > b1.x, "RTL segments must flow right-to-left");
        } else {
            assert!(b0.x < b1.x, "LTR segments must flow left-to-right");
        }

        let colors: Vec<_> = ["Recall, Interrupted", "Blink, Failed", "Beacon, Completed"]
            .into_iter()
            .map(|label| {
                let [cast]: [_; 1] = Finder::Label(label)
                    .find(&ui.snapshot())
                    .try_into()
                    .unwrap();
                let [_, track, _]: [_; 3] = ui.tree.children(cast).try_into().unwrap();
                let [fill]: [_; 1] = ui.tree.children(track).try_into().unwrap();
                assert!(ui.tree.visual_bounds(track).unwrap().width > 40.0);
                ui.tree.style(fill).unwrap().background
            })
            .collect();
        assert_ne!(colors[0], colors[1]);
        assert_ne!(colors[1], colors[2]);
        assert_ne!(colors[0], colors[2]);
    }
}
