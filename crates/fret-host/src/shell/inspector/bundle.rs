use std::{collections::HashMap, sync::Arc};

use fret_core::{NodeId, OccupantId, UiTree, UiValue};
use fret_data::{
    DataStore,
    patch::InstanceId,
    runtime::{BundleError, MountedBundle},
};

use super::super::inspection::is_bundle_subject;
use super::devtools_skin::Appearance;

#[derive(Debug, Default)]
pub(super) struct BundleInspection {
    captured: HashMap<InstanceId, OccupantId>,
}

impl BundleInspection {
    /// Whether any captures still need reconciliation. Call `sync` during the
    /// surface frame while this is true, passing `None` for the selection after
    /// F12 closes. An omitted live bundle stays pending. `sync` drops records for
    /// unmounted roots and releases captures on bundles as they reappear.
    pub(in crate::session) fn has_pending_release(&self) -> bool {
        !self.captured.is_empty()
    }

    pub(super) fn sync<'mount>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        root: NodeId,
        mounts: impl Iterator<Item = &'mount mut MountedBundle>,
        selected: Option<NodeId>,
    ) -> Result<(), BundleError> {
        if selected.is_none() && !self.has_pending_release() {
            return Ok(());
        }
        self.captured.retain(|_, root| root.is_live_in(tree));
        let mut matched = false;
        let mut model = UiValue::Null;
        for mount in mounts {
            if mount.check_control_owner(tree, store).is_err() {
                continue;
            }
            let instance = mount.root_instance();
            if let Some(node) =
                selected.filter(|&node| !matched && is_bundle_subject(tree, root, mount, node))
            {
                if let Some(root) = tree.occupant_id(mount.root()) {
                    self.captured.insert(instance, root);
                }
                mount.inspect_style(tree, store, Some(node))?;
                model = style_model(tree, store, mount, node);
                matched = true;
            } else if self.captured.contains_key(&instance) {
                mount.inspect_style(tree, store, None)?;
                self.captured.remove(&instance);
            }
        }
        if let Some(path) = store.find_path(Appearance::BUNDLE_STYLE) {
            let _ = store.set(path, model);
        }
        Ok(())
    }
}

fn style_model(tree: &UiTree, store: &DataStore, mount: &MountedBundle, node: NodeId) -> UiValue {
    let Some(trace) = mount.style_trace(tree, store, node) else {
        return UiValue::Null;
    };
    let properties = trace
        .map(|(name, _, origin, dependencies)| {
            let dependencies = dependencies
                .into_iter()
                .map(|path| {
                    let redacted = store.is_diagnostic_redacted(path);
                    let name = (!redacted).then(|| store.resolve_path(path)).flatten();
                    object([
                        ("id", path.0.into()),
                        ("name", name.map_or(UiValue::Null, UiValue::from)),
                        ("redacted", redacted.into()),
                    ])
                })
                .collect::<Vec<_>>();
            object([
                ("property", name.into()),
                ("origin", origin.into()),
                ("dependencies", UiValue::List(dependencies.into())),
            ])
        })
        .collect::<Vec<_>>();
    object([
        ("available", true.into()),
        ("properties", UiValue::List(properties.into())),
    ])
}

fn object<const N: usize>(fields: [(&str, UiValue); N]) -> UiValue {
    UiValue::Object(Arc::new(
        fields
            .into_iter()
            .map(|(name, value)| (name.into(), value))
            .collect(),
    ))
}

#[cfg(test)]
#[path = "../../../tests/support/bundle_fixture.rs"]
mod bundle_fixture;

#[cfg(test)]
mod tests {
    use std::iter::successors;

    use fret_core::{
        InputDeviceId, InputEvent, KeyCode, KeyStroke, layout::ViewportMetrics,
        text::TextLayoutCache,
    };
    use fret_data::{PathPrivacy, frame::SurfaceFrameInput, runtime::BundleMountOptions};
    use fret_devtools::DevToolsView;

    use super::*;
    use crate::{HostApp, SurfaceId, session::HostedSurface};

    struct BundleApp(MountedBundle);

    impl HostApp for BundleApp {
        fn frame_bundles(&mut self, _: SurfaceId) -> impl Iterator<Item = &mut MountedBundle> {
            std::iter::once(&mut self.0)
        }
    }

