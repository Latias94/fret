#![cfg(not(target_arch = "wasm32"))]

#[path = "support/golden.rs"]
mod golden;
#[path = "support/headless.rs"]
mod harness;

use std::{path::Path, time::Duration};

use fret_core::{
    ActionId, ChangeSource, DirtyFlags, NodeId, NodeKind, NodeStyle, UiAction, UiTree, UiValue,
    behaviors::{Animation, KeyframeTrack, MotionProperty},
    input::{DragKindId, DragPayload, DropTarget, DropZone},
    layout::{EdgeInsets, Length, Position},
    semantics::{SemanticsFlags, SemanticsNode, SemanticsRole},
    text::TextStyle,
};
use fret_render::{Color, Corners, Rect};
use harness::{Finder, Headless, assert_idle, check_a11y_invariants, check_stale_paint};

const SIZE: [u32; 2] = [112, 64];

fn scene(background: Color) -> (Headless, NodeId) {
    let mut tree = UiTree::new();
    let [width, height] = SIZE.map(|n| n as f32);
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(width);
            style.height = Length::Px(height);
            style.background = background;
        }),
    );
    (Headless::new(tree, root, (width, height)), root)
}

fn child(tree: &mut UiTree, parent: NodeId, style: NodeStyle) -> NodeId {
    let id = tree.spawn(NodeKind::Box, style);
    tree.append_child(parent, id).unwrap();
    id
}

