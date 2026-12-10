use std::num::NonZeroU32;

use fret_core::{
    InputEvent, PointerButton, PointerId, UiAction, UiTree, layout::ViewportMetrics,
    paint::PaintCache, semantics::SemanticsFlags, text::TextLayoutCache,
};
use fret_data::{
    BlueprintDraft, BlueprintError, DataStore, GpuAdmissionResource, GpuSurfaceBounds, MountId,
    SandboxPolicy, ValidationKind,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::{MountOptions, MountedBlueprint, patch_blueprint},
};
use fret_render::{DrawCmd, DrawList};

fn privacy_source(styles: &str, field: &str) -> String {
    format!(
        r#"@fret(1)
extern secret draft: String
action cancel()
{styles}
template Main {{
    row {{ width: 320px;
        {field}
        button("Cancel") {{ key: "cancel"; width: 90px; height: 36px; on click => emit cancel(); }}
    }}
}}"#
    )
}

fn mount(
    tree: &mut UiTree,
    store: &mut DataStore,
    source: &str,
) -> Result<MountedBlueprint, BlueprintError> {
    parse_blueprint(source)?
        .compile(&[])?
        .mount(tree, store, "Main", MountOptions::default())
}

#[test]
fn a_clipped_masked_editor_keeps_the_public_sibling_still_and_clickable() {
    for field in [
        r#"text_input { key: "editor"; value: draft; secret: true; multiline: true;
                       width: 140px; height: 36px; flex-shrink: 0; clip-children: true; }"#,
        r#"box { width: 140px; height: 36px; flex-shrink: 0; scroll-axis: "both";
            text_input { key: "editor"; value: draft; secret: true; multiline: true; }
        }"#,
    ] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let draft = store.path("draft");
        assert!(store.set(draft, "host-held draft".into()));
        let mut mounted = mount(&mut tree, &mut store, &privacy_source("", field)).unwrap();
        let root = mounted.root();
        let editor = tree.find_by_key(root, "editor").unwrap();
        let cancel = tree.find_by_key(root, "cancel").unwrap();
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

        let long = "長い e\u{301} secret draft\n".repeat(40);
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
fn an_unproved_extent_or_private_route_still_rejects_the_public_effect() {
    let cases = [
        (
            "",
            r#"text_input { value: draft; secret: true; clip-children: true; }"#,
        ),
        (
            "",
            r#"text_input { value: draft; secret: true; width: 140px; height: 36px; flex-shrink: 0; }"#,
        ),
        (
            "",
            r#"box { width: 140px; height: 36px; flex-shrink: 0; clip-children: true;
                  text_input { value: draft; secret: true; disabled: draft == ""; }
              }"#,
        ),
        (
            "",
            r#"box { width: 140px; height: 36px; flex-shrink: 0; clip-children: true;
                  box { layer: "persistent"; text_input { value: draft; secret: true; } }
              }"#,
        ),
        (
            r#"style (.contained) { clip-children: true; :focus { clip-children: false; } }"#,
            r#"text_input { class: "contained"; value: draft; secret: true;
                        width: 140px; height: 36px; flex-shrink: 0; }"#,
        ),
    ];
    for (styles, field) in cases {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let draft = store.path("draft");
        assert!(store.set(draft, "a draft".into()));
        let error = mount(&mut tree, &mut store, &privacy_source(styles, field)).unwrap_err();
        assert!(
            error
                .message
                .contains("secret expression controls observable layout"),
            "{error}"
        );
        assert!(tree.is_empty());
    }
}

#[test]
fn containment_requires_proof_of_future_geometry_style_dependencies() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let draft = store.path("draft");
    let alternate = store.path("alternate");
    assert!(store.set(draft, "a draft".into()));
    assert!(store.set(alternate, false.into()));
    let source = privacy_source(
        r#"extern alternate: Bool
        style (.alternate) { margin-left: draft == "" ? 0px : 10px; }"#,
        r#"text_input { class: alternate ? "alternate" : "contained"; value: draft;
                       secret: true; width: 140px; height: 36px; flex-shrink: 0;
                       clip-children: true; }"#,
    );
    let error = mount(&mut tree, &mut store, &source).unwrap_err();
    assert!(
        error
            .message
            .contains("secret expression controls observable layout"),
        "{error}"
    );
    assert!(tree.is_empty());
}

