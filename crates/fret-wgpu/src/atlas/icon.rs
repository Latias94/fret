use std::sync::Arc;

use fret_render::{Icon, Rect, raster::IconRasterSize};

use super::{GlyphAtlas, GlyphMaskKind, PADDING, Tile};
use crate::renderer::RenderError;

impl GlyphAtlas {
    pub(crate) fn icon_tile(
        &mut self,
        device: &wgpu::Device,
        icon: &Icon,
        (raster_bounds, placement, density): (Rect, Rect, [f32; 2]),
        pins: &mut Vec<Arc<()>>,
        visible: impl FnOnce(Rect) -> bool,
    ) -> Result<Option<Tile>, RenderError> {
        let mask_kind = GlyphMaskKind::LinearIcon;
        let extent = self.page_extent(device, mask_kind);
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
                self.rasterizations += 1;
                if !self.icon_rasterizer.render(icon, size, &mut self.scratch) {
                    return Ok(None);
                }
                let tile = self.store_image(device, extent, mask_kind, Rect::default())?;
                self.icons.insert(key, tile);
                tile
            }
        };
        self.pin(tile, pins);
        Ok(Some(Tile { bounds, ..tile }))
    }
}
