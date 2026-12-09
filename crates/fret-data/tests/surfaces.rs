use fret_core::layout::{FlexDirection, LayoutPass, RootSizing, ViewportMetrics};
use fret_core::text::TextLayoutCache;
use fret_core::{NodeKind, UiScalePolicy, UiScaleSnap, UiTree};
use fret_data::frame::SurfaceFrameInput;
use fret_data::{
    Breakpoints, ColorScheme, DataStore, SurfaceEnvironment, UiValue, parse_blueprint,
    patch::{EnvironmentScope, MountOptions},
};
use fret_render::Color;

#[test]
fn reduced_motion_is_scoped_per_surface_and_uses_tree_fallback() {
    let program = parse_blueprint(
        r#"
@fret(1)

template Main {
    text {
        value: f"motion={$(env.reduced-motion) ? "true" : "false"}"
    }
    text {
        value: "constant"
    }
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut first = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let mut second = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new([400.0, 300.0]), 1.0, 1.0);
    environment.reduced_motion = Some(true);
    store.set_surface_environment(&tree, first.root(), environment);
    environment.reduced_motion = Some(false);
    store.set_surface_environment(&tree, second.root(), environment);
    assert_eq!(
        first
            .flush(&mut tree, &mut store)
            .unwrap()
            .bindings_evaluated,
        1
    );
    assert_eq!(
        second
            .flush(&mut tree, &mut store)
            .unwrap()
            .bindings_evaluated,
        0
    );
    assert_eq!(
        tree.kind(tree.children(first.root())[0]),
        Some(&NodeKind::Text("motion=true".into()))
    );
    assert_eq!(
        tree.kind(tree.children(second.root())[0]),
        Some(&NodeKind::Text("motion=false".into()))
    );
    tree.set_reduced_motion(true);
    store.set_surface_metrics(
        &tree,
        second.root(),
        SurfaceEnvironment::new(ViewportMetrics::new([500.0, 300.0]), 1.0, 1.0),
    );
    assert_eq!(
        second
            .flush(&mut tree, &mut store)
            .unwrap()
            .bindings_evaluated,
        0
    );
    environment.reduced_motion = None;
    store.set_surface_environment(&tree, second.root(), environment);
    assert_eq!(
        second
            .flush(&mut tree, &mut store)
            .unwrap()
            .bindings_evaluated,
        1
    );
    assert_eq!(
        tree.kind(tree.children(second.root())[0]),
        Some(&NodeKind::Text("motion=true".into()))
    );
}

#[test]
fn default_breakpoint_boundaries_update_the_authored_binding() {
    let program = parse_blueprint(
        r#"@fret(1)
template Main { text { value: $(env.bp) } }"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let root = mount.root();
    let label = tree.children(root)[0];

    for (width, expected) in [
        (639.0, "sm"),
        (640.0, "md"),
        (1023.0, "md"),
        (1024.0, "lg"),
        (1279.0, "lg"),
        (1280.0, "xl"),
    ] {
        let viewport = ViewportMetrics::new([width, 200.0]);
        SurfaceFrameInput::new(root, viewport, 1.0, 0.0).publish_metrics(&tree, &mut store);
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            tree.kind(label),
            Some(&NodeKind::Text(expected.into())),
            "{width}"
        );
    }
}

#[test]
fn frame_metrics_preserve_custom_breakpoints_on_each_surface() {
    let program = parse_blueprint(
        r#"@fret(1)
template Main { text { value: $(env.bp) } }"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let viewport = ViewportMetrics::new([600.0, 240.0]);
    let environment = SurfaceEnvironment::new(viewport, 1.0, 1.0);
    let breakpoints = Breakpoints {
        sm: 160.0,
        md: 320.0,
        lg: 480.0,
        xl: 600.0,
    };
    let [mut standard, mut custom] =
        [environment, environment.with_breakpoints(breakpoints)].map(|environment| {
            program
                .mount(
                    &mut tree,
                    &mut store,
                    "Main",
                    MountOptions {
                        environment: EnvironmentScope::Initial(environment),
                        ..Default::default()
                    },
                )
                .unwrap()
        });
    let custom_root = custom.root();
    let custom_label = tree.children(custom_root)[0];
    let standard_label = tree.children(standard.root())[0];
    assert_eq!(tree.kind(custom_label), Some(&NodeKind::Text("xl".into())));

    for (width, expected) in [
        (159.0, "sm"),
        (319.0, "sm"),
        (320.0, "md"),
        (479.0, "md"),
        (480.0, "lg"),
        (600.0, "xl"),
    ] {
        let viewport = ViewportMetrics::new([width, 240.0]);
        for root in [custom_root, standard.root()] {
            SurfaceFrameInput::new(root, viewport, 1.0, 0.0).publish_metrics(&tree, &mut store);
        }
        custom.flush(&mut tree, &mut store).unwrap();
        standard.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            tree.kind(custom_label),
            Some(&NodeKind::Text(expected.into()))
        );
        assert_eq!(
            tree.kind(standard_label),
            Some(&NodeKind::Text("sm".into()))
        );
    }

    let breakpoint_path = store
        .surface_environment_path(tree.id(), custom_root, "$env.bp")
        .unwrap();
    assert!(store.set(breakpoint_path, "sm".into()));
    SurfaceFrameInput::new(custom_root, viewport, 1.0, 0.0).publish_metrics(&tree, &mut store);
    custom.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(custom_label), Some(&NodeKind::Text("xl".into())));

    store.set_surface_environment(&tree, custom_root, environment);
    custom.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(custom_label), Some(&NodeKind::Text("sm".into())));
}

