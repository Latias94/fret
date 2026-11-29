#![cfg(not(target_arch = "wasm32"))]

#[path = "support/golden.rs"]
mod golden;
#[path = "support/headless.rs"]
mod harness;

use std::{path::Path, time::Duration};

use fret_core::{
    ActionId, DirtyFlags, NodeId, NodeKind, NodeStyle, UiTree, UiValue,
    behaviors::{Animation, Curve, KeyframeTrack, MotionProperty},
    layout::{EdgeInsets, Length, Position},
    semantics::{SemanticsFlags, SemanticsNode, SemanticsRole},
};
use fret_render::{Color, Rect};
use harness::{Finder, Headless, assert_idle, check_a11y_invariants, check_stale_paint};

const SIZE: [u32; 2] = [32, 32];

fn scene(background: Color) -> (Headless, NodeId) {
    let mut tree = UiTree::new();
    let [width, height] = SIZE.map(|n| n as f32);
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            width: Length::Px(width),
            height: Length::Px(height),
            background,
            ..Default::default()
        },
    );
    (Headless::new(tree, root, (width, height)), root)
}

fn child(tree: &mut UiTree, parent: NodeId, style: NodeStyle) -> NodeId {
    let id = tree.spawn(NodeKind::Box, style);
    tree.append_child(parent, id).unwrap();
    id
}

#[test]
fn pump_uses_virtual_time_and_reuses_idle_frames() {
    let (mut ui, root) = scene(Color::WHITE);
    let initial = ui.pump(Duration::ZERO);
    assert!(initial.repainted);
    assert_eq!(
        (initial.stats.layout_passes, initial.stats.draw_commands),
        (1, 1)
    );
    assert_idle(initial, ui.pump(Duration::ZERO));

    ui.tree.set_animation(
        root,
        Some(Animation {
            duration: 0.5,
            curve: Curve::Linear,
            looping: false,
            essential: false,
            tracks: vec![KeyframeTrack {
                property: MotionProperty::Opacity,
                frames: vec![(0.0, UiValue::F64(1.0)), (1.0, UiValue::F64(0.5))],
            }],
        }),
    );
    let step = Duration::from_millis(250);
    let halfway = ui.pump(step);
    assert_eq!(halfway.elapsed, step);
    assert_eq!(ui.tree.style(root).unwrap().opacity, 0.75);
    assert!(halfway.repainted);
    assert_eq!(halfway.stats.layout_passes, 0);
    assert_ne!(
        halfway.stats.draw_list_fingerprint,
        initial.stats.draw_list_fingerprint
    );
    assert_eq!(ui.pump_until_settled(step, 4), Ok(2));

    let settled = ui.pump(Duration::ZERO);
    assert_eq!(settled.elapsed, Duration::from_millis(750));
    assert_eq!(ui.tree.style(root).unwrap().opacity, 0.5);
    assert_ne!(
        settled.stats.draw_list_fingerprint,
        halfway.stats.draw_list_fingerprint
    );
    assert_idle(settled, ui.pump(step));
}

#[test]
fn settling_is_bounded_even_when_looping_motion_leaves_pixels_unchanged() {
    let (mut ui, root) = scene(Color::WHITE);
    let initial = ui.pump(Duration::ZERO);
    ui.tree.set_animation(
        root,
        Some(Animation {
            duration: 1.0,
            curve: Curve::Linear,
            looping: true,
            essential: false,
            tracks: Vec::new(),
        }),
    );
    let step = Duration::from_millis(125);
    let error = ui.pump_until_settled(step, 3).unwrap_err();
    assert!(error.contains("did not settle after 3 frames"));
    let frame = ui.pump(Duration::ZERO);
    assert_eq!(frame.elapsed, step * 3);
    assert_eq!(
        frame.stats.draw_list_fingerprint,
        initial.stats.draw_list_fingerprint
    );
    ui.tree.set_animation(root, None);
    assert_eq!(ui.pump_until_settled(step, 3), Ok(1));
}

#[test]
fn finder_composes_role_label_key_and_test_id_across_public_descendants() {
    let (mut ui, root) = scene(Color::TRANSPARENT);
    let toolbar = child(&mut ui.tree, root, NodeStyle::default());
    ui.tree.set_key(toolbar, "toolbar").unwrap();
    let group = child(&mut ui.tree, toolbar, NodeStyle::default());
    let save = |tree: &mut UiTree, parent, test_id: &str, flags| {
        let id = child(
            tree,
            parent,
            NodeStyle {
                focusable: true,
                ..Default::default()
            },
        );
        tree.set_click_action(id, ActionId(1));
        tree.set_semantics(
            id,
            Some(SemanticsNode {
                label: Some("Save".into()),
                test_id: Some(test_id.into()),
                flags,
                ..Default::default()
            }),
        );
        id
    };
    let primary = save(&mut ui.tree, group, "primary", SemanticsFlags::empty());
    let secondary = save(&mut ui.tree, root, "secondary", SemanticsFlags::empty());
    save(
        &mut ui.tree,
        group,
        "overlay",
        SemanticsFlags::DEBUG_OVERLAY,
    );
    save(&mut ui.tree, group, "secret", SemanticsFlags::SECRET);
    ui.tree.set_focus(Some(primary));
    let frame = ui.pump(Duration::ZERO);

    let snapshot = ui.snapshot();
    assert_eq!(frame.stats.semantics_fingerprint, snapshot.fingerprint());
    assert_eq!(snapshot.focused, Some(primary));
    let saves = || Finder::Role(SemanticsRole::Button).and(Finder::Label("Save"));
    assert_eq!(saves().find(&snapshot), [primary, secondary]);
    assert_eq!(
        saves().within(Finder::Key("toolbar")).find(&snapshot),
        [primary]
    );
    assert_eq!(
        saves().and(Finder::TestId("secondary")).find(&snapshot),
        [secondary]
    );
    assert!(
        Finder::Key("toolbar")
            .within(Finder::Key("toolbar"))
            .find(&snapshot)
            .is_empty()
    );
    assert!(Finder::TestId("overlay").find(&snapshot).is_empty());
    assert!(Finder::TestId("secret").find(&snapshot).is_empty());
    check_a11y_invariants(&snapshot).unwrap();
}

