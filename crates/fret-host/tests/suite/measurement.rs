use fret_core::layout::{AvailableSpace, Size, ViewportMetrics};
use fret_core::text::{ResolvedTextStyle, TextLayoutCache};
use fret_core::{NodeId, NodeKind, UiTree};
use fret_data::frame::SurfaceFrameInput;
use fret_data::patch::{MountOptions, MountedBlueprint};
use fret_data::runtime::BundleMaterialBinding;
use fret_data::{DataStore, parse_blueprint};
use fret_host::SurfaceId;
use fret_host::session::{HostApp, HostedSurface};
use fret_render::{DrawCmd, MaterialId, Rect};

const CHART_SURFACE: SurfaceId = SurfaceId(42);
const CHART: MaterialId = MaterialId(9);

struct ChartApp {
    mount: MountedBlueprint,
}

impl HostApp for ChartApp {
    fn frame_mounts(&mut self, surface: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
        assert_eq!(surface, CHART_SURFACE);
        std::iter::once(&mut self.mount)
    }

    fn measure(
        &mut self,
        surface: SurfaceId,
        _: NodeId,
        kind: &NodeKind,
        _: ResolvedTextStyle<'_>,
        _: Size<Option<f32>>,
        available: Size<AvailableSpace>,
    ) -> Size<f32> {
        let NodeKind::Custom {
            material: CHART, ..
        } = kind
        else {
            return Size::ZERO;
        };
        assert_eq!(surface, CHART_SURFACE);
        let width = available.width.into_option().unwrap_or(120.0);
        Size {
            width,
            height: width * 0.5,
        }
    }
}

#[test]
fn hosted_frames_measure_new_and_resized_custom_leaves_before_extracting_paint() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let visible = store.key::<bool>("chart_visible");
    let width = store.key::<i64>("chart_width");
    assert!(store.set_typed(visible, false));
    assert!(store.set_typed(width, 96));
    let source = parse_blueprint(
        r#"
            @fret(1)

            extern readonly chart_visible: Bool
            extern readonly chart_width: Int

            export component Main() {
                if chart_visible {
                    frame(w: 1dp * chart_width, pad_x: 8dp) @material("measurement.chart")
                }
            }
            "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let material = store.path("measurement.chart");
    let binding = BundleMaterialBinding::new("measurement.chart", material, &[]).unwrap();
    let generation = store
        .material_registry_mut()
        .register(CHART, binding.layout().clone())
        .unwrap();
    assert!(
        store
            .set_registered_material(material, CHART, generation)
            .unwrap()
    );
    let mount = source
        .mount_with_admission(
            &mut tree,
            &mut store,
            "Main",
            MountOptions::default().with_materials(vec![binding]),
        )
        .unwrap();
    let root = mount.root();
    let mut app = ChartApp { mount };
    let mut ui = HostedSurface::new(tree, store, Default::default(), root);
    let mut text = TextLayoutCache::new();
    const SCALE: f32 = 2.0;
    let input = SurfaceFrameInput::new(root, ViewportMetrics::new([180.0, 180.0]), SCALE, 0.0);

    ui.layout_with_app(CHART_SURFACE, input, &mut text, &mut app);
    assert!(ui.tree.children(root).is_empty());

    assert!(ui.store.set_typed(visible, true));
    for authored_width in [96, 64] {
        let _ = ui.store.set_typed(width, authored_width);
        let frame = ui
            .step_with_app(CHART_SURFACE, input, &mut text, &mut app)
            .unwrap();
        assert!(frame.repainted);
        let chart = ui.tree.children(root)[0];
        let width = authored_width as f32 * SCALE;
        let bounds = Rect::new(0.0, 0.0, width, (width - 16.0 * SCALE) * 0.5);
        assert_eq!(ui.tree.bounds(chart), Some(bounds));
        assert!(matches!(
            ui.draw_list().commands(),
            [DrawCmd::CustomMaterial { material: CHART, bounds: painted, .. }] if *painted == bounds
        ));
    }
    assert!(
        !ui.step_with_app(CHART_SURFACE, input, &mut text, &mut app)
            .unwrap()
            .repainted
    );
}