#[test]
fn reverse_flush_of_surfaces_sharing_a_tree_and_store_keeps_each_environment() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        theme light @theme(palette: "light") {
            @tokens {
                marker: #ffffff
            }
        }
        theme dark @theme(palette: "dark") {
            @tokens {
                marker: #101010
            }
        }
        template Surface {
            box {
                width: 100vw
                height: 24px
                bg: $(marker)
            }
            box {
                width: $(env.vw)
                height: $(env.safe-top)
            }
            if ($(env.bp) == "sm") {
                box {
                    key: "compact"
                    width: 2px
                    height: 2px
                }
            }
            if ($(env.high-contrast) == true) {
                box {
                    key: "contrast"
                    width: 3px
                    height: 3px
                }
            }
        }
    "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut one = source
        .mount(&mut tree, &mut store, "Surface", Default::default())
        .unwrap();
    let mut two = source
        .mount(&mut tree, &mut store, "Surface", Default::default())
        .unwrap();
    for root in [one.root(), two.root()] {
        tree.node_mut(root)
            .unwrap()
            .edit_style(|style| {
                style.flex_direction = fret_core::layout::FlexDirection::Column;
            })
            .unwrap();
    }
    let configs = [
        (
            one.root(),
            [400.0, 210.0],
            1.0,
            4.0,
            ColorScheme::Light,
            false,
            "sm",
            Color::WHITE,
        ),
        (
            two.root(),
            [1600.0, 900.0],
            2.0,
            16.0,
            ColorScheme::Dark,
            true,
            "md",
            Color::from_srgb8(16, 16, 16, 255),
        ),
    ];
    let mut text = TextLayoutCache::new();
    for &(root, extent, dpi, inset, scheme, contrast, _, _) in &configs {
        let safe = fret_core::layout::Edges {
            top: inset,
            ..Default::default()
        };
        let mapping =
            UiScalePolicy::NativeDpi.resolve(extent, dpi, 1.0, UiScaleSnap::Continuous, safe);
        let mut environment = SurfaceEnvironment::for_mapping(mapping);
        environment.color_scheme = Some(scheme);
        environment.high_contrast = contrast;
        store.set_surface_environment(&tree, root, environment);
        let revision = store.value_revision();
        store.set_surface_environment(&tree, root, environment);
        assert_eq!(store.value_revision(), revision);
        let input = SurfaceFrameInput::new(root, mapping.into(), dpi, 0.0).with_mapping(mapping);
        input.layout(&mut tree, &mut text);
    }
    two.flush(&mut tree, &mut store).unwrap();
    one.flush(&mut tree, &mut store).unwrap();
    for &(root, extent, dpi, inset, scheme, contrast, breakpoint, color) in &configs {
        let mapping = tree.surface_mapping(root).unwrap();
        let width = extent[0] / dpi;
        let top = inset / dpi;
        assert_eq!(mapping.logical_size()[0], width);
        SurfaceFrameInput::new(root, mapping.into(), dpi, 0.0)
            .with_mapping(mapping)
            .layout(&mut tree, &mut text);
        let children = tree.children(root);
        assert_eq!(children.len(), 3);
        assert_eq!(
            tree.key(children[2]),
            Some(if contrast { "contrast" } else { "compact" })
        );
        assert_eq!(tree.bounds(children[0]).unwrap().width, width);
        assert_eq!(tree.bounds(children[1]).unwrap().width, width);
        assert_eq!(tree.bounds(children[1]).unwrap().height, top);
        assert_eq!(tree.style(children[0]).unwrap().background, color);
        for (key, value) in [
            ("$env.vw", UiValue::F64(width.into())),
            ("$env.bp", breakpoint.into()),
            ("$env.safe-area", UiValue::Vec4([top, 0.0, 0.0, 0.0])),
            (
                "$env.color-scheme",
                if scheme == ColorScheme::Light {
                    "light"
                } else {
                    "dark"
                }
                .into(),
            ),
            ("$env.high-contrast", UiValue::Bool(contrast)),
            ("$env.dpi", UiValue::F64(dpi.into())),
            ("$env.scale", UiValue::F64(dpi.into())),
        ] {
            let path = store
                .surface_environment_path(tree.id(), root, key)
                .unwrap();
            assert_eq!(store.get(path), Some(&value), "{key}");
        }
    }
    assert_ne!(
        store.surface_environment_path(tree.id(), one.root(), "$env.vw"),
        store.surface_environment_path(tree.id(), two.root(), "$env.vw")
    );
}

