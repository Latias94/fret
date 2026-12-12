use std::sync::Arc;

use fret_core::{NodeId, UiTree, UiValue};
use fret_data::{
    DataStore,
    patch::InstanceId,
    runtime::{BundleError, MountedBundle},
};

use super::super::inspection::is_bundle_subject;
use super::devtools_skin::Appearance;

#[derive(Debug, Default)]
pub(super) struct BundleInspection {
    captured: Option<InstanceId>,
}

impl BundleInspection {
    pub(super) fn sync<'mount>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        root: NodeId,
        mounts: impl Iterator<Item = &'mount mut MountedBundle>,
        selected: Option<NodeId>,
    ) -> Result<(), BundleError> {
        if selected.is_none() && self.captured.is_none() {
            return Ok(());
        }
        let mut captured = None;
        let mut model = UiValue::Null;
        for mount in mounts {
            if mount.check_control_owner(tree, store).is_err() {
                continue;
            }
            let instance = mount.root_instance();
            if let Some(node) = selected
                .filter(|&node| captured.is_none() && is_bundle_subject(tree, root, mount, node))
            {
                mount.inspect_style(tree, store, Some(node))?;
                model = style_model(tree, store, mount, node);
                captured = Some(instance);
            } else if self.captured == Some(instance) {
                mount.inspect_style(tree, store, None)?;
            }
        }
        self.captured = captured;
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
        let toggle = InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Function(12), Default::default()),
            repeat: false,
        };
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
        ui.inspector
            .tools
            .select(&mut ui.tree, &mut ui.store, &mut [], Some(sample))
            .unwrap();
        ui.inspector
            .tools
            .set_view(&mut ui.tree, &mut ui.store, DevToolsView::Style)
            .unwrap();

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
            if !redacted && let Some(path) = std::env::var_os("FRET_BUNDLE_INSPECTOR_PNG") {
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