fn absolute_style(bounds: Rect, background: Color) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.position = Position::Absolute;
        style.inset = EdgeInsets {
            left: Some(Length::Px(bounds.x)),
            top: Length::Px(bounds.y),
            ..Default::default()
        };
        style.width = Length::Px(bounds.width);
        style.height = Length::Px(bounds.height);
        style.background = background;
    })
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
            fill: fret_core::behaviors::AnimationFill::Forwards,
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::Opacity,
                    vec![(0.0, UiValue::F64(1.0)), (1.0, UiValue::F64(0.5))],
                )
                .unwrap(),
            ],
            ..Animation::default()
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
            iterations: fret_core::behaviors::AnimationIterations::Infinite,
            ..Animation::default()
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
    ui.tree
        .node_mut(toolbar)
        .and_then(|mut node| node.set_key("toolbar"))
        .unwrap();
    let group = child(&mut ui.tree, toolbar, NodeStyle::default());
    let save = |tree: &mut UiTree, parent, test_id: &str, flags| {
        let id = child(
            tree,
            parent,
            NodeStyle::default().with(|style| {
                style.focus_mode = fret_core::FocusMode::All;
            }),
        );
        tree.set_click_action(id, Some(ActionId(1)));
        tree.node_mut(id)
            .and_then(|mut node| {
                node.set_semantics(Some(SemanticsNode::default().with(|node| {
                    node.label = Some("Save".into());
                    node.test_id = Some(test_id.into());
                    node.flags = flags;
                })))
            })
            .unwrap();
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
fn click_accepts_descendant_hits_and_reports_an_occluding_sibling() {
    let (mut ui, root) = scene(Color::TRANSPARENT);
    let bounds = Rect::new(8.0, 8.0, 20.0, 16.0);
    let button = child(&mut ui.tree, root, absolute_style(bounds, Color::WHITE));
    ui.tree
        .node_mut(button)
        .and_then(|mut node| node.set_key("button"))
        .unwrap();
    ui.tree.set_click_action(button, Some(ActionId(1)));
    let face = child(
        &mut ui.tree,
        button,
        absolute_style(Rect::new(4.0, 3.0, 12.0, 10.0), Color::BLACK),
    );
    ui.pump(Duration::ZERO);
    assert_eq!(ui.tree.hit_test(root, [18.0, 16.0]), Some(face));

    let finder = Finder::Key("button");
    let assert_trigger = |actions: Vec<UiAction>, expected_source, expected_action| {
        assert!(matches!(actions.as_slice(), [UiAction::Trigger {
            payload: None, source, action: ActionId(action), source_kind: ChangeSource::Mouse, ..
        }] if (*source, *action) == (expected_source, expected_action)));
    };
    ui.click(&finder, true).unwrap();
    assert_trigger(ui.tree.drain_actions().collect::<Vec<_>>(), button, 1);

    let cover = child(&mut ui.tree, root, absolute_style(bounds, Color::BLACK));
    ui.tree.set_click_action(cover, Some(ActionId(2)));
    ui.pump(Duration::ZERO);
    let miss = ui.click(&finder, true).unwrap_err();
    assert!(miss.contains(&format!("missed at [18.0, 16.0], hit Some({cover:?})")));
    assert_eq!(ui.observe_cached_frame().input_events, 0);

    ui.click(&finder, false).unwrap();
    assert_trigger(ui.tree.drain_actions().collect::<Vec<_>>(), cover, 2);
}

#[test]
fn click_requires_one_match_and_checks_the_viewport() {
    let (mut ui, root) = scene(Color::TRANSPARENT);
    let x = SIZE[0] as f32 + 4.0;
    let outside = child(
        &mut ui.tree,
        root,
        absolute_style(Rect::new(x, 8.0, 8.0, 8.0), Color::BLACK),
    );
    ui.tree
        .node_mut(outside)
        .and_then(|mut node| node.set_key("outside"))
        .unwrap();
    ui.pump(Duration::ZERO);
    assert_eq!(ui.tree.hit_test(root, [x + 4.0, 12.0]), Some(outside));
    for (finder, message) in [
        (Finder::Key("missing"), "found 0"),
        (Finder::Role(SemanticsRole::Box), "found 2"),
        (Finder::Key("outside"), "outside the viewport"),
    ] {
        assert!(ui.click(&finder, true).unwrap_err().contains(message));
    }
    assert_eq!(ui.observe_cached_frame().input_events, 0);
}

#[test]
fn drag_reports_a_clipped_start_and_dispatches_a_real_drop() {
    let (mut ui, root) = scene(Color::TRANSPARENT);
    let clip = child(
        &mut ui.tree,
        root,
        absolute_style(Rect::new(4.0, 6.0, 8.0, 16.0), Color::TRANSPARENT).with(|style| {
            style.clip_children = true;
        }),
    );
    let source = child(
        &mut ui.tree,
        clip,
        absolute_style(Rect::new(0.0, 0.0, 20.0, 16.0), Color::WHITE),
    );
    let target = child(
        &mut ui.tree,
        root,
        absolute_style(Rect::new(42.0, 6.0, 20.0, 16.0), Color::BLACK),
    );
    ui.tree
        .node_mut(source)
        .and_then(|mut node| node.set_key("source"))
        .unwrap();
    let payload = DragPayload::new(DragKindId(7), 42);
    ui.tree.set_drag_source(source, Some(payload.clone()));
    ui.tree.set_drop_target(
        target,
        Some(DropTarget {
            accepts: [payload.kind].into_iter().collect(),
            zones: Default::default(),
            allow_ui_descendant: false,
        }),
    );
    let finder = Finder::Key("source");
    let delta = [38.0, 0.0];
    ui.pump(Duration::ZERO);
    assert!(
        ui.drag(&finder, delta, true)
            .unwrap_err()
            .contains("missed")
    );
    assert_eq!(ui.observe_cached_frame().input_events, 0);

    ui.tree
        .node_mut(clip)
        .and_then(|mut node| node.edit_style(|style| style.clip_children = false))
        .unwrap();
    ui.pump(Duration::ZERO);
    ui.drag(&finder, delta, true).unwrap();
    let surface = ui.tree.surface_origin(root);
    assert_eq!(
        ui.tree.drain_actions().collect::<Vec<_>>(),
        [
            UiAction::DragDrop {
                source: Some(source),
                target,
                payload: payload.clone(),
                zone: DropZone::Inside,
                source_kind: ChangeSource::Mouse,
                surface,
            },
            UiAction::DragEnd {
                source,
                payload,
                source_kind: ChangeSource::Mouse,
                surface,
                destination: fret_core::DropDestination {
                    surface,
                    target,
                    target_identity: ui.tree.semantics_id(target),
                    zone: DropZone::Inside
                },
            }
        ]
    );
}

#[test]
fn a11y_invariants_require_an_actionable_label_target_in_the_public_snapshot() {
    let (mut ui, root) = scene(Color::TRANSPARENT);
    let label = child(&mut ui.tree, root, NodeStyle::default());
    let button = child(&mut ui.tree, root, NodeStyle::default());
    ui.tree.set_click_action(button, Some(ActionId(1)));
    ui.tree
        .node_mut(button)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.labelled_by = Some(label);
            })))
        })
        .unwrap();
    let label_with_flags = |flags| {
        Some(SemanticsNode::default().with(|node| {
            node.label = Some("Open".into());
            node.flags = flags;
        }))
    };
    ui.tree
        .node_mut(label)
        .and_then(|mut node| node.set_semantics(label_with_flags(SemanticsFlags::HIDDEN)))
        .unwrap();
    ui.pump(Duration::ZERO);
    let mut snapshot = ui.snapshot();
    assert!(!snapshot.nodes.iter().any(|node| node.id == label));
    let owner = snapshot
        .nodes
        .iter()
        .position(|node| node.id == button)
        .unwrap();
    assert_eq!(snapshot.nodes[owner].semantics.labelled_by, None);
    let errors = check_a11y_invariants(&snapshot).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("need an accessible label"))
    );
    snapshot.nodes[owner].semantics.labelled_by = Some(label);
    assert!(
        check_a11y_invariants(&snapshot)
            .unwrap_err()
            .iter()
            .any(|error| { error.contains("invalid labelled_by target") })
    );

    ui.tree
        .node_mut(label)
        .and_then(|mut node| node.set_semantics(label_with_flags(SemanticsFlags::empty())))
        .unwrap();
    ui.pump(Duration::ZERO);
    let snapshot = ui.snapshot();
    let exposed = snapshot
        .nodes
        .iter()
        .find(|node| node.id == button)
        .unwrap();
    assert_eq!(exposed.semantics.labelled_by, Some(label));
    check_a11y_invariants(&snapshot).unwrap();
}