#[test]
fn environment_is_available_to_initial_state_and_retires_with_the_surface() {
    let program = parse_blueprint(
        r#"
        @fret(1)

        state initial: Value = $(env.vw)
        template Content {
            if ($(env.vw) > 0) {
                box &present {
                    width: initial
                }
            }
        }
    "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let environment = SurfaceEnvironment::new(ViewportMetrics::new([400.0, 250.0]), 1.0, 1.0);
    let mut owner = program
        .mount(
            &mut tree,
            &mut store,
            "Content",
            MountOptions {
                environment: EnvironmentScope::Initial(environment),
                ..Default::default()
            },
        )
        .unwrap();
    let root = owner.root();
    let path = store
        .surface_environment_path(tree.id(), root, "$env.vw")
        .unwrap();
    let mut sibling = program
        .mount(
            &mut tree,
            &mut store,
            "Content",
            MountOptions {
                environment: EnvironmentScope::Shared(root),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(sibling.presenting_surface(), root);
    let node = tree.children(sibling.root())[0];
    assert_eq!(
        sibling.active_prop(&store, node, "width"),
        Some(UiValue::Length(fret_core::layout::Length::Px(400.0)))
    );
    owner.unmount(&mut tree, &mut store);
    assert!(sibling.flush(&mut tree, &mut store).is_err());
    assert_eq!(store.get(path), None);

    let independent = program
        .mount(
            &mut tree,
            &mut store,
            "Content",
            MountOptions {
                environment: EnvironmentScope::Initial(environment),
                ..Default::default()
            },
        )
        .unwrap();
    let other = independent.root();
    let path = store
        .surface_environment_path(tree.id(), other, "$env.vw")
        .unwrap();
    assert!(tree.remove_subtree(other));
    drop(independent);
    store.flush(&mut tree);
    assert_eq!(store.get(path), None);
    assert_eq!(
        store.surface_environment_path(tree.id(), other, "$env.vw"),
        None
    );
}

#[test]
fn world_glyph_density_leaves_the_environment_unchanged() {
    use fret_core::{NodeKind, NodeStyle};
    use fret_render::UiSurface;
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut store = DataStore::new();
    let viewport = ViewportMetrics::new([480.0, 240.0]);
    let input = |raster_scale| {
        SurfaceFrameInput::new(root, viewport, raster_scale, 0.0).for_surface(
            UiSurface::WorldSpace3D {
                width: 480.0,
                height: 240.0,
                pixels_per_unit: 100.0,
                raster_scale,
                model_matrix: [[0.0; 4]; 4],
            },
        )
    };
    input(1.0).publish_metrics(&tree, &mut store);
    let revision = store.value_revision();
    input(2.0).publish_metrics(&tree, &mut store);
    assert_eq!(store.value_revision(), revision);
    for name in ["$env.dpi", "$env.scale"] {
        let path = store
            .surface_environment_path(tree.id(), root, name)
            .unwrap();
        assert_eq!(store.get(path), Some(&UiValue::F64(1.0)));
    }
}

#[test]
fn finish_reuses_custom_leaf_measurement_during_container_correction() {
    use fret_core::{
        NodeId,
        layout::{AvailableSpace, Size},
        paint::{PaintCache, PaintOverlay, PaintOverlayContext},
        text::ResolvedTextStyle,
    };
    use fret_data::frame::SurfaceFrame;
    use fret_render::{DrawList, Rect};

    struct Overlay {
        leaf: NodeId,
        painted: Option<Rect>,
    }

    impl PaintOverlay for Overlay {
        fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
            (node == self.leaf).then_some(bounds)
        }

        fn paint(&mut self, _: &UiTree, context: PaintOverlayContext, _: &mut DrawList) {
            assert!(self.painted.replace(context.bounds).is_none());
        }
    }

    let fixture = |tracks| {
        let program = parse_blueprint(&format!(
            r#"@fret(1)
            template Main {{
                grid @container(axis: inline) {{
                    width: 180px; min-width: 0px; flex-shrink: 0;
                    grid-template-columns: {tracks};
                    custom {{ key: "leaf"; width: 100%; }}
                }}
            }}"#,
        ))
        .unwrap()
        .compile(&[])
        .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mounted = program
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let root = mounted.root();
        let leaf = tree.find_by_key(root, "leaf").unwrap();
        let input = SurfaceFrameInput::new(root, ViewportMetrics::new([200.0, 120.0]), 1.0, 0.0);
        (tree, store, mounted, input, leaf)
    };
    let measure = |_,
                   kind: &NodeKind,
                   _: ResolvedTextStyle<'_>,
                   known: Size<Option<f32>>,
                   available: Size<AvailableSpace>| {
        if !matches!(kind, NodeKind::Custom { .. }) {
            return Size::ZERO;
        }
        let width = known.width.unwrap_or(match available.width {
            AvailableSpace::Definite(width) => width,
            _ => 180.0,
        });
        Size {
            width,
            height: if width < 100.0 { 48.0 } else { 24.0 },
        }
    };
    let layout_once = |tracks| {
        let (mut tree, _store, _mounted, input, leaf) = fixture(tracks);
        input.layout_with_measure(&mut tree, &mut TextLayoutCache::new(), measure);
        tree.bounds(leaf).unwrap()
    };
    let adaptive_tracks = r#"$(self.width) > 100px ? "90px 90px" : "180px""#;
    let first = layout_once(adaptive_tracks);
    let cold = layout_once(r#""90px 90px""#);
    assert_eq!([first.width, first.height], [180.0, 24.0]);
    assert_eq!([cold.width, cold.height], [90.0, 48.0]);

    let (mut tree, mut store, _mounted, input, leaf) = fixture(adaptive_tracks);
    let mut overlay = Overlay {
        leaf,
        painted: None,
    };
    let paint_overlay = &mut overlay;
    let mut overlay_layout = None;
    let result = SurfaceFrame {
        tree: &mut tree,
        store: &mut store,
        text: &mut TextLayoutCache::new(),
        paint_cache: &mut PaintCache::new(),
        draw_list: &mut DrawList::new(),
    }
    .finish(input, |input, tree, text| {
        input.layout_with_measure(tree, text, measure);
        overlay_layout = tree.bounds(leaf);
        Some(paint_overlay)
    });
    assert!(result.repainted);
    assert_eq!(tree.bounds(leaf), Some(cold), "first layout was {first:?}");
    assert_eq!(overlay_layout, Some(cold));
    assert_eq!(overlay.painted, Some(cold));
}

#[test]
fn steady_surface_frames_and_environment_publication_do_not_allocate() {
    use fret_core::{NodeKind, NodeStyle, paint::PaintCache};
    use fret_data::frame::SurfaceFrame;
    use fret_render::DrawList;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut store = DataStore::new();
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut draw_list = DrawList::new();
    let viewport = ViewportMetrics::new([480.0, 240.0]);
    let input = SurfaceFrameInput::new(root, viewport, 1.5, 0.0);
    let mut environment = SurfaceEnvironment::new(viewport, 1.5, 1.5);
    environment.color_scheme = Some(ColorScheme::Dark);
    environment.high_contrast = true;
    let mut step = |store: &mut DataStore| {
        SurfaceFrame {
            tree: &mut tree,
            store,
            text: &mut text,
            paint_cache: &mut paint_cache,
            draw_list: &mut draw_list,
        }
        .step(input, [], |_| {})
        .unwrap()
        .repainted
    };
    assert!(step(&mut store));
    assert!(!step(&mut store));
    assert_eq!(
        allocation_counter::measure(|| {
            for _ in 0..32 {
                assert!(!step(&mut store));
            }
        })
        .count_total,
        0
    );

    // Metrics-only publication must leave the initial full preferences available to publish.
    store.set_surface_environment(&tree, root, environment);
    let revision = store.value_revision();
    assert_eq!(
        allocation_counter::measure(|| {
            for _ in 0..32 {
                store.set_surface_environment(&tree, root, environment);
                input.publish_metrics(&tree, &mut store);
            }
        })
        .count_total,
        0
    );
    assert_eq!(store.value_revision(), revision);

    let scheme = store
        .surface_environment_path(tree.id(), root, "$env.color-scheme")
        .unwrap();
    assert!(store.set(scheme, "light".into()));
    input.publish_metrics(&tree, &mut store);
    assert_eq!(store.get(scheme), Some(&"light".into()));
    store.set_surface_environment(&tree, root, environment);
    assert_eq!(store.get(scheme), Some(&"dark".into()));
}

#[test]
fn presenting_two_roots_advances_motion_once_per_tree_and_epoch() {
    use fret_core::{
        NodeStyle,
        behaviors::{Curve, MotionProperty, TransitionSpec},
        layout::Length,
        paint::PaintCache,
    };
    use fret_data::frame::SurfaceFrame;
    use fret_render::DrawList;

    let animated_root = |tree: &mut UiTree| {
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.background = Color::WHITE;
                style.width = Length::Percent(100.0);
                style.height = Length::Percent(100.0);
            }),
        );
        tree.set_transitions(
            root,
            &[(
                MotionProperty::Opacity,
                TransitionSpec {
                    duration: 1.0,
                    curve: Curve::Linear,
                },
            )],
        );
        assert!(
            tree.node_mut(root)
                .unwrap()
                .apply_property("opacity", &0.0.into())
        );
        root
    };
    let mut shared = UiTree::new();
    let mut independent = UiTree::new();
    let roots = [
        animated_root(&mut shared),
        animated_root(&mut shared),
        animated_root(&mut independent),
    ];
    let mut store = DataStore::new();
    let mut text = TextLayoutCache::new();
    let mut surfaces = roots.map(|_| (PaintCache::new(), DrawList::new()));
    for (epoch, opacity) in [(0, 0.75), (1, 0.5)] {
        let mut present = |tree: &mut UiTree, index: usize| {
            let root = roots[index];
            let viewport = ViewportMetrics::new([40.0 + 20.0 * index as f32, 20.0]);
            let input = SurfaceFrameInput::new(root, viewport, 1.0, 0.25).with_frame_epoch(epoch);
            let (paint_cache, draw_list) = &mut surfaces[index];
            let result = SurfaceFrame {
                tree,
                store: &mut store,
                text: &mut text,
                paint_cache,
                draw_list,
            }
            .step(input, [], |_| {})
            .unwrap();
            assert!(result.repainted);
            assert_eq!(
                tree.style(root).unwrap().opacity,
                opacity,
                "root {index}, epoch {epoch}"
            );
            assert_eq!(tree.bounds(root).unwrap().width, viewport.size[0]);
            assert!(!draw_list.commands().is_empty());
        };
        present(&mut shared, 0);
        present(&mut independent, 2);
        present(&mut shared, 1);
        assert_eq!(shared.style(roots[0]).unwrap().opacity, opacity);
    }
}

