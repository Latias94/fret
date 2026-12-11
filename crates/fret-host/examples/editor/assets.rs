use std::sync::Arc;

use fret_base::{ReadingAnchor, SizeModel, VirtualAxis};
use fret_core::{
    DirtyFlags, InputEvent, InputResponse, Modifiers, NodeId, PointerButton, PointerId, UiTree,
    UiValue,
    input::PointerCapture,
    layout::LayoutDirection,
    paint::{PaintOverlay, PaintOverlayContext},
};
use fret_data::DataStore;
use fret_grid::{Cell, Grid, GridItem, GridLayout, GridSection, GridSlot, RowKey};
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
        set_value(store, "editor.grid_height", UiValue::F64(0.0));
        set_value(store, "editor.grid_zoom", 96.into());
        set_value(
            store,
            "editor.grid_tiles",
            UiValue::List(Default::default()),
        );
    }

    fn row_axis(&self) -> VirtualAxis {
        VirtualAxis::new(
            self.grid.row_count(),
            1,
            SizeModel::Uniform(tile_height(self.zoom)),
        )
        .expect("valid asset row geometry")
    }

    fn scroll_anchor(&self) -> Option<ReadingAnchor<RowKey>> {
        let axis = self.row_axis();
        let offset = self.grid.scroll_offset()[1];
        let band = axis.lookup(offset);
        let key = self.grid.item_at(Cell::new(band, 0))?.key.clone();
        Some(ReadingAnchor::capture(
            &axis,
            offset,
            self.viewport[1],
            self.grid.options().anchors[1],
            band,
            key,
        ))
    }

    fn restore_anchor(&mut self, anchor: Option<ReadingAnchor<RowKey>>, previous: &[UiValue]) {
        let Some(anchor) = anchor else { return };
        let band = self.grid.cell_of(&anchor.key).or_else(|| {
            let index = previous
                .iter()
                .position(|item| asset_key(item).map(RowKey::Uint).as_ref() == Some(&anchor.key))?;
            let mut before = previous[..index].iter().rev();
            let mut after = previous[index + 1..].iter();
            loop {
                let (next, previous) = (after.next(), before.next());
                if next.is_none() && previous.is_none() {
                    return None;
                }
                if let Some(cell) = next
                    .into_iter()
                    .chain(previous)
                    .filter_map(asset_key)
                    .find_map(|key| self.grid.cell_of(&RowKey::Uint(key)))
                {
                    return Some(cell);
                }
            }
        });
        let offset = anchor.restore(
            &self.row_axis(),
            self.viewport[1],
            band.map(|cell| cell.row),
        );
        self.grid.scroll_to([0.0, offset]);
        self.scroll_request = Some(self.grid.scroll_offset());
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
            self.restore_anchor(anchor, &[]);
        }
        Ok(())
    }

    pub fn select(&mut self, key: &RowKey, modifiers: Modifiers) {
        self.grid.select_item(key, modifiers);
    }

    pub fn merge_visible_selection(&mut self, store: &DataStore, keys: &[UiValue]) {
        let Some(tiles) = store
            .find_path("editor.grid_tiles")
            .and_then(|path| store.get(path))
            .and_then(UiValue::as_list)
        else {
            return;
        };
        let toggle = Modifiers {
            ctrl: true,
            ..Default::default()
        };
        // The listbox proposes selection only for its mounted window.
        for key in tiles.iter().filter_map(asset_key) {
            let requested = keys.iter().any(|value| value.as_u64() == Some(key));
            let key = RowKey::Uint(key);
            if self.grid.selected().contains(&key) != requested {
                self.grid.select_item(&key, toggle);
            }
        }
    }

    pub fn selection_value(&self) -> UiValue {
        let mut keys: Vec<_> = self
            .grid
            .selected()
            .iter()
            .map(RowKey::to_value)
            .collect();
        keys.sort_unstable_by_key(UiValue::as_u64);
        UiValue::List(keys.into())
    }

    pub fn sync(&mut self, tree: &mut UiTree, store: &mut DataStore) -> Result<()> {
        let Some(bounds) = tree.scroll_viewport_rect(self.view) else {
            return Ok(());
        };
        let inventory = store
            .find_path("editor.asset_inventory")
            .and_then(|path| store.get(path));
        let replacement = match inventory {
            Some(UiValue::List(rows))
                if self
                    .inventory
                    .as_ref()
                    .is_none_or(|old| !Arc::ptr_eq(old, rows)) =>
            {
                Some(rows)
            }
            _ => None,
        };
        if self.scroll_request.is_none() {
            self.grid
                .scroll_to(tree.scroll_offset(self.view).map(f64::from));
        }
        let viewport = [bounds.width, bounds.height].map(f64::from);
        if replacement.is_some() || viewport != self.viewport {
            let anchor = self.scroll_anchor();
            if viewport != self.viewport {
                self.grid.set_viewport(viewport)?;
                self.viewport = viewport;
            }
            if let Some(rows) = replacement {
                self.replace_inventory(rows, anchor)?;
            } else {
                self.restore_anchor(anchor, &[]);
            }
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
        set_value(store, "editor.grid_selection", self.selection_value());
        set_value(store, "editor.grid_tiles", UiValue::List(tiles));
        Ok(())
    }

    fn replace_inventory(
        &mut self,
        rows: &Arc<[UiValue]>,
        anchor: Option<ReadingAnchor<RowKey>>,
    ) -> Result<()> {
        self.grid.set_sections(vec![GridSection {
            category: None,
            items: rows
                .iter()
                .filter_map(|row| {
                    Some(GridItem {
                        key: RowKey::Uint(asset_key(row)?),
                        value: row.clone(),
                    })
                })
                .collect(),
        }])?;
        let previous = self.inventory.replace(Arc::clone(rows));
        self.restore_anchor(anchor, previous.as_deref().unwrap_or_default());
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

fn asset_key(row: &UiValue) -> Option<u64> {
    row.as_object()?.get("id")?.as_u64()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inventory(keys: impl IntoIterator<Item = usize>) -> Arc<[UiValue]> {
        keys.into_iter()
            .map(|key| UiValue::Object(Arc::new([("id".into(), (key as u64).into())].into())))
            .collect()
    }

    #[test]
    fn asset_inventory_keeps_the_reading_key_or_its_nearest_old_neighbor() -> Result<()> {
        let mut browser = AssetBrowser::new(NodeId::default())?;
        browser.viewport = [99.0, 100.0];
        browser.grid.set_viewport(browser.viewport)?;
        browser.replace_inventory(&inventory(0..20), None)?;
        let row = tile_height(browser.zoom);
        browser.grid.scroll_to([0.0, row * 6.0 + 10.0]);
        let anchor = browser.scroll_anchor();
        browser.replace_inventory(&inventory([20, 21].into_iter().chain(0..20)), anchor)?;
        assert_eq!(browser.grid.scroll_offset()[1], row * 8.0 + 10.0);

        let anchor = browser.scroll_anchor();
        browser.replace_inventory(&inventory([21, 20, 7].into_iter().chain(8..20)), anchor)?;
        assert_eq!(browser.grid.scroll_offset()[1], row * 2.0 + 10.0);
        Ok(())
    }
}