#[test]
fn a11y_invariants_detect_each_unredacted_secret_field_and_edit_action() {
    use fret_core::{
        observe::SnapshotNode,
        semantics::{SemanticsActions as A, SemanticsNumeric},
    };

    let (mut ui, root) = scene(Color::TRANSPARENT);
    let secret = child(
        &mut ui.tree,
        root,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    ui.tree
        .node_mut(secret)
        .and_then(|mut node| node.set_key("private key"))
        .unwrap();
    ui.tree.set_click_action(secret, Some(ActionId(1)));
    ui.tree
        .node_mut(secret)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.flags = SemanticsFlags::SECRET;
                node.value = Some("private value".into());
                node.actions = A::SET_VALUE;
            })))
        })
        .unwrap();
    ui.tree.set_focus(Some(secret));
    ui.pump(Duration::ZERO);

    let snapshot = ui.snapshot();
    check_a11y_invariants(&snapshot).unwrap();
    let index = snapshot
        .nodes
        .iter()
        .position(|node| node.id == secret)
        .unwrap();
    assert!(
        snapshot.nodes[index]
            .semantics
            .actions
            .contains(A::FOCUS | A::ACTIVATE)
    );
    let leaks: &[fn(&mut SnapshotNode)] = &[
        |node| node.key = Some("private key".into()),
        |node| node.semantics.label = Some("private label".into()),
        |node| node.semantics.value = Some("private value".into()),
        |node| node.semantics.description = Some("private description".into()),
        |node| node.semantics.test_id = Some("private test id".into()),
        |node| node.semantics.labelled_by = node.parent,
        |node| {
            node.semantics.numeric = Some(SemanticsNumeric {
                value: 1.0,
                min: 0.0,
                max: 2.0,
                step: 1.0,
            })
        },
        |node| node.semantics.actions.insert(A::EDIT_TEXT),
        |node| node.semantics.actions.insert(A::SET_VALUE),
        |node| node.semantics.actions.insert(A::INCREMENT),
        |node| node.semantics.actions.insert(A::DECREMENT),
    ];
    for leak in leaks {
        let mut leaked = snapshot.clone();
        leak(&mut leaked.nodes[index]);
        assert_eq!(
            check_a11y_invariants(&leaked).unwrap_err(),
            [format!("{secret:?} exposes unredacted SECRET semantics")]
        );
    }
}