#[test]
fn one_template_sizes_as_surface_pane_intrinsic_row_and_popup() {
    let program = parse_blueprint(
        r#"
        @fret(1)

        template Content {
            box &content {
                width: 44px
                height: 28px
            }
        }
    "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let view = ViewportMetrics::new([200.0, 100.0]);
    for (sizing, expected) in [
        (RootSizing::Surface, [200.0, 100.0]),
        (RootSizing::Pane, [1.0, 100.0]),
        (
            RootSizing::IntrinsicCrossFill {
                axis: FlexDirection::Column,
            },
            [200.0, 28.0],
        ),
        (
            RootSizing::IntrinsicCrossFill {
                axis: FlexDirection::Row,
            },
            [44.0, 100.0],
        ),
        (RootSizing::Intrinsic { max: None }, [44.0, 28.0]),
        (
            RootSizing::Intrinsic {
                max: Some([36.0, 24.0]),
            },
            [36.0, 24.0],
        ),
    ] {
        let root = program
            .mount(&mut tree, &mut store, "Content", Default::default())
            .unwrap()
            .root();
        if matches!(sizing, RootSizing::Surface | RootSizing::Pane) {
            use fret_core::layout::Length;
            tree.node_mut(root)
                .unwrap()
                .edit_style(|style| {
                    style.width = Length::Percent(100.0);
                    style.height = Length::Percent(100.0);
                    style.flex_shrink = 0.0;
                })
                .unwrap();
            if sizing == RootSizing::Pane {
                use fret_core::{NodeKind, NodeStyle};
                let pane = tree.spawn(
                    NodeKind::Box,
                    NodeStyle::default().with(|style| {
                        style.width = Length::Px(3.0);
                        style.height = Length::Px(100.0);
                        style.padding.start = Length::Px(1.0);
                        style.padding.end = Length::Px(1.0);
                    }),
                );
                tree.append_child(pane, root).unwrap();
            }
        }
        tree.layout(LayoutPass::new(view).for_root(root, sizing));
        let bounds = tree.bounds(root).unwrap();
        assert_eq!([bounds.width, bounds.height], expected, "{sizing:?}");
    }
}

#[test]
fn embedded_root_switches_between_pane_surface_and_intrinsic_constraints() {
    use fret_core::{
        NodeKind, NodeStyle,
        layout::{EdgeInsets, Length},
    };
    use fret_render::Rect;

    let program = parse_blueprint(
        r#"@fret(1)
template Content { box { width: 44px; height: 28px } }"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let parent = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| {
            s.width = Length::Px(172.0);
            s.height = Length::Px(92.0);
            s.padding = EdgeInsets::all(Length::Px(6.0));
        }),
    );
    let child = program
        .mount(&mut tree, &mut store, "Content", Default::default())
        .unwrap()
        .root();
    tree.append_child(parent, child).unwrap();
    tree.node_mut(child)
        .unwrap()
        .edit_style(|s| {
            s.width = Length::Percent(100.0);
            s.height = Length::Percent(100.0);
        })
        .unwrap();
    let view = ViewportMetrics::new([200.0, 100.0]);
    for (sizing, size) in [
        (RootSizing::Pane, [160.0, 80.0]),
        (RootSizing::Surface, [200.0, 100.0]),
        (RootSizing::Intrinsic { max: None }, [44.0, 28.0]),
        (
            RootSizing::Intrinsic {
                max: Some([38.0, 26.0]),
            },
            [38.0, 26.0],
        ),
        (RootSizing::Pane, [160.0, 80.0]),
    ] {
        tree.layout(LayoutPass::new(view).for_root(child, sizing));
        assert_eq!(
            tree.bounds(child),
            Some(Rect::new(6.0, 6.0, size[0], size[1])),
            "{sizing:?}"
        );
    }

    tree.node_mut(child)
        .unwrap()
        .edit_style(|s| s.width = Length::Px(1.0))
        .unwrap();
    tree.node_mut(parent)
        .unwrap()
        .edit_style(|s| s.height = Length::Px(62.0))
        .unwrap();
    tree.layout(LayoutPass::new(view).for_root(child, RootSizing::Pane));
    assert_eq!(tree.bounds(child), Some(Rect::new(6.0, 6.0, 1.0, 50.0)));
}

