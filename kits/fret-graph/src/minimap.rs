//! Aspect-fit minimap projection and navigation.

use fret_canvas::ViewPanner;
use fret_render::Rect;

use crate::{GraphController, GraphPoint};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphMinimap {
    pub frame: Rect,
    pub world_bounds: Rect,
    pub content_rect: Rect,
    /// The current visible world rectangle in minimap space. Clip it to `frame` for paint.
    pub viewport_rect: Rect,
}

impl GraphMinimap {
    pub fn new(graph: &GraphController, frame: Rect) -> Option<Self> {
        let world_bounds = graph.geometry().content_bounds(graph.snapshot())?;
        let project = |rect| project_rect(rect, world_bounds, frame);
        Some(Self {
            frame,
            world_bounds,
            content_rect: project(world_bounds)?,
            viewport_rect: project(graph.view().visible_data_rect())?,
        })
    }

    pub fn project_point(&self, world: GraphPoint) -> Option<GraphPoint> {
        ViewPanner::data_to_minimap(world.map(f64::from), self.world_bounds, self.frame)
            .map(|point| point.map(|axis| axis as f32))
    }

    pub fn project_rect(&self, world: Rect) -> Option<Rect> {
        project_rect(world, self.world_bounds, self.frame)
    }

    /// Invoke on a minimap press and on each subsequent move from the captured pointer.
    /// Clamping to the content rectangle keeps letterbox and outside drags at the content edge.
    pub fn recenter(&self, graph: &mut GraphController, position: GraphPoint) -> bool {
        let rect = self.content_rect;
        let point = [
            position[0].clamp(rect.x, rect.x + rect.width),
            position[1].clamp(rect.y, rect.y + rect.height),
        ];
        let Some(center) =
            ViewPanner::minimap_to_data(point.map(f64::from), self.world_bounds, self.frame)
        else {
            return false;
        };
        graph.set_view(center, graph.view().zoom())
    }
}

fn project_rect(world: Rect, bounds: Rect, frame: Rect) -> Option<Rect> {
    let start = [f64::from(world.x), f64::from(world.y)];
    let end = [
        start[0] + f64::from(world.width),
        start[1] + f64::from(world.height),
    ];
    let [x, y] = ViewPanner::data_to_minimap(start, bounds, frame)?;
    let [right, bottom] = ViewPanner::data_to_minimap(end, bounds, frame)?;
    let rect = Rect::new(x as f32, y as f32, (right - x) as f32, (bottom - y) as f32);
    [rect.x, rect.y, rect.width, rect.height]
        .into_iter()
        .all(f32::is_finite)
        .then_some(rect)
}