#[test]
fn real_frame_fingerprints_catch_stale_paint_and_allow_semantics_only_updates() {
    let (mut ui, root) = scene(Color::BLACK);
    let initial = ui.pump(Duration::ZERO);
    ui.tree
        .node_mut(root)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.label = Some("Updated".into());
            })))
        })
        .unwrap();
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

    ui.tree
        .node_mut(root)
        .and_then(|mut node| node.set_background(Color::WHITE))
        .unwrap();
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

#[test]
fn offscreen_ui_matches_golden() {
    let (mut ui, root) = scene(Color::from_linear(0.0625, 0.125, 0.25, 1.0));
    let panel = child(
        &mut ui.tree,
        root,
        absolute_style(
            Rect::new(8.0, 6.0, 94.0, 52.0),
            Color::from_srgb8(31, 45, 76, 255),
        )
        .with(|style| {
            style.clip_children = true;
            style.border_width = 2.0;
            style.border_color = Color::from_srgb8(129, 160, 219, 255);
            style.corners = Corners {
                top_left: 8.0,
                top_right: 12.0,
                bottom_right: 6.0,
                bottom_left: 10.0,
            };
        }),
    );
    child(
        &mut ui.tree,
        panel,
        absolute_style(
            Rect::new(76.0, 21.0, 23.0, 14.0),
            Color::from_srgb8(66, 181, 157, 176),
        )
        .with(|style| {
            style.corners = Corners::all(4.0);
        }),
    );
    for (label, family, bounds, size, color) in [
        (
            "Fret UI",
            "sans-serif",
            Rect::new(10.0, 6.0, 68.0, 25.0),
            18.0,
            Color::WHITE,
        ),
        (
            "X X",
            "monospace",
            Rect::new(10.0, 33.0, 32.0, 14.0),
            10.0,
            Color::from_srgb8(118, 214, 196, 255),
        ),
    ] {
        let text = ui.tree.spawn(
            NodeKind::Text(label.into()),
            absolute_style(bounds, Color::TRANSPARENT).with(|style| {
                style.text_color = color;
            }),
        );
        ui.tree.append_child(panel, text).unwrap();
        ui.tree
            .node_mut(text)
            .and_then(|mut node| {
                node.set_text_style(Some(TextStyle::default().with(|style| {
                    style.font_family = family.into();
                    style.font_size = Length::Px(size);
                    style.wrap = false;
                })))
            })
            .unwrap();
    }
    ui.pump(Duration::ZERO);
    for (family, bytes) in [
        ("Noto Sans", ttf_noto_sans::REGULAR),
        ("Ahem", font_test_data::AHEM),
    ] {
        assert!(
            ui.draw_list().glyphs().iter().any(|glyph| {
                ui.font(glyph.key.font_id)
                    .is_some_and(|font| font.face.data.data() == bytes)
            }),
            "expected shaped glyphs from bundled {family}"
        );
    }
    let image = golden::render_offscreen(ui.draw_list(), SIZE, |id| ui.font(id));
    let corner = image.pixel(0, 0).unwrap();
    assert!(
        corner
            .into_iter()
            .zip([71, 99, 137, 255])
            .all(|(a, b)| a.abs_diff(b) <= 2),
        "expected sRGB background, got {corner:?}"
    );
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/goldens/offscreen_ui.png");
    golden::match_golden(
        &fixture,
        &image,
        golden::GoldenTolerance {
            max_channel_delta: 2,
            max_diff_percent: 0.25,
        },
    )
    .unwrap();
}
