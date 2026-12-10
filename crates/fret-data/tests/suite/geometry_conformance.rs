use std::num::NonZeroU32;

use fret_core::{
    FocusMode, InputEvent, PointerButton, PointerId, UiAction, UiTree,
    layout::ViewportMetrics,
    paint::PaintCache,
    semantics::{SemanticsFlags, SemanticsNode},
    text::{TextEditConfig, TextLayoutCache},
};
use fret_data::{
    DataStore, GpuAdmissionLimits, GpuAdmissionResource, GpuSurfaceBounds, PathPrivacy, SourceSpan,
    ValidationKind,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::{GpuAdmissionBudget, MountedBlueprint, mount_blueprint, patch_blueprint},
};
use fret_render::{DrawCmd, DrawList, Isolation};

#[test]
fn a_clipped_masked_editor_keeps_the_public_sibling_still_and_clickable() {
    for field in [
        r#"text &editor("host-held draft", w: 140px, h: 36px, overflow: .clip, hit: .opaque)"#,
        r#"scroll_view(w: 140px, h: 36px, axis: .both) {
            text &editor("host-held draft", w: 140px, h: 36px, overflow: .clip, hit: .opaque)
        }"#,
    ] {
        let source = format!(
            r#"@fret(1)
action cancel() = "cancel"
export component Main() {{
    row(w: 320px) {{
        {field}
        frame &cancel(w: 90px, h: 36px, hit: .opaque) {{ text("Cancel") }}
    }}
}}
"#
        );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mounted = mount_blueprint(
            &mut tree,
            &mut store,
            parse_blueprint(&source).unwrap(),
            "Main",
            None,
        )
        .unwrap();
        let root = mounted.root();
        let editor = mounted.named_node("editor").unwrap();
        let cancel = mounted.named_node("cancel").unwrap();
        tree.set_click_action(cancel, Some(mounted.host_action("cancel").unwrap()));
        tree.set_control_focus_mode(editor, Some(FocusMode::All));
        tree.set_text_input(
            editor,
            Some(TextEditConfig::default().with(|config| config.multiline = true)),
        );
        tree.node_mut(editor)
            .unwrap()
            .set_semantics(Some(SemanticsNode::default().with(|node| {
                node.flags.insert(SemanticsFlags::SECRET);
            })))
            .unwrap();
        let mut text = TextLayoutCache::new();
        assert_eq!(
            text.register_font_bytes(include_bytes!(
                "../../../../registries/fret-ui-app/fonts/InterVariable.ttf"
            )),
            1
        );
        let mut paint_cache = PaintCache::default();
        let mut draw_list = DrawList::default();
        let input = SurfaceFrameInput::new(root, ViewportMetrics::new([320.0, 120.0]), 1.0, 0.0);
        let mut present =
            |tree: &mut UiTree, store: &mut DataStore, mount: &mut MountedBlueprint| {
                SurfaceFrame {
                    tree,
                    store,
                    text: &mut text,
                    paint_cache: &mut paint_cache,
                    draw_list: &mut draw_list,
                }
                .step(input, [mount], |_| {})
                .unwrap();
            };
        present(&mut tree, &mut store, &mut mounted);
        let before = tree.bounds(cancel).unwrap();
        assert_eq!(before.x, 140.0);
        let point = [
            before.x + before.width * 0.5,
            before.y + before.height * 0.5,
        ];

        let long = "長い e\u{301} draft\n".repeat(40);
        for replacement in ["a", long.as_str(), ""] {
            tree.set_focus(Some(editor));
            let units = tree
                .text_edit(editor)
                .unwrap()
                .draft()
                .encode_utf16()
                .count();
            assert!(tree.set_text_selection_utf16(editor, [0, units]));
            assert!(
                tree.dispatch(
                    root,
                    InputEvent::TextCommit(replacement.into()),
                    Default::default()
                )
                .consumed
            );
            assert_eq!(tree.text_edit(editor).unwrap().draft(), replacement);
            present(&mut tree, &mut store, &mut mounted);
            assert_eq!(tree.text_edit(editor).unwrap().draft(), replacement);
            assert!(tree.semantic_flags(editor).contains(SemanticsFlags::SECRET));
            assert_eq!(tree.clip_axes(editor), [true, true]);
            assert_eq!(tree.bounds(cancel), Some(before));
            assert_eq!(tree.hit_test(root, point), Some(cancel));
            for event in [
                InputEvent::PointerDown {
                    id: PointerId::Mouse,
                    button: PointerButton::Primary,
                    point,
                },
                InputEvent::PointerUp {
                    id: PointerId::Mouse,
                    button: PointerButton::Primary,
                    point,
                },
            ] {
                assert!(tree.dispatch(root, event, Default::default()).consumed);
            }
            let actions: Vec<_> = store
                .publish_frame(&mut tree, [&mut mounted])
                .unwrap()
                .into_actions()
                .collect();
            assert!(
                matches!(actions.as_slice(), [UiAction::Trigger { action, source, payload: None, .. }]
                    if *source == cancel && store.action_interner().resolve(*action) == Some("cancel"))
            );
        }
    }
}

