use fret_dockspace::{
    StaticMetrics,
    dockspace::{
        Axis, ChromeInsets, DockLayout, DockNode, DockPolicy, DockRoot, DockSide, DockSurface,
        Dockspace, DragSource, FloatingId, ItemId, LayoutConfig, LayoutDirection, LogicalPoint,
        LogicalRect, LogicalSize, RootId, SplitterAdjustment, SplitterId, SurfaceId, TabKey,
    },
};
use serde::Serialize;
use wasm_bindgen::prelude::JsError;

use super::gpu_canvas::error;

const SURFACE: SurfaceId = SurfaceId::new(1);
const ROOT: RootId = RootId::new(1);
const SCENE: ItemId = ItemId::new(1);
const CONSOLE: ItemId = ItemId::new(2);
const PREVIEW: ItemId = ItemId::new(3);
const DIRECTION: LayoutDirection = LayoutDirection::Ltr;

#[derive(Serialize)]
pub(super) struct Placement {
    pub(crate) id: u32,
    pub(crate) bounds: [f64; 4],
    pub(crate) layer: usize,
}

#[derive(Serialize)]
struct TabBar {
    bounds: [f64; 4],
    layer: usize,
    items: Vec<u32>,
    selected: Option<u32>,
}

#[derive(Serialize)]
struct Splitter {
    bounds: [f64; 4],
    vertical: bool,
}

#[derive(Serialize)]
pub(super) struct Layout {
    panes: Vec<Placement>,
    bars: Vec<TabBar>,
    floats: Vec<Placement>,
    splitters: Vec<Splitter>,
}

pub(super) struct Docking {
    dock: Dockspace,
    initial: DockLayout,
    bounds: LogicalRect,
    metrics: StaticMetrics,
    splitters: Vec<SplitterId>,
    floats: Vec<FloatingId>,
}

impl Docking {
    pub(super) fn new() -> Result<Self, JsError> {
        let initial = DockLayout::new([DockSurface::new(
            SURFACE,
            DockRoot::new(ROOT, DockNode::central_tabs([SCENE, CONSOLE, PREVIEW])),
        )])
        .map_err(error)?;
        let policy = DockPolicy {
            allow_contained_floating: true,
            allow_multiview: false,
            ..Default::default()
        };
        let config = LayoutConfig {
            tabs_chrome: ChromeInsets::header(36.0),
            ..Default::default()
        };
        let dock =
            Dockspace::from_layout_with_config(initial.clone(), policy, config).map_err(error)?;
        Ok(Self {
            dock,
            initial,
            bounds: LogicalRect::new(0.0, 0.0, 1.0, 1.0).map_err(error)?,
            metrics: StaticMetrics::with_min_pane_size(
                LogicalSize::new(110.0, 94.0).map_err(error)?,
            ),
            splitters: Vec::new(),
            floats: Vec::new(),
        })
    }

    pub(super) fn solve(&mut self, width: f64, height: f64) -> Result<Layout, JsError> {
        self.bounds = LogicalRect::new(0.0, 0.0, width, height).map_err(error)?;
        let solved = self
            .dock
            .solve(SURFACE, self.bounds, DIRECTION, &self.metrics)
            .map_err(error)?;
        let layer = |root| {
            solved
                .contained
                .iter()
                .position(|frame| frame.root == root)
                .map_or(1, |index| 4 + 3 * index)
        };
        let panes = solved
            .all_panes()
            .map(|pane| Placement {
                id: pane.item.get() as u32,
                bounds: rect(pane.layout_bounds),
                layer: layer(pane.root),
            })
            .collect();
        let bars = solved
            .all_tabs()
            .filter_map(|tab| {
                Some(TabBar {
                    bounds: rect(tab.header_bounds?),
                    layer: layer(tab.root) + 1,
                    items: tab
                        .members
                        .iter()
                        .filter(|item| item.visible)
                        .filter_map(|item| item.item.map(|id| id.get() as u32))
                        .collect(),
                    selected: match tab.selected {
                        Some(TabKey::Item(id)) => Some(id.get() as u32),
                        _ => None,
                    },
                })
            })
            .collect();
        self.floats.clear();
        let floats = solved
            .contained
            .iter()
            .map(|floating| {
                let id = self.floats.len() as u32;
                self.floats.push(floating.id);
                Placement {
                    id,
                    bounds: rect(floating.outer_bounds),
                    layer: layer(floating.root) - 1,
                }
            })
            .collect();
        self.splitters.clear();
        let splitters = solved
            .all_splitters()
            .filter(|splitter| splitter.operable)
            .map(|splitter| {
                self.splitters.push(splitter.id);
                Splitter {
                    bounds: rect(splitter.hit_bounds),
                    vertical: splitter.axis == Axis::Horizontal,
                }
            })
            .collect();
        Ok(Layout {
            panes,
            bars,
            floats,
            splitters,
        })
    }