#[test]
fn setting_geometry_reextracts_the_current_surface() {
    use fret_core::{NodeKind, NodeStyle, layout::Length, paint::PaintCache};
    use fret_data::frame::SurfaceFrame;
    use fret_render::{DrawCmd, DrawList, Rect};

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(10.0);
            style.height = Length::Px(10.0);
            style.background = Color::WHITE;
        }),
    );
    let mut store = DataStore::new();
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let mut draw = DrawList::new();
    let input = SurfaceFrameInput::new(root, ViewportMetrics::new([80.0; 2]), 1.0, 0.0);
    let mut frame = |tree: &mut UiTree| {
        SurfaceFrame {
            tree,
            store: &mut store,
            text: &mut text,
            paint_cache: &mut cache,
            draw_list: &mut draw,
        }
        .step(input, [], |_| {})
        .unwrap()
        .repainted
    };
    assert!(frame(&mut tree));
    assert!(!frame(&mut tree));
    let moved = Rect::new(20.0, 16.0, 10.0, 10.0);
    tree.node_mut(root).unwrap().set_bounds(moved).unwrap();
    assert!(frame(&mut tree));
    assert!(matches!(draw.commands(), [DrawCmd::SdfQuad { bounds, .. }] if *bounds == moved));
}

#[test]
fn laid_out_surfaces_snap_their_clip_edges_independently() {
    use fret_core::behaviors::{Layer, LayerKind};
    use fret_core::{ActionId, EventKind, NodeKind, NodeStyle, PointerFilter, layout::Length};

    let mut tree = UiTree::new();
    let mut text = TextLayoutCache::new();
    let add_surface = |tree: &mut UiTree, text: &mut TextLayoutCache, scale| {
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(10.3);
                style.height = Length::Px(4.0);
                style.clip_children = true;
                style.pointer_filter = PointerFilter::IgnoreSelf;
            }),
        );
        let child = tree
            .spawn_child(
                root,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(14.0);
                    style.height = Length::Px(4.0);
                    style.flex_shrink = 0.0;
                }),
            )
            .unwrap();
        tree.set_event_actions(child, &[(EventKind::Click, ActionId(1))]);
        let mapping = UiScalePolicy::NativeDpi.resolve(
            [40.0; 2],
            scale,
            1.0,
            UiScaleSnap::Continuous,
            Default::default(),
        );
        SurfaceFrameInput::new(root, mapping.into(), scale, 0.0)
            .with_mapping(mapping)
            .layout(tree, text);
        (root, child)
    };
    let (one, _) = add_surface(&mut tree, &mut text, 1.0);
    let (two, child) = add_surface(&mut tree, &mut text, 2.0);
    assert_eq!(tree.hit_test(one, [10.25, 2.0]), None);
    assert_eq!(tree.hit_test(two, [10.25, 2.0]), Some(child));
    let two_mapping = tree.surface_mapping(two);
    tree.append_child(two, one).unwrap();
    assert_eq!(tree.surface_mapping(one), two_mapping);

    let (overlay, item) = add_surface(&mut tree, &mut text, 1.0);
    assert_ne!(tree.surface_mapping(overlay), two_mapping);
    tree.open_layer(two, Layer::new(overlay, LayerKind::Popover))
        .unwrap();
    assert_eq!(tree.surface_mapping(overlay), two_mapping);
    assert_eq!(tree.surface_mapping(item), two_mapping);
}
