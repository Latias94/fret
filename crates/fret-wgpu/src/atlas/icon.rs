use fret_render::{Icon, Rect, raster::IconRasterSize};

use super::{GlyphAtlas, GlyphMaskKind, GlyphPagePin, PADDING, Tile, page::PageKind};
use crate::renderer::RenderError;

impl GlyphAtlas {
    pub(crate) fn icon_tile(
        &mut self,
        device: &wgpu::Device,
        icon: &Icon,
        (raster_bounds, placement, density): (Rect, Rect, [f32; 2]),
        pins: &mut Vec<GlyphPagePin>,
        visible: impl FnOnce(Rect) -> bool,
    ) -> Result<Option<Tile>, RenderError> {
        let mask_kind = GlyphMaskKind::LinearIcon;
        let kind = PageKind::Coverage;
        let extent = self.page_extent(device, kind);
        let Some(size) = IconRasterSize::new(
            icon,
            raster_bounds,
            density,
            extent.saturating_sub(2 * PADDING),
        ) else {
            return Ok(None);
        };
        let bounds = size.paint_bounds(placement);
        if !visible(bounds) {
            return Ok(None);
        }
        let [width, height] = size.pixels();
        // The page stores texel coordinates in 16 bits, and both extents fit the page.
        let key = (icon.id(), width | (height << 16));
        let tile = match self.icons.get(&key).copied() {
            Some(tile) => tile,
            None => {
                if !self.request_raster() {
                    return Ok(None);
                }
                if !self.icon_rasterizer.render(icon, size, &mut self.scratch) {
                    return Ok(None);
                }
                let stored = self.store_image(device, extent, kind, mask_kind, Rect::default());
                let Some(tile) = self.defer_when_full(stored.map(Some))? else {
                    return Ok(None);
                };
                self.icons.insert(key, tile);
                self.pages[tile.page as usize]
                    .as_mut()
                    .expect("resident icon page")
                    .icons
                    .push(key);
                tile
            }
        };
        self.pin(tile, pins);
        Ok(Some(Tile { bounds, ..tile }))
    }
}
