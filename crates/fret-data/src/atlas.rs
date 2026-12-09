//! Hostless `tex-packer` import, texture descriptors, and verified LiveOps bundles.

#[path = "asset/live_ops.rs"]
mod live_ops;

use std::collections::{BTreeMap, btree_map::Entry};
use std::fmt;
use std::marker::PhantomData;

use fret_core::{AtlasRegion, OccupantId, TreeError, UiTree};
use fret_render::{Affine2d, NineSliceInsets, Rect, UvRect};
use serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

use crate::asset::{AssetRef, AssetUri, TextureResolution};

pub use live_ops::{
    LiveOpsAssetProvider, LiveOpsEntry, LiveOpsManifest, LiveOpsManifestError, ManifestPatchError,
    ManifestPatchPlan,
};

const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
const MAX_PAGES: usize = u16::MAX as usize + 1;
const MAX_SPRITES: usize = 65_536;

#[derive(Debug, Error)]
#[non_exhaustive]
/// An atlas or sprite failed parsing or validation.
pub enum AtlasError {
    #[error("invalid atlas JSON: {0}")]
    /// The atlas metadata is not valid JSON.
    Json(#[from] serde_json::Error),
    #[error("invalid atlas: {0}")]
    /// The metadata violates a resource map invariant.
    Invalid(String),
}

/// An atlas image whose texture registration is owned by the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtlasPage {
    /// Asset URI of the packed image.
    pub image: AssetUri,
    /// Dimensions of the packed page in pixels.
    pub size: [u32; 2],
}

/// An integer rectangle in packed atlas pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtlasRect {
    /// Left edge of the rectangle in pixels.
    pub x: u32,
    /// Top edge of the rectangle in pixels.
    pub y: u32,
    #[serde(rename = "w")]
    /// Horizontal extent in pixels.
    pub width: u32,
    #[serde(rename = "h")]
    /// Vertical extent in pixels.
    pub height: u32,
}

impl AtlasRect {
    const fn visible_size(self, rotated: bool) -> [u32; 2] {
        if rotated {
            [self.height, self.width]
        } else {
            [self.width, self.height]
        }
    }

    fn fits(self, [width, height]: [u32; 2]) -> bool {
        self.width != 0
            && self.height != 0
            && self
                .x
                .checked_add(self.width)
                .is_some_and(|end| end <= width)
            && self
                .y
                .checked_add(self.height)
                .is_some_and(|end| end <= height)
    }

    fn uv(self, [width, height]: [u32; 2]) -> UvRect {
        UvRect {
            u0: self.x as f32 / width as f32,
            v0: self.y as f32 / height as f32,
            u1: (self.x + self.width) as f32 / width as f32,
            v1: (self.y + self.height) as f32 / height as f32,
        }
    }
}

/// Fixed caps measured in unrotated pixels from the edges of the visible frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AtlasSlice {
    /// Three horizontal slices with a stretchable center.
    Horizontal {
        /// Width of the left cap in pixels.
        left: u32,
        /// Width of the right cap in pixels.
        right: u32,
    },
    /// Three vertical slices with a stretchable center.
    Vertical {
        /// Height of the top cap in pixels.
        top: u32,
        /// Height of the bottom cap in pixels.
        bottom: u32,
    },
    /// Nine slices with fixed corner caps.
    Nine {
        /// Width of the left cap in pixels.
        left: u32,
        /// Height of the top cap in pixels.
        top: u32,
        /// Width of the right cap in pixels.
        right: u32,
        /// Height of the bottom cap in pixels.
        bottom: u32,
    },
}

impl AtlasSlice {
    fn edges(self) -> [u32; 4] {
        match self {
            Self::Horizontal { left, right } => [left, 0, right, 0],
            Self::Vertical { top, bottom } => [0, top, 0, bottom],
            Self::Nine {
                left,
                top,
                right,
                bottom,
            } => [left, top, right, bottom],
        }
    }

    fn fits(self, [width, height]: [u32; 2]) -> bool {
        let [left, top, right, bottom] = self.edges();
        left.checked_add(right).is_some_and(|caps| caps < width)
            && top.checked_add(bottom).is_some_and(|caps| caps < height)
    }

    fn insets(self, rotated: bool) -> NineSliceInsets {
        let [left, top, right, bottom] = self.edges().map(|edge| edge as f32);
        let [left, top, right, bottom] = if rotated {
            [bottom, left, top, right]
        } else {
            [left, top, right, bottom]
        };
        NineSliceInsets {
            left,
            top,
            right,
            bottom,
            inset_scale: 1.0,
        }
    }
}

