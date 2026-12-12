use std::sync::Arc;

use fret_base::{BaseRuntime, CollectionItem, ReadingAnchor, SizeModel, VirtualAxis};
use fret_core::{
    DirtyFlags, InputEvent, InputResponse, Modifiers, NodeId, PointerButton, PointerId, UiTree,
    UiValue,
    input::PointerCapture,
    layout::{LayoutDirection, Length, OverflowAnchor, Position, RootSizing},
    paint::{PaintOverlay, PaintOverlayContext},
};
use fret_data::{
    DataStore,
    patch::{MountedBlueprint, VirtualRowPool},
};
use fret_grid::{Cell, Grid, GridItem, GridLayout, GridSection, GridSlot, RowKey};
use fret_host::session::HostedSurface;
use fret_render::{BorderWidths, Color, DrawList, QuadPaint, Rect};

use super::{Result, STUDIO_REGISTRY, package, set_value};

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
    listbox: NodeId,
    pool: VirtualRowPool<RowKey>,
    window_keys: Vec<RowKey>,
    window_offset: Option<[f64; 2]>,
}

struct Marquee {
    pointer: PointerId,
    start: [f32; 2],
    end: [f32; 2],
    content_start: [f64; 2],
    additive: bool,
}

impl AssetBrowser {
    pub fn new(view: NodeId, listbox: NodeId, surface: NodeId) -> Result<Self> {
        let zoom = 96;
        let source = include_str!("asset_tile.fret");
        let module = package::compile(
            "asset_tile.fret",
            &[("asset_tile.fret", source)],
            STUDIO_REGISTRY,
        )?
        .compile(fret_base::CONTROL_TAGS)?;
        Ok(Self {
            view,
            grid: Grid::new(layout(zoom))?,
            zoom,
            viewport: [0.0; 2],
            inventory: None,
            scroll_request: None,
            marquee: None,
            listbox,
            pool: VirtualRowPool::new(
                module,
                "EditorAssetTile",
                usize::MAX,
                ["asset_key", "label", "kind"],
            )
            .with_presenting_surface(surface),
            window_keys: Vec::new(),
            window_offset: None,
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
            self.window_offset = None;
        }
        Ok(())
    }

    pub fn select(&mut self, key: &RowKey, modifiers: Modifiers) {
        self.grid.select_item(key, modifiers);
    }

    pub fn merge_visible_selection(&mut self, keys: &[UiValue]) {
        let toggle = Modifiers {
            ctrl: true,
            ..Default::default()
        };
        // The listbox proposes selection only for its mounted window.
        for key in &self.window_keys {
            let requested = keys.contains(&key.to_value());
            if self.grid.selected().contains(key) != requested {
                self.grid.select_item(key, toggle);
            }
        }
    }

    pub fn selection_value(&self) -> UiValue {
        let mut keys: Vec<_> = self.grid.selected().iter().map(RowKey::to_value).collect();
        keys.sort_unstable_by_key(UiValue::as_u64);
        UiValue::List(keys.into())
    }

    pub fn sync(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        controls: &mut BaseRuntime,
        mount: &MountedBlueprint,
    ) -> Result<()> {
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
                Some(Arc::clone(rows))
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
            self.window_offset = None;
            if viewport != self.viewport {
                self.grid.set_viewport(viewport)?;
                self.viewport = viewport;
            }
            if let Some(rows) = replacement {
                self.replace_inventory(rows, anchor, store)?;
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
        self.pool.inherit_themes(tree, store, mount, self.view)?;
        if self.window_offset == Some(self.grid.scroll_offset()) {
            return Ok(());
        }
        let plan = self.grid.plan(&[]);
        set_value(
            store,
            "editor.grid_height",
            UiValue::F64(plan.content_size[1]),
        );
        set_value(store, "editor.grid_zoom", i64::from(self.zoom).into());
        let id = controls
            .control(self.listbox)
            .ok_or("Missing asset Listbox")?;
        let mut items = Vec::new();
        let mut fields = Vec::new();
        let mut keys = Vec::new();
        let mut rects = Vec::new();
        for tile in plan.tiles {
            let GridSlot::Item(key) = tile.slot else {
                continue;
            };
            let Some(asset) = self.grid.item(&key).and_then(|item| item.value.as_object()) else {
                continue;
            };
            let label = asset
                .get("label")
                .and_then(UiValue::as_str)
                .unwrap_or("Untitled");
            let kind = asset
                .get("kind")
                .and_then(UiValue::as_str)
                .unwrap_or("Asset");
            items.push(CollectionItem::new_typed(key.clone(), label));
            fields.push([key.to_value(), label.into(), kind.into()]);
            keys.push(key);
            rects.push(tile.rect);
        }
        if !controls.set_collection_items_by_key(tree, id, items)
            || !controls.reconcile_collection_window_by_key(
                tree,
                store,
                id,
                &mut self.pool,
                fields.iter().map(<[_; 3]>::as_slice).enumerate(),
            )?
        {
            return Err("Asset Listbox rejected its collection window".into());
        }
        let px = |value: f64| Length::Px(value as f32);
        for (key, rect) in keys.iter().zip(rects) {
            let row = self.pool.row_mount(key).ok_or("Missing asset tile")?.root();
            tree.set_root_sizing(row, RootSizing::Intrinsic { max: None })?;
            tree.node_mut(row)?.edit_style(|style| {
                style.position = Position::Absolute;
                style.inset.start = px(rect.x + plan.scroll_offset[0] + GAP * 0.5);
                style.inset.top = px(rect.y + plan.scroll_offset[1] + GAP * 0.5);
                style.w = None;
                style.h = None;
                style.width = px((rect.width - GAP).min(self.viewport[0] - GAP).max(0.0));
                style.height = px(rect.height - GAP);
                style.overflow_anchor = OverflowAnchor::None;
            })?;
        }
        self.window_keys = keys;
        self.window_offset = Some(plan.scroll_offset);
        Ok(())
    }

    fn replace_inventory(
        &mut self,
        rows: Arc<[UiValue]>,
        anchor: Option<ReadingAnchor<RowKey>>,
        store: &mut DataStore,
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
        set_value(store, "editor.grid_selection", self.selection_value());
        let previous = self.inventory.replace(rows);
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
                set_value(
                    &mut ui.store,
                    "editor.grid_selection",
                    self.selection_value(),
                );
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
        let mut browser =
            AssetBrowser::new(NodeId::default(), NodeId::default(), NodeId::default())?;
        let mut store = DataStore::new();
        browser.viewport = [99.0, 100.0];
        browser.grid.set_viewport(browser.viewport)?;
        browser.replace_inventory(inventory(0..20), None, &mut store)?;
        browser.select(&RowKey::Uint(6), Modifiers::default());
        let row = tile_height(browser.zoom);
        browser.grid.scroll_to([0.0, row * 6.0 + 10.0]);
        let anchor = browser.scroll_anchor();
        browser.replace_inventory(
            inventory([20, 21].into_iter().chain(0..20)),
            anchor,
            &mut store,
        )?;
        let selection = store.find_path("editor.grid_selection").unwrap();
        assert_eq!(
            store.get(selection).and_then(UiValue::as_list),
            Some([6u64.into()].as_slice())
        );
        assert_eq!(browser.grid.scroll_offset()[1], row * 8.0 + 10.0);

        let anchor = browser.scroll_anchor();
        browser.replace_inventory(
            inventory([21, 20, 7].into_iter().chain(8..20)),
            anchor,
            &mut store,
        )?;
        assert_eq!(
            store.get(selection).and_then(UiValue::as_list),
            Some([].as_slice())
        );
        assert_eq!(browser.grid.scroll_offset()[1], row * 2.0 + 10.0);
        Ok(())
    }
}