#[test]
fn a11y_invariants_require_an_actionable_label_target_in_the_public_snapshot() {
    let (mut ui, root) = scene(Color::TRANSPARENT);
    let label = child(&mut ui.tree, root, NodeStyle::default());
    let button = child(&mut ui.tree, root, NodeStyle::default());
    ui.tree.set_click_action(button, ActionId(1));
    ui.tree.set_semantics(
        button,
        Some(SemanticsNode {
            labelled_by: Some(label),
            ..Default::default()
        }),
    );
    let label_with_flags = |flags| {
        Some(SemanticsNode {
            label: Some("Open".into()),
            flags,
            ..Default::default()
        })
    };
    ui.tree
        .set_semantics(label, label_with_flags(SemanticsFlags::HIDDEN));
    ui.pump(Duration::ZERO);
    let errors = check_a11y_invariants(&ui.snapshot()).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("invalid labelled_by target"))
    );
    assert!(
        errors
            .iter()
            .any(|error| error.contains("need an accessible label"))
    );

    ui.tree
        .set_semantics(label, label_with_flags(SemanticsFlags::empty()));
    ui.pump(Duration::ZERO);
    check_a11y_invariants(&ui.snapshot()).unwrap();
}

#[test]
fn real_frame_fingerprints_catch_stale_paint_and_allow_semantics_only_updates() {
    let (mut ui, root) = scene(Color::BLACK);
    let initial = ui.pump(Duration::ZERO);
    ui.tree.set_semantics(
        root,
        Some(SemanticsNode {
            label: Some("Updated".into()),
            ..Default::default()
        }),
    );
    let semantics_only = ui.pump(Duration::ZERO);
    assert!(!semantics_only.repainted);
    assert_ne!(
        semantics_only.stats.semantics_fingerprint,
        initial.stats.semantics_fingerprint
    );
    assert_eq!(
        semantics_only.stats.draw_list_fingerprint,
        initial.stats.draw_list_fingerprint
    );
    ui.tree.mark_dirty(root, DirtyFlags::PAINT);
    let reference = ui.pump(Duration::ZERO);
    assert!(reference.repainted);
    check_stale_paint(semantics_only.stats, reference.stats).unwrap();

    ui.tree.set_background(root, Color::WHITE).unwrap();
    let stale = ui.observe_cached_frame();
    assert_eq!(stale.invalidations, 1);
    assert_eq!(
        stale.draw_list_fingerprint,
        semantics_only.stats.draw_list_fingerprint
    );
    let fresh = ui.pump(Duration::ZERO);
    assert!(fresh.repainted);
    assert_eq!(
        fresh.stats.semantics_fingerprint,
        stale.semantics_fingerprint
    );
    assert_eq!(
        fresh.stats.draw_list_fingerprint,
        ui.draw_list().fingerprint()
    );
    assert!(
        check_stale_paint(stale, fresh.stats)
            .unwrap_err()
            .contains("stale paint")
    );
    check_stale_paint(ui.observe_cached_frame(), fresh.stats).unwrap();
    assert_idle(fresh, ui.pump(Duration::ZERO));
}

fn absolute_quad(bounds: Rect, background: Color) -> NodeStyle {
    NodeStyle {
        position: Position::Absolute,
        inset: EdgeInsets {
            left: Some(Length::Px(bounds.x)),
            top: Length::Px(bounds.y),
            ..Default::default()
        },
        width: Length::Px(bounds.width),
        height: Length::Px(bounds.height),
        background,
        ..Default::default()
    }
}

#[test]
fn offscreen_ui_matches_golden() {
    // Integer-aligned, opaque quads exercise draw order and clipping without a font or MSAA.
    let (mut ui, root) = scene(Color::from_linear(0.0625, 0.125, 0.25, 1.0));
    let panel = child(
        &mut ui.tree,
        root,
        NodeStyle {
            clip_children: true,
            ..absolute_quad(
                Rect::new(5.0, 4.0, 18.0, 12.0),
                Color::from_linear(0.75, 0.25, 0.125, 1.0),
            )
        },
    );
    child(
        &mut ui.tree,
        panel,
        absolute_quad(
            Rect::new(11.0, 6.0, 13.0, 10.0),
            Color::from_linear(0.125, 0.75, 0.5, 1.0),
        ),
    );
    ui.pump(Duration::ZERO);
    let image = golden::render_offscreen(ui.draw_list(), SIZE);
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/goldens/offscreen_ui.png");
    golden::match_golden(&fixture, &image, 2).unwrap();
}