#[test]
fn stylesheet_reload_cannot_remove_a_live_privacy_boundary() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let draft = store.path("draft");
    assert!(store.set(draft, "a draft".into()));
    let source = privacy_source(
        r#"style (.contained) { clip-children: true; }"#,
        r#"text_input { key: "editor"; class: "contained"; value: draft; secret: true;
                       width: 140px; height: 36px; flex-shrink: 0; }"#,
    );
    let mut mounted = mount(&mut tree, &mut store, &source).unwrap();
    let editor = tree.find_by_key(mounted.root(), "editor").unwrap();
    assert_eq!(tree.clip_axes(editor), [true, true]);
    let replacement =
        parse_blueprint(&source.replace("clip-children: true", "clip-children: false")).unwrap();
    let error = patch_blueprint(&mut tree, &mut store, &mut mounted, replacement).unwrap_err();
    assert!(
        error
            .message
            .contains("secret expression controls observable layout"),
        "{error}"
    );
    assert_eq!(tree.find_by_key(mounted.root(), "editor"), Some(editor));
    assert_eq!(tree.clip_axes(editor), [true, true]);
}

#[test]
fn container_correction_draws_only_pre_admitted_layers_and_blur_in_the_first_frame() {
    let source = r#"@fret(1)
template Main {
    box @container(axis: inline) {
        key: "panel"; width: 180px; height: 64px; bg: #345;
        isolate-layer: $(self.width) > 100px;
        opacity: $(self.width) > 100px ? 1 : 0;
        backdrop-blur: $(self.width) > 100px ? 7px : 0px;
    }
}"#;
    let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
    let namespace = MountId("mod.geometry".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    let bounds = GpuSurfaceBounds {
        attachment_extent: [500, 500],
        max_scale: 2.0,
        max_samples_per_pixel: NonZeroU32::MIN,
    };
    policy.gpu_surface = Some(bounds);
    policy.limits.gpu.max_isolated_layers = 1;
    policy.limits.gpu.max_nesting_depth = 1;
    policy.limits.gpu.max_backdrop_blurs = 1;
    policy.limits.gpu.max_blur_radius = 14;
    policy.limits.gpu.max_offscreen_megapixels = 4;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let limits = policy.limits.gpu;
    for (resource, smaller) in [
        (
            GpuAdmissionResource::IsolatedLayers,
            fret_data::GpuAdmissionLimits {
                max_isolated_layers: 0,
                ..limits
            },
        ),
        (
            GpuAdmissionResource::BackdropBlurs,
            fret_data::GpuAdmissionLimits {
                max_backdrop_blurs: 0,
                ..limits
            },
        ),
        (
            GpuAdmissionResource::BlurRadius,
            fret_data::GpuAdmissionLimits {
                max_blur_radius: 13,
                ..limits
            },
        ),
        (
            GpuAdmissionResource::OffscreenSamples,
            fret_data::GpuAdmissionLimits {
                max_offscreen_megapixels: 3,
                ..limits
            },
        ),
    ] {
        policy.limits.gpu = smaller;
        let errors = draft
            .mount(
                &mut tree,
                &mut store,
                "Main",
                Some(namespace.clone()),
                &policy,
            )
            .unwrap_err();
        assert_eq!(errors[0].kind, ValidationKind::GpuLimit(resource));
        assert!(tree.is_empty());
    }

    policy.limits.gpu = limits;
    let mut mounted = draft
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let root = mounted.root();
    let panel = tree.find_by_key(root, "panel").unwrap();
    assert_eq!(tree.layout_metrics(panel)[0], 0.0);
    assert_eq!(tree.style(panel).unwrap().opacity, 0.0);
    assert_eq!(tree.style(panel).unwrap().backdrop_blur, 0.0);
    let reserved = mounted.gpu_admission_budget();
    assert_eq!(reserved.isolated_layers, 1);
    assert_eq!(reserved.backdrop_blurs, 1);
    assert_eq!(reserved.blur_radius, 14);
    assert_eq!(reserved.offscreen_samples, 3_250_000);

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
        [&mut mounted],
        |_| {},
    )
    .unwrap();
    assert!(result.repainted);
    assert_eq!(tree.layout_metrics(panel)[0], 180.0);
    assert_eq!(tree.style(panel).unwrap().opacity, 1.0);
    assert!(
        draw_list
            .commands()
            .iter()
            .any(|cmd| matches!(cmd, DrawCmd::PushLayer { .. }))
    );
    assert!(
        draw_list
            .commands()
            .iter()
            .any(|cmd| matches!(cmd, DrawCmd::BackdropBlur { radius, .. } if *radius == 7.0))
    );
    assert_eq!(
        fret_data::patch::GpuAdmissionBudget::from_retained_draw_list(&draw_list, bounds).unwrap(),
        reserved
    );
}