/// A named sprite's offline metadata, without a runtime texture ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtlasSprite {
    /// Page index in the resource map.
    pub page: u16,
    /// Rectangle of the packed sprite on its page.
    pub frame: AtlasRect,
    /// Original, unrotated image size before trimming.
    pub source_size: [u32; 2],
    /// Top-left of the visible pixels in the original image.
    pub trim_offset: [u32; 2],
    /// The packer stored the visible pixels rotated 90 degrees clockwise.
    pub rotated: bool,
    /// Optional authored slice borders for scaled rendering.
    pub slice: Option<AtlasSlice>,
}

impl AtlasSprite {
    /// Returns the dimensions of the visible content before packing rotation.
    pub const fn visible_size(self) -> [u32; 2] {
        self.frame.visible_size(self.rotated)
    }

    /// Reports whether the packed frame omits part of the original sprite rectangle.
    pub fn is_trimmed(self) -> bool {
        self.trim_offset != [0, 0] || self.visible_size() != self.source_size
    }

    fn region(self, page_size: [u32; 2]) -> AtlasRegion {
        AtlasRegion {
            uv: self.frame.uv(page_size),
            source_size: self.source_size,
            trim_offset: self.trim_offset,
            visible_size: self.visible_size(),
            rotated: self.rotated,
            nine_slice: self.slice.map(|slice| slice.insets(self.rotated)),
        }
    }
}

/// Block compression of a page. The host selects the transfer and alpha modes at registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtlasCompression {
    /// BC7-compressed texture blocks.
    Bc7,
    /// ASTC-compressed texture blocks.
    Astc {
        /// Width and height of an ASTC block in pixels.
        block: [u32; 2],
    },
}

impl AtlasCompression {
    fn validated_block(self) -> Option<[u32; 2]> {
        match self {
            Self::Bc7 => Some([4, 4]),
            Self::Astc { block } => matches!(
                block,
                [4, 4]
                    | [5, 4 | 5]
                    | [6, 5 | 6]
                    | [8, 5 | 6 | 8]
                    | [10, 5 | 6 | 8 | 10]
                    | [12, 10 | 12]
            )
            .then_some(block),
        }
    }
}

/// Connects one authored texture URI to a region on a caller-owned atlas page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtlasTextureDescriptor<'asset> {
    uri: &'asset AssetUri,
    page: &'asset AtlasPage,
    region: AtlasRegion,
    compression: Option<AtlasCompression>,
}

impl<'asset> AtlasTextureDescriptor<'asset> {
    /// Returns the URI of the packed page image.
    pub fn uri(&self) -> &'asset AssetUri {
        self.uri
    }

    /// Returns the metadata of the sprite's page.
    pub fn page(&self) -> &'asset AtlasPage {
        self.page
    }

    /// Returns the resolved sampling region on the packed page.
    pub fn region(&self) -> AtlasRegion {
        self.region
    }

    /// Compression required by [`ResourceMap::compressed_texture`]. A nine-patch can
    /// use any page format selected by the host.
    pub fn compression(&self) -> Option<AtlasCompression> {
        self.compression
    }

    /// Applies paint metadata while the captured occupant, asset URI, and expected
    /// resolution are current. Bind `Loading` metadata ahead of the first page, or bind
    /// `Ready(page)` after publishing and flushing [`crate::DataStore::set_texture_resolution`].
    /// The host pairs metadata with its current request and registered page.
    pub fn bind_region(
        &self,
        tree: &mut UiTree,
        sprite: OccupantId,
        expected: TextureResolution,
    ) -> Result<bool, TreeError> {
        let Some(resource) = tree
            .texture_resource(sprite.node)
            .copied()
            .filter(|resource| resource.resolution == Some(expected))
        else {
            return Ok(false);
        };
        tree.publish_sprite_atlas(sprite, Some(self.uri.as_str()), resource, self.region)
    }
}

/// Placement for a sprite draw, with the page index left for the caller to resolve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtlasPlacement {
    /// Page index containing the sampled region.
    pub page: u16,
    /// Draw bounds in the coordinate space of `transform`.
    pub bounds: Rect,
    /// Map draw bounds into the requested destination. Identity for unrotated sprites.
    pub transform: Affine2d,
    /// Normalized UV bounds of the region.
    pub uv: UvRect,
    /// Packed-axis insets for the existing nine-slice draw path, including three-slice caps.
    pub nine_slice: Option<NineSliceInsets>,
}

