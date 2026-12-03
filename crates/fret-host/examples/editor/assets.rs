use std::sync::Arc;

use fret_core::{
    DirtyFlags, InputEvent, InputResponse, Modifiers, NodeId, PointerButton, PointerId, UiTree,
    UiValue,
    input::PointerCapture,
    layout::LayoutDirection,
    paint::{PaintOverlay, PaintOverlayContext},
};
use fret_data::DataStore;
use fret_grid::{Grid, GridItem, GridLayout, GridSection, GridSlot, RowKey};
use fret_host::session::HostedSurface;
use fret_render::{BorderWidths, Color, DrawList, QuadPaint, Rect};

use super::{Result, set_value};

const MIN_TILE: u32 = 64;
const MAX_TILE: u32 = 160;
const GAP: f64 = 4.0;

pub(super) struct AssetBrowser {
    pub view: NodeId,
    pub grid: Grid,
    zoom: u32,
    viewport: [f64; 2],
    inventory: Option<Arc<[UiValue]>>,
    scroll_request: Option<[f64; 2]>,
    marquee: Option<Marquee>,
}

struct Marquee {
    pointer: PointerId,
    start: [f32; 2],
    end: [f32; 2],
    content_start: [f64; 2],
    additive: bool,
}

impl AssetBrowser {
    pub fn new(view: NodeId) -> Result<Self> {
        let zoom = 96;
        Ok(Self {
            view,
            grid: Grid::new(layout(zoom))?,
            zoom,
            viewport: [0.0; 2],
            inventory: None,
            scroll_request: None,
            marquee: None,
        })
    }

    pub fn seed(store: &mut DataStore) {
        set_value(store, "editor.grid_height", 0.into());
        set_value(store, "editor.grid_zoom", 96.into());
        set_value(
            store,
            "editor.grid_tiles",
            UiValue::List(Default::default()),
        );
    }

    fn scroll_anchor(&self) -> Option<(RowKey, f64)> {
        let plan = self.grid.plan(&[]);
        plan.tiles.into_iter().find_map(|tile| match tile.slot {
            GridSlot::Item(key) if tile.cell.row == plan.visible_rows.start => {
                Some((key, tile.rect.y))
            }
            _ => None,
        })
    }

    fn restore_anchor(&mut self, anchor: Option<(RowKey, f64)>) {
        if let Some((key, offset)) = anchor
            && let Some(cell) = self.grid.cell_of(&key)
        {
            self.grid
                .scroll_to([0.0, cell.row as f64 * tile_height(self.zoom) - offset]);
            self.scroll_request = Some(self.grid.scroll_offset());
        }
    }

    pub fn zoom_by(&mut self, steps: i32) -> Result<()> {
        let zoom = self
            .zoom
            .saturating_add_signed(steps.saturating_mul(8))
            .clamp(MIN_TILE, MAX_TILE);
        if zoom != self.zoom {
            let anchor = self.scroll_anchor();
            self.grid.set_layout(layout(zoom))?;
            self.zoom = zoom;
            self.restore_anchor(anchor);
        }
        Ok(())
    }

    pub fn select(&mut self, key: &str, modifiers: Modifiers) {
        self.grid.select_item(key, modifiers);
    }

    pub fn sync(&mut self, tree: &mut UiTree, store: &mut DataStore) -> Result<()> {
        let Some(bounds) = tree.scroll_viewport_rect(self.view) else {
            return Ok(());
        };
        let inventory = store
            .find_path("editor.asset_tiles")
            .and_then(|path| store.get(path));
        if let Some(UiValue::List(rows)) = inventory
            && self
                .inventory
                .as_ref()
                .is_none_or(|old| !Arc::ptr_eq(old, rows))
        {
            self.grid.set_sections(vec![GridSection {
                category: None,
                items: rows
                    .iter()
                    .filter_map(|row| {
                        Some(GridItem {
                            key: row.as_object()?.get("id")?.as_str()?.into(),
                            value: row.clone(),
                        })
                    })
                    .collect(),
            }])?;
            self.inventory = Some(Arc::clone(rows));
        }
        if self.scroll_request.is_none() {
            self.grid
                .scroll_to(tree.scroll_offset(self.view).map(f64::from));
        }
        let viewport = [bounds.width, bounds.height].map(f64::from);
        if viewport != self.viewport {
            let anchor = self.scroll_anchor();
            self.grid.set_viewport(viewport)?;
            self.viewport = viewport;
            self.restore_anchor(anchor);
        }
        if let Some(target) = self.scroll_request {
            let _ = tree.set_scroll_offset(self.view, target.map(|value| value as f32));
            if (f64::from(tree.scroll_offset(self.view)[1]) - target[1]).abs() <= 0.01 {
                self.scroll_request = None;
            } else {
                tree.request_anim_frame(self.view);
            }
        }
        let plan = self.grid.plan(&[]);
        set_value(
            store,
            "editor.grid_height",
            UiValue::F64(plan.content_size[1]),
        );
        set_value(store, "editor.grid_zoom", i64::from(self.zoom).into());
        let tiles = plan
            .tiles
            .into_iter()
            .filter_map(|tile| {
                let GridSlot::Item(key) = tile.slot else {
                    return None;
                };
                let mut props = self.grid.item(&key)?.value.as_object()?.clone();
                props.extend([
                    (
                        "x".into(),
                        UiValue::F64(tile.rect.x + plan.scroll_offset[0] + GAP * 0.5),
                    ),
                    (
                        "y".into(),
                        UiValue::F64(tile.rect.y + plan.scroll_offset[1] + GAP * 0.5),
                    ),
                    (
                        "width".into(),
                        UiValue::F64((tile.rect.width - GAP).min(self.viewport[0] - GAP).max(0.0)),
                    ),
                    ("height".into(), UiValue::F64(tile.rect.height - GAP)),
                    (
                        "selected".into(),
                        self.grid.selected().contains(&key).into(),
                    ),
                ]);
                Some(UiValue::Object(Arc::new(props)))
            })
            .collect();
        set_value(store, "editor.grid_tiles", UiValue::List(tiles));
        Ok(())
    }

