use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher, Hash};

use fret_render::{
    IconId, Rect,
    raster::{GlyphVariant, RasterContent, RasterImage},
};

use crate::{
    abi::{FRET_ERR_CAPACITY, FRET_ERR_INVALID_ARGUMENT, FretResult},
    arena::{Allocator, Buffer},
};

use super::types::*;

pub(super) const PAGE_SIDE: u32 = 1024;
pub(super) const TILE_LIMIT: u32 = PAGE_SIDE - 2;
const ROW_ALIGNMENT: u32 = 256;
const PLACEMENT_ALIGNMENT: u32 = 512;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) enum RasterKey {
    Glyph(GlyphVariant, bool),
    Icon(IconId, [u32; 2]),
}

#[derive(Clone, Copy)]
pub(super) struct Tile {
    pub page: u32,
    pub uv: [f32; 4],
    pub bounds: Rect,
    pub color: bool,
}

#[derive(Clone, Copy)]
struct Shelf {
    page: u32,
    origin_y: u32,
    width: u32,
    height: u32,
    color: bool,
    private: bool,
}

#[derive(Clone, Copy)]
struct TileCopy {
    shelf: usize,
    x: u32,
    width: u32,
    height: u32,
    source: usize,
}

#[derive(Clone, Copy)]
struct CachedTile {
    key: RasterKey,
    tile: Option<Tile>,
}

pub(super) struct Atlas {
    pub ops: Buffer<FretAtlasOp>,
    pub staging: Buffer<u8>,
    pixels: Buffer<u8>,
    shelves: Buffer<Shelf>,
    tiles: Buffer<TileCopy>,
    // Open shelves for the four format/privacy combinations.
    open: [Option<usize>; 4],
    pages: u32,
    recent: [Option<CachedTile>; 256],
}

impl Atlas {
    pub fn new(allocator: Allocator) -> Self {
        Self {
            ops: Buffer::new(allocator),
            staging: Buffer::new(allocator),
            pixels: Buffer::new(allocator),
            shelves: Buffer::new(allocator),
            tiles: Buffer::new(allocator),
            open: [None; 4],
            pages: 0,
            recent: [None; 256],
        }
    }

    pub fn clear(&mut self) {
        self.ops.clear();
        self.staging.clear();
        self.pixels.clear();
        self.shelves.clear();
        self.tiles.clear();
        self.open.fill(None);
        self.recent.fill(None);
        self.pages = 0;
    }

    fn cache_index(key: RasterKey) -> usize {
        BuildHasherDefault::<DefaultHasher>::default().hash_one(key) as usize % 256
    }

    pub fn lookup(&self, key: RasterKey) -> Option<Option<Tile>> {
        self.recent[Self::cache_index(key)]
            .filter(|entry| entry.key == key)
            .map(|entry| entry.tile)
    }

    pub fn remember(&mut self, key: RasterKey, tile: Option<Tile>) {
        self.recent[Self::cache_index(key)] = Some(CachedTile { key, tile });
    }

    pub fn insert(&mut self, image: &RasterImage, bounds: Rect, private: bool) -> FretResult<Tile> {
        let width = image.placement.width;
        let height = image.placement.height;
        let color = image.content == RasterContent::Color;
        let bytes_per_pixel = if color { 4 } else { 1 };
        if width == 0
            || height == 0
            || width > TILE_LIMIT
            || height > TILE_LIMIT
            || image.data.len() != (width * height * bytes_per_pixel) as usize
        {
            return Err(FRET_ERR_INVALID_ARGUMENT);
        }

        let shelf = self.shelf(width + 2, height + 2, color, private)?;
        let record = &mut self.shelves[shelf];
        let x = record.width;
        record.width += width + 2;
        record.height = record.height.max(height + 2);
        let tile = Tile {
            page: record.page,
            uv: [
                x + 1,
                record.origin_y + 1,
                x + 1 + width,
                record.origin_y + 1 + height,
            ]
            .map(|value| value as f32 / PAGE_SIDE as f32),
            bounds,
            color,
        };
        let source = self.pixels.len();
        self.pixels.extend_from_slice(&image.data)?;
        self.tiles.push(TileCopy {
            shelf,
            x,
            width,
            height,
            source,
        })?;
        Ok(tile)
    }

    fn shelf(&mut self, width: u32, height: u32, color: bool, private: bool) -> FretResult<usize> {
        let class = usize::from(color) + 2 * usize::from(private);
        let mut page_and_y = None;
        if let Some(index) = self.open[class] {
            let current = self.shelves[index];
            if current.width + width <= PAGE_SIDE && current.origin_y + height <= PAGE_SIDE {
                return Ok(index);
            }
            let next_y = current.origin_y + current.height;
            if next_y + height <= PAGE_SIDE {
                page_and_y = Some((current.page, next_y));
            }
        }
        let (page, origin_y) = if let Some(reuse) = page_and_y {
            reuse
        } else {
            let page = self.pages;
            self.pages = self.pages.checked_add(1).ok_or(FRET_ERR_CAPACITY)?;
            (page, 0)
        };
        let index = self.shelves.len();
        self.shelves.push(Shelf {
            page,
            origin_y,
            width: 0,
            height: 0,
            color,
            private,
        })?;
        self.open[class] = Some(index);
        Ok(index)
    }

    pub fn finish(&mut self) -> FretResult<()> {
        for shelf in &*self.shelves {
            let (format, bytes_per_pixel) = if shelf.color {
                (FRET_FORMAT_RGBA8_UNORM_SRGB, 4)
            } else {
                (FRET_FORMAT_R8_UNORM, 1)
            };
            let row_pitch = (shelf.width * bytes_per_pixel).next_multiple_of(ROW_ALIGNMENT);
            let start = self
                .staging
                .len()
                .checked_next_multiple_of(PLACEMENT_ALIGNMENT as usize)
                .ok_or(FRET_ERR_CAPACITY)?;
            let staging = FretRange32::new(start, (row_pitch * shelf.height) as usize)?;
            self.staging.resize(start + staging.count as usize, 0)?;
            self.ops.push(FretAtlasOp {
                page: shelf.page,
                format,
                flags: if shelf.private { FRET_ATLAS_PRIVATE } else { 0 },
                page_extent: [PAGE_SIDE; 2],
                origin: [0, shelf.origin_y],
                extent: [shelf.width, shelf.height],
                row_pitch,
                staging,
            })?;
        }

        for tile in &*self.tiles {
            let op = self.ops[tile.shelf];
            let bytes_per_pixel = if op.format == FRET_FORMAT_R8_UNORM {
                1
            } else {
                4
            };
            let packed_pitch = (tile.width * bytes_per_pixel) as usize;
            let start = op.staging.start as usize + ((tile.x + 1) * bytes_per_pixel) as usize;
            for row in 0..tile.height as usize {
                let source = tile.source + row * packed_pitch;
                let target = start + (row + 1) * op.row_pitch as usize;
                self.staging[target..target + packed_pitch]
                    .copy_from_slice(&self.pixels[source..source + packed_pitch]);
            }
        }
        Ok(())
    }
}