/// Validated atlas pages and named sprites, independent of image decoding and GPU registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "CookedAtlas")]
pub struct ResourceMap {
    pages: Vec<AtlasPage>,
    sprites: BTreeMap<String, AtlasSprite>,
}

impl ResourceMap {
    /// Creates a builder for validated pages and sprites.
    pub fn builder() -> ResourceMapBuilder {
        ResourceMapBuilder::default()
    }

    /// Reads `tex-packer` JSON array or hash output up to 16 MiB, with at most 65,536 pages
    /// and 65,536 sprites total. Page indexes follow ascending packer page-ID order.
    /// Relative page image names resolve next to the descriptor; defaults are `<stem>.png`
    /// for one page and `<stem>_<page-id>.png` for multiple pages.
    ///
    /// Trimmed frames use `sourceSize` and `spriteSourceSize`. Optional fixed caps use either
    /// `nineSlice` (`left`, `top`, `right`, `bottom`) or `threeSlice` (`axis`: `horizontal`
    /// or `vertical`, and `start`, `end`), in unrotated visible pixels.
    pub fn from_tex_packer(descriptor: &AssetUri, json: &[u8]) -> Result<Self, AtlasError> {
        if json.len() > MAX_JSON_BYTES {
            return Err(AtlasError::Invalid("JSON byte limit exceeded".into()));
        }
        let Document {
            pages,
            frames,
            meta,
        } = serde_json::from_slice(json)?;
        let pages = match (pages, frames) {
            (Some(pages), None) => {
                let mut sorted = BTreeMap::new();
                for page in pages.0 {
                    if sorted.insert(page.id, page).is_some() {
                        return Err(AtlasError::Invalid("duplicate page ID".into()));
                    }
                }
                sorted
            }
            (None, Some(frames)) => group_frames(frames.0, meta.size)?,
            _ => return Err(AtlasError::Invalid("expected `pages` or `frames`".into())),
        };

        let single_page = pages.len() == 1;
        let file = descriptor.as_str().rsplit('/').next().unwrap_or_default();
        let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
        let mut builder = Self::builder();
        let mut default_image = meta.image.filter(|_| single_page);
        for (id, page) in pages {
            let image = page.image.or_else(|| default_image.take());
            let image = image.unwrap_or_else(|| {
                if single_page {
                    format!("{stem}.png")
                } else {
                    format!("{stem}_{id}.png")
                }
            });
            let image = AssetRef::new(&image)
                .and_then(|reference| descriptor.resolve(&reference))
                .map_err(|err| AtlasError::Invalid(format!("page {id} image `{image}`: {err}")))?;
            let page_index = builder.add_page(AtlasPage {
                image,
                size: [page.width, page.height],
            })?;
            for mut frame in page.frames {
                let key = frame.key.take().ok_or_else(|| {
                    AtlasError::Invalid(format!("page {id} has a frame without a `key`"))
                })?;
                let sprite = frame.into_sprite(&key, page_index)?;
                builder.add_sprite(key, sprite)?;
            }
        }
        builder.build()
    }

    /// Returns the packed pages in index order.
    pub fn pages(&self) -> &[AtlasPage] {
        &self.pages
    }

    /// Looks up a packed sprite by its authored key.
    pub fn sprite(&self, key: &str) -> Option<AtlasSprite> {
        self.sprites.get(key).copied()
    }

    /// Iterates named sprites in ascending name order.
    pub fn sprites(&self) -> impl ExactSizeIterator<Item = (&str, AtlasSprite)> {
        self.sprites
            .iter()
            .map(|(name, sprite)| (name.as_str(), *sprite))
    }

