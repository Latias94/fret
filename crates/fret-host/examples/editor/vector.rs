use fret_core::{NodeId, NodeKind, UiTree};
use fret_host::session::VectorFrame;
use fret_render::TextureId;
use fret_wgpu::vello_layer::{VelloLayerError, vello_gpu};
use vello_gpu::{
    Scene, TextureBindings,
    color::AlphaColor,
    kurbo::{Affine, BezPath, Cap, Rect, Stroke},
};

pub(super) const GRID: TextureId = TextureId(2);
pub(super) const TRACE: TextureId = TextureId(3);
const PLOT_SIZE: [u16; 2] = [208, 76];

pub(super) struct CurveOverlay {
    nodes: [NodeId; 2],
    scenes: Option<CurveScenes>,
    bindings: TextureBindings,
}

struct CurveScenes {
    grid: Scene,
    trace: Scene,
    size: f64,
}

impl CurveOverlay {
    pub fn new(nodes: [NodeId; 2]) -> Self {
        Self {
            nodes,
            scenes: None,
            bindings: TextureBindings::new(),
        }
    }

    pub fn record(
        &mut self,
        mut frame: VectorFrame<'_, '_>,
        tree: &mut UiTree,
        size: f64,
    ) -> Result<(), VelloLayerError> {
        let scale = frame.screen.scale_factor();
        let extent = PLOT_SIZE.map(|px| (f32::from(px) * scale).round().max(1.0) as u16);
        let scenes = self
            .scenes
            .get_or_insert_with(|| CurveScenes::new(extent, size));
        if [scenes.grid.width(), scenes.grid.height()] != extent {
            *scenes = CurveScenes::new(extent, size);
        } else if scenes.size != size {
            scenes.trace.reset();
            draw_trace(&mut scenes.trace, size);
            scenes.size = size;
        }

        let grids = [
            (GRID, &scenes.grid, 0),
            (TRACE, &scenes.trace, size.to_bits()),
        ];
        for (node, (texture, scene, revision)) in self.nodes.into_iter().zip(grids) {
            let uv = frame.render(texture, revision, scene, &self.bindings, Default::default())?;
            if let Some(NodeKind::Viewport {
                uv: previous,
                interactive,
                fit,
                ..
            }) = tree.kind(node)
                && *previous != uv
            {
                let viewport = NodeKind::Viewport {
                    texture: Some(texture),
                    uv,
                    interactive: *interactive,
                    fit: *fit,
                };
                let _ = tree
                    .node_mut(node)
                    .and_then(|mut node| node.set_kind(viewport));
            }
        }
        Ok(())
    }
}

impl CurveScenes {
    fn new([width, height]: [u16; 2], size: f64) -> Self {
        let mut grid = Scene::new(width, height);
        scale_to_texture(&mut grid);
        grid.set_paint(AlphaColor::from_rgba8(18, 31, 42, 232));
        grid.fill_blurred_rounded_rect(&Rect::new(2.0, 2.0, 206.0, 74.0), 8.0, 1.25);
        grid.set_paint(AlphaColor::from_rgba8(49, 79, 94, 255));
        for y in [16.0, 32.0, 48.0] {
            grid.fill_rect(&Rect::new(14.0, y, 194.0, y + 1.0));
        }
        for x in [14.0, 59.0, 104.0, 149.0, 193.0] {
            grid.fill_rect(&Rect::new(x, 16.0, x + 1.0, 64.0));
        }
        grid.set_paint(AlphaColor::from_rgba8(76, 157, 174, 255));
        grid.fill_rect(&Rect::new(14.0, 64.0, 194.0, 66.0));

        let mut trace = Scene::new(width, height);
        draw_trace(&mut trace, size);
        Self { grid, trace, size }
    }
}

fn draw_trace(scene: &mut Scene, size: f64) {
    scale_to_texture(scene);
    let end_y = 64.0 - size * 22.0;
    let mut curve = BezPath::new();
    curve.move_to((14.0, 64.0));
    curve.curve_to((80.0, 64.0), (126.0, end_y), (194.0, end_y));
    scene.set_stroke(Stroke::new(3.5).with_caps(Cap::Round));
    scene.set_paint(AlphaColor::from_rgba8(253, 155, 107, 255));
    scene.stroke_path(&curve);
}

fn scale_to_texture(scene: &mut Scene) {
    scene.set_transform(Affine::scale_non_uniform(
        f64::from(scene.width()) / f64::from(PLOT_SIZE[0]),
        f64::from(scene.height()) / f64::from(PLOT_SIZE[1]),
    ));
}