    pub fn input(
        &mut self,
        ui: &mut HostedSurface,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> Result<()> {
        let Some(bounds) = ui.tree.scroll_viewport_rect(self.view) else {
            return Ok(());
        };
        match *event {
            InputEvent::PointerDown {
                id,
                point,
                button: PointerButton::Primary,
            } if response.target.is_some_and(|node| {
                node == self.view || ui.tree.key(node) == Some("assets-content")
            }) =>
            {
                if ui.tree.capture_pointer(PointerCapture {
                    id,
                    target: self.view,
                    button: PointerButton::Primary,
                    pointer_lock: false,
                    cancel_on_escape: true,
                }) {
                    self.marquee = Some(Marquee {
                        pointer: id,
                        start: point,
                        end: point,
                        content_start: self.content_point(&ui.tree, bounds, point),
                        additive: ui.tree.input_modifiers().shortcut()
                            || ui.tree.input_modifiers().shift,
                    });
                    response.consumed = true;
                }
            }
            InputEvent::PointerMove { id, point, .. } => {
                if let Some(marquee) = self.marquee.as_mut().filter(|drag| drag.pointer == id) {
                    marquee.end = point;
                    ui.tree.mark_dirty(self.view, DirtyFlags::PAINT);
                    response.consumed = true;
                }
            }
            InputEvent::PointerUp {
                id,
                point,
                button: PointerButton::Primary,
            } if self.marquee.as_ref().is_some_and(|drag| drag.pointer == id) => {
                let drag = self.marquee.take().expect("matching asset marquee");
                let end = self.content_point(&ui.tree, bounds, point);
                self.grid
                    .select_marquee(drag.content_start, end, drag.additive);
                ui.tree.mark_dirty(self.view, DirtyFlags::PAINT);
                response.consumed = true;
            }
            InputEvent::PointerCancel { .. }
            | InputEvent::Cancel { .. }
            | InputEvent::WindowFocus(false)
                if self.marquee.take().is_some() =>
            {
                ui.tree.mark_dirty(self.view, DirtyFlags::PAINT);
            }
            _ => {}
        }
        Ok(())
    }

    fn content_point(&self, tree: &UiTree, bounds: Rect, [x, y]: [f32; 2]) -> [f64; 2] {
        let x = (x - bounds.x).clamp(0.0, bounds.width);
        let x = if tree
            .style(self.view)
            .is_some_and(|style| style.direction == LayoutDirection::Rtl)
        {
            bounds.width - x
        } else {
            x
        };
        let y = (y - bounds.y).clamp(0.0, bounds.height);
        let offset = tree.scroll_offset(self.view);
        [f64::from(x + offset[0]), f64::from(y + offset[1])]
    }
}

impl PaintOverlay for AssetBrowser {
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
        (node == self.view && self.marquee.is_some()).then_some(bounds)
    }

    fn paint(&mut self, tree: &UiTree, context: PaintOverlayContext, out: &mut DrawList) {
        let Some(drag) = &self.marquee else { return };
        let bounds = context.bounds;
        let clamp = |p: [f32; 2]| {
            [
                p[0].clamp(bounds.x, bounds.x + bounds.width),
                p[1].clamp(bounds.y, bounds.y + bounds.height),
            ]
        };
        let [x1, y1] = clamp(drag.start);
        let [x2, y2] = clamp(drag.end);
        let rect = Rect::new(x1.min(x2), y1.min(y2), (x2 - x1).abs(), (y2 - y1).abs());
        let ink = tree
            .style(self.view)
            .map_or(Color::WHITE, |style| style.border_color);
        out.push_quad(
            rect,
            ink.modulate_alpha(0.18),
            BorderWidths::all(1.0),
            context.opacity,
            QuadPaint {
                border_color: ink,
                ..Default::default()
            },
        );
    }
}

fn layout(zoom: u32) -> GridLayout {
    GridLayout::Responsive {
        tile_width: f64::from(zoom) + GAP,
        tile_height: tile_height(zoom),
        header_height: 24.0,
    }
}

fn tile_height(zoom: u32) -> f64 {
    (f64::from(zoom) * 0.72).round() + GAP
}