    fn f12() -> InputEvent {
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Function(12), Default::default()),
            repeat: false,
        }
    }

    fn select_style(ui: &mut HostedSurface, node: NodeId) {
        ui.inspector
            .tools
            .select(&mut ui.tree, &mut ui.store, &mut [], Some(node))
            .unwrap();
        ui.inspector
            .tools
            .set_view(&mut ui.tree, &mut ui.store, DevToolsView::Style)
            .unwrap();
    }

    #[test]
    fn f12_inspects_an_untracked_bundle_and_releases_the_capture_on_close() {
        let (mut tree, mut store) = (UiTree::new(), DataStore::new());
        let opacity = store.path("sample.opacity");
        assert!(store.set(opacity, 0.75.into()));
        let bundle = bundle_fixture::compile_bundle(
            r#"@fret(1)
extern readonly opacity: Ratio = "sample.opacity"

export component App() {
    frame &sample(w: 40px, h: 30px, opacity: opacity)
}
"#,
        );
        let mount = bundle
            .mount(
                "App",
                &mut tree,
                &mut store,
                BundleMountOptions {
                    extern_paths: &[opacity],
                    ..Default::default()
                },
            )
            .unwrap();
        let root = mount.root();
        let sample = mount.named_node("sample").unwrap();
        assert!(mount.style_trace(&tree, &store, sample).is_none());
        let mut ui = HostedSurface::new(tree, store, Default::default(), root);
        let mut app = BundleApp(mount);
        let mut text = TextLayoutCache::new();
        text.register_font_bytes(ttf_noto_sans::REGULAR);
        let size = [640, 480];
        let input = SurfaceFrameInput::new(
            root,
            ViewportMetrics::new(size.map(|axis| axis as f32)),
            1.0,
            0.0,
        );
        let toggle = f12();
        assert!(
            ui.inspector_input(
                SurfaceId::ROOT,
                &mut app,
                true,
                InputDeviceId::DEFAULT,
                &toggle
            )
            .unwrap()
        );
        let panel = ui.inspector.tools.root().unwrap();
        select_style(&mut ui, sample);

        let path = ui.store.find_path(Appearance::BUNDLE_STYLE).unwrap();
        for redacted in [false, true] {
            if redacted {
                assert!(ui.store.set_privacy(opacity, PathPrivacy::Secret));
            }
            ui.step_with_app(SurfaceId::ROOT, input, &mut text, &mut app)
                .unwrap();
            let model = ui.store.get(path).unwrap().as_object().unwrap();
            assert_eq!(model["available"], true.into());
            let property = model["properties"]
                .as_list()
                .unwrap()
                .iter()
                .map(|property| property.as_object().unwrap())
                .find(|property| property["property"].as_str() == Some("opacity"))
                .unwrap();
            assert_eq!(property["origin"], "inline".into());
            let [dependency] = property["dependencies"].as_list().unwrap() else {
                panic!("expected one opacity dependency");
            };
            let dependency = dependency.as_object().unwrap();
            assert_eq!(dependency["redacted"], redacted.into());
            assert_eq!(
                dependency["name"].as_str(),
                (!redacted).then_some("sample.opacity")
            );
            let panel_shows = |label| {
                ui.tree.node_ids().any(|node| {
                    ui.tree
                        .text_content(node)
                        .is_some_and(|text| text.as_str() == label)
                        && ui.tree.is_painted(node)
                        && ui
                            .tree
                            .paint_bounds(node)
                            .is_some_and(|rect| rect.width > 0.0 && rect.height > 0.0)
                        && successors(Some(node), |&node| ui.tree.parent(node))
                            .any(|node| node == panel)
                })
            };
            assert!(panel_shows("opacity / inline"));
            assert_eq!(panel_shows("sample.opacity"), !redacted);
            assert_eq!(panel_shows("Redacted"), redacted);
            let capture = if redacted {
                "FRET_BUNDLE_INSPECTOR_REDACTED_PNG"
            } else {
                "FRET_BUNDLE_INSPECTOR_PNG"
            };
            if let Some(path) = std::env::var_os(capture) {
                capture_panel(&ui, &text, size, path);
            }
        }

        assert!(
            ui.inspector_input(
                SurfaceId::ROOT,
                &mut app,
                true,
                InputDeviceId::DEFAULT,
                &toggle
            )
            .unwrap()
        );
        assert!(!ui.inspector.is_open());
        assert!(ui.tree.kind(panel).is_none());
        assert_eq!(ui.store.get(path), Some(&UiValue::Null));
        assert!(app.0.style_trace(&ui.tree, &ui.store, sample).is_none());
    }

    #[test]
    fn f12_retains_the_release_until_the_bundle_is_synchronized() {
        struct Mounts {
            a: MountedBundle,
            b: MountedBundle,
            show_a: bool,
        }
        impl HostApp for Mounts {
            fn frame_bundles(&mut self, _: SurfaceId) -> impl Iterator<Item = &mut MountedBundle> {
                self.show_a
                    .then_some(&mut self.a)
                    .into_iter()
                    .chain(std::iter::once(&mut self.b))
            }
        }

        let (mut tree, mut store) = (UiTree::new(), DataStore::new());
        let root = tree.spawn(fret_core::NodeKind::Box, Default::default());
        let bundle = bundle_fixture::compile_bundle(
            "@fret(1)\nexport component App() { frame &sample(w: 40px, opacity: 0.75) }\n",
        );
        let mut mount = || {
            bundle
                .mount(
                    "App",
                    &mut tree,
                    &mut store,
                    BundleMountOptions {
                        parent: Some(root),
                        ..Default::default()
                    },
                )
                .unwrap()
        };
        let mut app = Mounts {
            a: mount(),
            b: mount(),
            show_a: true,
        };
        let sample = app.a.named_node("sample").unwrap();
        let mut ui = HostedSurface::new(tree, store, Default::default(), root);
        let input = SurfaceFrameInput::new(root, ViewportMetrics::new([640.0, 480.0]), 1.0, 0.0);
        let mut text = TextLayoutCache::new();
        text.register_font_bytes(ttf_noto_sans::REGULAR);
        let toggle = f12();
        assert!(
            ui.inspector_input(
                SurfaceId::ROOT,
                &mut app,
                true,
                InputDeviceId::DEFAULT,
                &toggle
            )
            .unwrap()
        );
        select_style(&mut ui, sample);
        ui.step_with_app(SurfaceId::ROOT, input, &mut text, &mut app)
            .unwrap();
        assert!(app.a.style_trace(&ui.tree, &ui.store, sample).is_some());
        assert!(ui.inspector.bundle.has_pending_release());

        app.show_a = false;
        ui.step_with_app(SurfaceId::ROOT, input, &mut text, &mut app)
            .unwrap();
        assert!(
            ui.inspector_input(
                SurfaceId::ROOT,
                &mut app,
                true,
                InputDeviceId::DEFAULT,
                &toggle
            )
            .unwrap()
        );
        assert!(!ui.inspector.is_open());
        assert!(app.a.style_trace(&ui.tree, &ui.store, sample).is_some());
        assert!(ui.inspector.bundle.has_pending_release());

        app.show_a = true;
        ui.inspector
            .bundle
            .sync(
                &mut ui.tree,
                &mut ui.store,
                root,
                app.frame_bundles(SurfaceId::ROOT),
                None,
            )
            .unwrap();
        assert!(app.a.style_trace(&ui.tree, &ui.store, sample).is_none());
        assert!(!ui.inspector.bundle.has_pending_release());
    }

    #[test]
    fn sync_retires_captures_when_an_absent_bundle_is_permanently_unmounted() {
        let (mut tree, mut store) = (UiTree::new(), DataStore::new());
        let root = tree.spawn(fret_core::NodeKind::Box, Default::default());
        let bundle = bundle_fixture::compile_bundle(
            "@fret(1)\nexport component App() { frame &sample(w: 40px, opacity: 0.75) }\n",
        );
        let mut mount = bundle
            .mount(
                "App",
                &mut tree,
                &mut store,
                BundleMountOptions {
                    parent: Some(root),
                    ..Default::default()
                },
            )
            .unwrap();
        let sample = mount.named_node("sample").unwrap();
        let mut inspection = BundleInspection::default();
        inspection
            .sync(
                &mut tree,
                &mut store,
                root,
                std::iter::once(&mut mount),
                Some(sample),
            )
            .unwrap();
        assert!(mount.style_trace(&tree, &store, sample).is_some());

        inspection
            .sync(&mut tree, &mut store, root, std::iter::empty(), None)
            .unwrap();
        assert!(inspection.has_pending_release());
        mount.unmount(&mut tree, &mut store).unwrap();
        inspection
            .sync(&mut tree, &mut store, root, std::iter::empty(), None)
            .unwrap();
        assert!(inspection.captured.is_empty());
        assert!(!inspection.has_pending_release());
    }

    fn capture_panel(
        ui: &HostedSurface,
        text: &TextLayoutCache,
        [width, height]: [u32; 2],
        path: std::ffi::OsString,
    ) {
        use fret_cpu::{CpuTarget, CpuUiRenderer};
        use fret_render::DamageRegion;

        let stride = width as usize * 4;
        let mut pixels = vec![0; stride * height as usize];
        CpuUiRenderer::new()
            .render(
                ui.draw_list(),
                CpuTarget {
                    pixels: &mut pixels,
                    width,
                    height,
                    stride,
                    format: Default::default(),
                    scale_factor: 1.0,
                },
                DamageRegion::FULL,
                text,
            )
            .unwrap();
        let mut encoder = png::Encoder::new(std::fs::File::create(path).unwrap(), width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
    }
}