#[test]
fn bounded_secret_text_remains_clipped_after_source_reload() {
    let source = r#"@fret(1)
extern readonly draft: Secret<String> = "draft"
export component Main() {
    row {
        text &private(draft, w: 140px, h: 36px)
        frame &cancel(w: 90px, h: 36px, hit: .opaque)
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let draft = store.path("draft");
    assert!(store.set(draft, "A draft".into()));
    assert!(store.set_privacy(draft, PathPrivacy::Secret));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let private = mount.named_node("private").unwrap();
    let cancel = mount.named_node("cancel").unwrap();
    for width in [140.0, 150.0] {
        if width == 150.0 {
            let updated = parse_blueprint(&source.replace("140px", "150px")).unwrap();
            patch_blueprint(&mut tree, &mut store, &mut mount, updated).unwrap();
        }
        assert_eq!(mount.named_node("private"), Some(private));
        tree.layout(fret_core::layout::LayoutPass::new(ViewportMetrics::new([
            320.0, 120.0,
        ])));
        assert_eq!(tree.clip_axes(private), [true, true]);
        assert!(
            tree.semantic_flags(private)
                .contains(SemanticsFlags::SECRET)
        );
        assert_eq!(tree.bounds(private).unwrap().width, width);
        assert_eq!(
            tree.hit_test(mount.root(), [width + 5.0, 5.0]),
            Some(cancel)
        );
    }
}

#[test]
fn container_correction_draws_the_budgeted_layers_and_blur_in_the_first_frame() {
    let source = r#"@fret(1)
export component Main() {
    col(w: 180px) @container(axis: .inline) {
        frame &panel(w: 80px, h: 64px, bg: #334455, backdrop_blur: 7px) {
            when container.w > 100px { w: 180px }
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let panel = mount.named_node("panel").unwrap();
    let bounds = GpuSurfaceBounds {
        attachment_extent: [500, 500],
        max_scale: 2.0,
        max_samples_per_pixel: NonZeroU32::MIN,
    };
    let limits = GpuAdmissionLimits {
        max_isolated_layers: 1,
        max_nesting_depth: 1,
        max_backdrop_blurs: 1,
        max_blur_radius: 14,
        max_offscreen_megapixels: 4,
        ..Default::default()
    };
    assert_eq!(tree.layout_metrics(panel)[0], 0.0);
    let mut draw_list = DrawList::default();
    let result = SurfaceFrame {
        tree: &mut tree,
        store: &mut store,
        text: &mut TextLayoutCache::new(),
        paint_cache: &mut PaintCache::default(),
        draw_list: &mut draw_list,
    }
    .step(
        SurfaceFrameInput::new(root, ViewportMetrics::new([250.0, 250.0]), 2.0, 0.0),
        [&mut mount],
        |tree| {
            tree.node_mut(panel)
                .unwrap()
                .edit_style(|style| style.isolation = Isolation::Isolate)
                .unwrap()
        },
    )
    .unwrap();
    assert!(result.repainted);
    assert_eq!(tree.layout_metrics(panel)[0], 180.0);
    assert!(draw_list.is_balanced());
    assert!(
        draw_list
            .commands()
            .iter()
            .any(|cmd| matches!(cmd, DrawCmd::PushLayer { .. }))
    );
    assert!(draw_list.commands().iter().any(|cmd| matches!(cmd,
        DrawCmd::BackdropBlur { bounds, radius: 7.0, .. } if bounds.width == 180.0
    )));
    let demand = GpuAdmissionBudget::from_retained_draw_list(&draw_list, bounds).unwrap();
    assert_eq!(
        demand,
        GpuAdmissionBudget {
            isolated_layers: 1,
            nesting_depth: 1,
            backdrop_blurs: 1,
            blur_radius: 14,
            offscreen_samples: 3_250_000,
            ..Default::default()
        }
    );
    let span = SourceSpan::default();
    demand.check(limits, span).unwrap();
    for (resource, smaller) in [
        (
            GpuAdmissionResource::IsolatedLayers,
            GpuAdmissionLimits {
                max_isolated_layers: 0,
                ..limits
            },
        ),
        (
            GpuAdmissionResource::BackdropBlurs,
            GpuAdmissionLimits {
                max_backdrop_blurs: 0,
                ..limits
            },
        ),
        (
            GpuAdmissionResource::BlurRadius,
            GpuAdmissionLimits {
                max_blur_radius: 13,
                ..limits
            },
        ),
        (
            GpuAdmissionResource::OffscreenSamples,
            GpuAdmissionLimits {
                max_offscreen_megapixels: 3,
                ..limits
            },
        ),
    ] {
        let error = demand.check(smaller, span).unwrap_err();
        assert_eq!(error.kind, ValidationKind::GpuLimit(resource));
    }
}