    pub(super) fn command(&mut self, action: &str, item: u32) -> Result<(), JsError> {
        let item = match item {
            1 => SCENE,
            2 => CONSOLE,
            3 => PREVIEW,
            _ => return Err(error("Unknown pane")),
        };
        let location = self
            .dock
            .item_location(item)
            .ok_or_else(|| error("Pane is unavailable"))?;
        let source = DragSource::Tab {
            tabs: location.node,
            key: TabKey::Item(item),
        };
        match action {
            "select" => {
                self.dock.activate_item(item).map_err(error)?;
            }
            "tabs" => {
                self.dock
                    .reset_layout(self.initial.clone())
                    .map_err(error)?;
                self.dock.activate_item(item).map_err(error)?;
            }
            "split" => {
                // Keep the scene visible on narrow viewports as well.
                let side = if self.bounds.width() >= 450.0 {
                    DockSide::Right
                } else {
                    DockSide::Bottom
                };
                self.dock
                    .dock_source_at_root_edge(source, ROOT, side)
                    .map_err(error)?;
            }
            "float" if location.root == ROOT => {
                let width = (self.bounds.width() * 0.62).clamp(160.0, 355.0);
                let height = (self.bounds.height() * 0.52).clamp(135.0, 235.0);
                let bounds = LogicalRect::new(
                    self.bounds.width() - width - 12.0,
                    self.bounds.height() - height - 12.0,
                    width,
                    height,
                )
                .map_err(error)?;
                self.dock
                    .float_source(source, SURFACE, bounds, Some("Detached panel".into()))
                    .map_err(error)?;
            }
            "float" => {}
            _ => return Err(error("Unknown dock command")),
        }
        self.dock.drain_events();
        Ok(())
    }

    pub(super) fn begin(
        &mut self,
        handle: &str,
        index: usize,
        x: f64,
        y: f64,
    ) -> Result<(), JsError> {
        let point = LogicalPoint::new(x, y).map_err(error)?;
        match handle {
            "splitter" => {
                let id = *self
                    .splitters
                    .get(index)
                    .ok_or_else(|| error("Divider is unavailable"))?;
                self.dock
                    .begin_splitter_resize(
                        SURFACE,
                        id,
                        point,
                        self.bounds,
                        DIRECTION,
                        &self.metrics,
                    )
                    .map_err(error)
            }
            "float" => {
                let id = *self
                    .floats
                    .get(index)
                    .ok_or_else(|| error("Floating pane is unavailable"))?;
                self.dock
                    .begin_floating_move(SURFACE, id, point)
                    .map_err(error)
            }
            _ => Err(error("Unknown dock handle")),
        }
    }

    pub(super) fn move_to(&mut self, x: f64, y: f64) -> Result<(), JsError> {
        let point = LogicalPoint::new(
            x.clamp(0.0, self.bounds.width()),
            y.clamp(0.0, self.bounds.height()),
        )
        .map_err(error)?;
        self.dock
            .update_resize(point, &self.metrics)
            .map(|_| ())
            .map_err(error)
    }

    pub(super) fn end(&mut self, commit: bool) -> Result<(), JsError> {
        if commit {
            self.dock.commit_resize().map_err(error)?;
        } else {
            self.dock.cancel_resize();
        }
        self.dock.drain_events();
        Ok(())
    }

    pub(super) fn adjust(&mut self, index: usize, delta: f64) -> Result<(), JsError> {
        let id = *self
            .splitters
            .get(index)
            .ok_or_else(|| error("Divider is unavailable"))?;
        self.dock
            .adjust_splitter(
                SURFACE,
                id,
                SplitterAdjustment::Delta(delta),
                self.bounds,
                DIRECTION,
                &self.metrics,
            )
            .map_err(error)?;
        self.dock.drain_events();
        Ok(())
    }
}

fn rect(bounds: LogicalRect) -> [f64; 4] {
    [bounds.x(), bounds.y(), bounds.width(), bounds.height()]
}