    /// Produces an `asset://` binding to a BC7 or ASTC page. The cooked page extent
    /// includes any block padding. Individual sprite UVs can fall inside a block.
    pub fn compressed_texture<'asset>(
        &'asset self,
        uri: &'asset AssetUri,
        key: &str,
        compression: AtlasCompression,
    ) -> Result<AtlasTextureDescriptor<'asset>, AtlasError> {
        let mut descriptor = self.texture_descriptor(uri, key, "asset")?;
        let [block_width, block_height] = compression
            .validated_block()
            .ok_or_else(|| AtlasError::Invalid("invalid ASTC block extent".into()))?;
        let [width, height] = descriptor.page.size;
        if !width.is_multiple_of(block_width) || !height.is_multiple_of(block_height) {
            return Err(AtlasError::Invalid(format!(
                "page `{}` is not aligned to {block_width}x{block_height} compression blocks",
                descriptor.page.image,
            )));
        }
        descriptor.compression = Some(compression);
        Ok(descriptor)
    }

    /// Produces a `ninepatch://` binding using validated nine-slice caps from an atlas.
    /// Represent a standalone nine-patch image as a single full-page sprite.
    pub fn nine_patch_texture<'asset>(
        &'asset self,
        uri: &'asset AssetUri,
        key: &str,
    ) -> Result<AtlasTextureDescriptor<'asset>, AtlasError> {
        let descriptor = self.texture_descriptor(uri, key, "ninepatch")?;
        if !matches!(
            self.sprite(key).and_then(|sprite| sprite.slice),
            Some(AtlasSlice::Nine { .. })
        ) {
            return Err(AtlasError::Invalid(format!(
                "sprite `{key}` has no nine-slice caps"
            )));
        }
        Ok(descriptor)
    }

    fn texture_descriptor<'asset>(
        &'asset self,
        uri: &'asset AssetUri,
        key: &str,
        scheme: &str,
    ) -> Result<AtlasTextureDescriptor<'asset>, AtlasError> {
        if uri.scheme() != Some(scheme) {
            return Err(AtlasError::Invalid(format!(
                "`{uri}` must use `{scheme}://`"
            )));
        }
        let sprite = self
            .sprite(key)
            .ok_or_else(|| AtlasError::Invalid(format!("unknown sprite `{key}`")))?;
        let page = &self.pages[usize::from(sprite.page)];
        Ok(AtlasTextureDescriptor {
            uri,
            page,
            region: sprite.region(page.size),
            compression: None,
        })
    }

    /// Places the visible pixels within `destination`, the bounds of the original source image.
    /// Draw using the returned bounds, UVs and insets under `transform`, with the caller's
    /// registered texture for `page`.
    pub fn placement(&self, key: &str, destination: Rect) -> Option<AtlasPlacement> {
        let sprite = self.sprite(key)?;
        let page = self.pages.get(usize::from(sprite.page))?;
        let region = sprite.region(page.size);
        let mut bounds = destination;
        if sprite.is_trimmed() {
            let [width, height] = sprite.visible_size();
            let [source_width, source_height] = sprite.source_size;
            let [left, top] = sprite.trim_offset;
            let scale_x = destination.width / source_width as f32;
            let scale_y = destination.height / source_height as f32;
            bounds = Rect::new(
                destination.x + left as f32 * scale_x,
                destination.y + top as f32 * scale_y,
                width as f32 * scale_x,
                height as f32 * scale_y,
            );
        }
        let transform = if sprite.rotated {
            let transform = Affine2d::from_cols(
                [0.0, -1.0],
                [1.0, 0.0],
                [bounds.x, bounds.y + bounds.height],
            );
            bounds = Rect::new(0.0, 0.0, bounds.height, bounds.width);
            transform
        } else {
            Affine2d::IDENTITY
        };
        Some(AtlasPlacement {
            page: sprite.page,
            bounds,
            transform,
            uv: region.uv,
            nine_slice: region.nine_slice,
        })
    }
}

/// Validates pages and frames for tools that assemble atlases without `tex-packer`.
#[derive(Debug, Default)]
pub struct ResourceMapBuilder {
    pages: Vec<AtlasPage>,
    sprites: BTreeMap<String, AtlasSprite>,
}

impl ResourceMapBuilder {
    /// Adds a page and returns its stable index for subsequent sprites.
    pub fn add_page(&mut self, page: AtlasPage) -> Result<u16, AtlasError> {
        let index = u16::try_from(self.pages.len())
            .map_err(|_| AtlasError::Invalid("page count limit exceeded".into()))?;
        if page.size.contains(&0) {
            return Err(AtlasError::Invalid(format!(
                "page `{}` has an empty size",
                page.image
            )));
        }
        self.pages.push(page);
        Ok(index)
    }

    /// Adds a named sprite, validating its page and geometry.
    pub fn add_sprite(
        &mut self,
        key: impl Into<String>,
        sprite: AtlasSprite,
    ) -> Result<(), AtlasError> {
        if self.sprites.len() >= MAX_SPRITES {
            return Err(AtlasError::Invalid("sprite count limit exceeded".into()));
        }
        let key = key.into();
        let invalid = |reason| AtlasError::Invalid(format!("sprite `{key}` {reason}"));
        if key.is_empty() {
            return Err(AtlasError::Invalid("sprite names must not be empty".into()));
        }
        let page = self
            .pages
            .get(usize::from(sprite.page))
            .ok_or_else(|| invalid("references a missing page"))?;
        if !sprite.frame.fits(page.size) {
            return Err(invalid("has a frame outside the atlas page"));
        }
        let [left, top] = sprite.trim_offset;
        let [width, height] = sprite.visible_size();
        let visible = AtlasRect {
            x: left,
            y: top,
            width,
            height,
        };
        if !visible.fits(sprite.source_size) {
            return Err(invalid("has a visible frame outside its source image"));
        }
        if sprite
            .slice
            .is_some_and(|slice| !slice.fits([width, height]))
        {
            return Err(invalid("has no center within its slice caps"));
        }
        match self.sprites.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(sprite);
            }
            Entry::Occupied(entry) => {
                return Err(AtlasError::Invalid(format!(
                    "duplicate sprite `{}`",
                    entry.key()
                )));
            }
        }
        Ok(())
    }

    /// Validates the accumulated map and returns immutable lookup tables.
    pub fn build(self) -> Result<ResourceMap, AtlasError> {
        if self.pages.is_empty() {
            return Err(AtlasError::Invalid("atlas has no pages".into()));
        }
        Ok(ResourceMap {
            pages: self.pages,
            sprites: self.sprites,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename = "ResourceMap")]
struct CookedAtlas {
    pages: Pages<AtlasPage>,
    sprites: Sprites<AtlasSprite>,
}

impl TryFrom<CookedAtlas> for ResourceMap {
    type Error = AtlasError;

    fn try_from(cooked: CookedAtlas) -> Result<Self, Self::Error> {
        let mut builder = Self::builder();
        for page in cooked.pages.0 {
            builder.add_page(page)?;
        }
        for (key, sprite) in cooked.sprites.0 {
            builder.add_sprite(key, sprite)?;
        }
        builder.build()
    }
}

#[derive(Deserialize)]
struct Document {
    pages: Option<Pages<PackedPage>>,
    frames: Option<Sprites<PackedFrame>>,
    #[serde(default)]
    meta: Meta,
}

#[derive(Default, Deserialize)]
struct Meta {
    image: Option<String>,
    size: Option<PixelSize>,
}

#[derive(Clone, Copy, Deserialize)]
struct PixelSize {
    #[serde(rename = "w")]
    width: u32,
    #[serde(rename = "h")]
    height: u32,
}

#[derive(Deserialize)]
struct PackedPage {
    id: u32,
    width: u32,
    height: u32,
    image: Option<String>,
    #[serde(deserialize_with = "read_frames")]
    frames: Vec<PackedFrame>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackedFrame {
    key: Option<String>,
    #[serde(default)]
    page: u32,
    page_size: Option<PixelSize>,
    frame: AtlasRect,
    #[serde(default)]
    rotated: bool,
    trimmed: Option<bool>,
    source_size: Option<PixelSize>,
    sprite_source_size: Option<AtlasRect>,
    three_slice: Option<ThreeSlice>,
    nine_slice: Option<FourInsets>,
}

impl PackedFrame {
    fn into_sprite(self, key: &str, page: u16) -> Result<AtlasSprite, AtlasError> {
        let invalid = |reason| AtlasError::Invalid(format!("sprite `{key}` {reason}"));
        let slice = match (self.three_slice, self.nine_slice) {
            (Some(_), Some(_)) => {
                return Err(invalid("declares both three-slice and nine-slice caps"));
            }
            (Some(ThreeSlice { axis, start, end }), None) => Some(match axis {
                SliceAxis::Horizontal => AtlasSlice::Horizontal {
                    left: start,
                    right: end,
                },
                SliceAxis::Vertical => AtlasSlice::Vertical {
                    top: start,
                    bottom: end,
                },
            }),
            (
                None,
                Some(FourInsets {
                    left,
                    top,
                    right,
                    bottom,
                }),
            ) => Some(AtlasSlice::Nine {
                left,
                top,
                right,
                bottom,
            }),
            (None, None) => None,
        };
        let size = self.frame.visible_size(self.rotated);
        let trim_offset = if let Some(rect) = self.sprite_source_size {
            if [rect.width, rect.height] != size {
                return Err(invalid("has inconsistent packed and visible dimensions"));
            }
            [rect.x, rect.y]
        } else {
            [0, 0]
        };
        let sprite = AtlasSprite {
            page,
            frame: self.frame,
            source_size: self
                .source_size
                .map_or(size, |source| [source.width, source.height]),
            trim_offset,
            rotated: self.rotated,
            slice,
        };
        let trimmed = sprite.is_trimmed();
        if (trimmed || self.trimmed == Some(true))
            && (self.source_size.is_none() || self.sprite_source_size.is_none())
        {
            return Err(invalid("is missing trim geometry"));
        }
        if trimmed && self.trimmed == Some(false) {
            return Err(invalid("has an inconsistent trim flag"));
        }
        Ok(sprite)
    }
}

#[derive(Deserialize)]
struct ThreeSlice {
    axis: SliceAxis,
    start: u32,
    end: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum SliceAxis {
    Horizontal,
    Vertical,
}

#[derive(Deserialize)]
struct FourInsets {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

fn group_frames(
    frames: BTreeMap<String, PackedFrame>,
    default_size: Option<PixelSize>,
) -> Result<BTreeMap<u32, PackedPage>, AtlasError> {
    let mut pages = BTreeMap::new();
    for (key, mut frame) in frames {
        let id = frame.page;
        let PixelSize { width, height } = frame
            .page_size
            .or(default_size)
            .ok_or_else(|| AtlasError::Invalid(format!("sprite `{key}` has no page size")))?;
        let page = pages.entry(id).or_insert_with(|| PackedPage {
            id,
            width,
            height,
            image: None,
            frames: Vec::new(),
        });
        if [page.width, page.height] != [width, height] {
            return Err(AtlasError::Invalid(format!(
                "conflicting sizes for page {id}"
            )));
        }
        frame.key = Some(key);
        page.frames.push(frame);
    }
    Ok(pages)
}

struct Pages<T>(Vec<T>);

trait PageRecord {
    fn sprite_count(&self) -> usize;
}

impl PageRecord for PackedPage {
    fn sprite_count(&self) -> usize {
        self.frames.len()
    }
}

impl PageRecord for AtlasPage {
    fn sprite_count(&self) -> usize {
        0
    }
}

impl<'de, T: Deserialize<'de> + PageRecord> Deserialize<'de> for Pages<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut sprite_count = 0;
        read_list(deserializer, MAX_PAGES, "page", |page: &T| {
            sprite_count += page.sprite_count();
            if sprite_count > MAX_SPRITES {
                Err("sprite count limit exceeded")
            } else {
                Ok(())
            }
        })
        .map(Self)
    }
}

fn read_frames<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<PackedFrame>, D::Error> {
    read_list(deserializer, MAX_SPRITES, "sprite", |_| Ok(()))
}

fn read_list<'de, D, T, F>(
    deserializer: D,
    limit: usize,
    item: &'static str,
    check: F,
) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
    F: FnMut(&T) -> Result<(), &'static str>,
{
    struct List<T, F> {
        limit: usize,
        item: &'static str,
        check: F,
        value: PhantomData<T>,
    }
    impl<'de, T, F> Visitor<'de> for List<T, F>
    where
        T: Deserialize<'de>,
        F: FnMut(&T) -> Result<(), &'static str>,
    {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(formatter, "at most {} {} records", self.limit, self.item)
        }

        fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut entries = Vec::new();
            while entries.len() < self.limit {
                let Some(entry) = seq.next_element()? else {
                    return Ok(entries);
                };
                (self.check)(&entry).map_err(de::Error::custom)?;
                entries.push(entry);
            }
            if seq.next_element::<IgnoredAny>()?.is_some() {
                return Err(de::Error::custom(format_args!(
                    "{} count limit exceeded",
                    self.item
                )));
            }
            Ok(entries)
        }
    }
    deserializer.deserialize_seq(List {
        limit,
        item,
        check,
        value: PhantomData,
    })
}

struct Sprites<T>(BTreeMap<String, T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Sprites<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SpriteVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for SpriteVisitor<T> {
            type Value = Sprites<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a map of uniquely named sprites")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    if entries.len() >= MAX_SPRITES {
                        return Err(de::Error::custom("sprite count limit exceeded"));
                    }
                    match entries.entry(key) {
                        Entry::Vacant(entry) => {
                            entry.insert(map.next_value()?);
                        }
                        Entry::Occupied(entry) => {
                            return Err(de::Error::custom(format_args!(
                                "duplicate sprite `{}`",
                                entry.key()
                            )));
                        }
                    }
                }
                Ok(Sprites(entries))
            }
        }

        deserializer.deserialize_map(SpriteVisitor(PhantomData))
    }
}
