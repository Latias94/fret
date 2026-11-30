//! Hostless `tex-packer` atlas metadata.

use std::collections::{BTreeMap, btree_map::Entry};

use fret_render::{NineSliceInsets, TextureId, UvRect};
use serde::Deserialize;
use thiserror::Error;

use crate::asset::AssetUri;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AtlasError {
    #[error("invalid atlas JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid atlas: {0}")]
    Invalid(String),
}

/// An atlas image to load and register under `texture`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtlasPage {
    pub texture: TextureId,
    pub image: AssetUri,
    pub size: [u32; 2],
}

/// Render data for a named sprite in an atlas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtlasSprite {
    pub texture: TextureId,
    pub uv: UvRect,
    pub nine_slice: Option<NineSliceInsets>,
}

/// Atlas pages and named sprite regions, independent of image decoding and GPU registration.
#[derive(Debug)]
pub struct ResourceMap {
    pages: Vec<AtlasPage>,
    sprites: BTreeMap<String, AtlasSprite>,
}

impl ResourceMap {
    /// Reads `tex-packer` JSON array or hash output. Page texture IDs are assigned in
    /// ascending page-ID order, starting at `first_texture`. Image names default to
    /// `<descriptor>.png` or `<descriptor>_<page-id>.png` for multiple pages.
    ///
    /// Export with trimming and rotation disabled. Add an optional `nineSlice` object
    /// with `left`, `top`, `right`, and `bottom` source-pixel insets to a frame.
    pub fn from_tex_packer(
        descriptor: &AssetUri,
        json: &[u8],
        first_texture: TextureId,
    ) -> Result<Self, AtlasError> {
        let document: Document = serde_json::from_slice(json)?;
        let pages = match (document.pages, document.frames) {
            (Some(pages), None) => {
                let mut by_id = BTreeMap::new();
                for ArrayPage { id, page } in pages {
                    if by_id.insert(id, page).is_some() {
                        return Err(AtlasError::Invalid("duplicate page ID".into()));
                    }
                }
                by_id
            }
            (None, Some(frames)) => group_frames(frames, document.meta.size)?,
            _ => return Err(AtlasError::Invalid("expected `pages` or `frames`".into())),
        };
        if pages.is_empty() {
            return Err(AtlasError::Invalid("descriptor has no pages".into()));
        }

        let single_page = pages.len() == 1;
        let file = descriptor.as_str().rsplit('/').next().unwrap_or_default();
        let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
        let mut resources = Self {
            pages: Vec::with_capacity(pages.len()),
            sprites: BTreeMap::new(),
        };
        for (index, (id, page)) in pages.into_iter().enumerate() {
            let [width, height] = [page.width, page.height];
            if width == 0 || height == 0 {
                return Err(AtlasError::Invalid(format!("page {id} has an empty size")));
            }
            let texture = u32::try_from(index)
                .ok()
                .and_then(|offset| first_texture.0.checked_add(offset))
                .map(TextureId)
                .ok_or_else(|| AtlasError::Invalid("atlas texture IDs overflow".into()))?;
            let image = page
                .image
                .or_else(|| single_page.then(|| document.meta.image.clone()).flatten());
            let image = image.unwrap_or_else(|| {
                if single_page {
                    format!("{stem}.png")
                } else {
                    format!("{stem}_{id}.png")
                }
            });
            let image_uri = AssetUri::new(&image)
                .map_err(|err| AtlasError::Invalid(format!("page {id} image `{image}`: {err}")))?;
            for NamedFrame { key, frame } in page.frames {
                let sprite = frame.sprite(&key, texture, [width, height])?;
                match resources.sprites.entry(key) {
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
            }
            resources.pages.push(AtlasPage {
                texture,
                image: descriptor.resolve(&image_uri),
                size: [width, height],
            });
        }
        Ok(resources)
    }

    pub fn pages(&self) -> &[AtlasPage] {
        &self.pages
    }

    pub fn sprite(&self, key: &str) -> Option<AtlasSprite> {
        self.sprites.get(key).copied()
    }

    /// Iterates named sprites in ascending name order.
    pub fn sprites(&self) -> impl ExactSizeIterator<Item = (&str, AtlasSprite)> {
        self.sprites
            .iter()
            .map(|(name, sprite)| (name.as_str(), *sprite))
    }
}

#[derive(Deserialize)]
struct Document {
    pages: Option<Vec<ArrayPage>>,
    frames: Option<BTreeMap<String, HashFrame>>,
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
    w: u32,
    h: u32,
}

#[derive(Deserialize)]
struct Page {
    width: u32,
    height: u32,
    image: Option<String>,
    frames: Vec<NamedFrame>,
}

#[derive(Deserialize)]
struct ArrayPage {
    id: u32,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize)]
struct NamedFrame {
    key: String,
    #[serde(flatten)]
    frame: Frame,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HashFrame {
    #[serde(default)]
    page: u32,
    page_size: Option<PixelSize>,
    #[serde(flatten)]
    frame: Frame,
}

fn group_frames(
    frames: BTreeMap<String, HashFrame>,
    default_size: Option<PixelSize>,
) -> Result<BTreeMap<u32, Page>, AtlasError> {
    let mut pages = BTreeMap::new();
    for (key, frame) in frames {
        let id = frame.page;
        let PixelSize { w, h } = frame
            .page_size
            .or(default_size)
            .ok_or_else(|| AtlasError::Invalid(format!("sprite `{key}` has no page size")))?;
        let page = pages.entry(id).or_insert_with(|| Page {
            width: w,
            height: h,
            image: None,
            frames: Vec::new(),
        });
        if [page.width, page.height] != [w, h] {
            return Err(AtlasError::Invalid(format!(
                "conflicting sizes for page {id}"
            )));
        }
        page.frames.push(NamedFrame {
            key,
            frame: frame.frame,
        });
    }
    Ok(pages)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Frame {
    frame: PixelRect,
    #[serde(default)]
    rotated: bool,
    #[serde(default)]
    trimmed: bool,
    nine_slice: Option<Insets>,
}

#[derive(Deserialize)]
struct PixelRect {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

#[derive(Clone, Copy, Deserialize)]
struct Insets {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

impl Frame {
    fn sprite(
        &self,
        key: &str,
        texture: TextureId,
        [width, height]: [u32; 2],
    ) -> Result<AtlasSprite, AtlasError> {
        let invalid = |what| AtlasError::Invalid(format!("sprite `{key}` {what}"));
        if self.rotated || self.trimmed {
            return Err(invalid("requires an unrotated, untrimmed frame"));
        }
        let PixelRect { x, y, w, h } = self.frame;
        let right = x.checked_add(w).filter(|&edge| w > 0 && edge <= width);
        let bottom = y.checked_add(h).filter(|&edge| h > 0 && edge <= height);
        let (Some(right), Some(bottom)) = (right, bottom) else {
            return Err(invalid("has a frame outside the atlas page"));
        };
        let nine_slice = if let Some(Insets {
            left,
            top,
            right,
            bottom,
        }) = self.nine_slice
        {
            if left.saturating_add(right) >= w || top.saturating_add(bottom) >= h {
                return Err(invalid("has no center within its nine-slice insets"));
            }
            Some(NineSliceInsets {
                left: left as f32,
                top: top as f32,
                right: right as f32,
                bottom: bottom as f32,
                inset_scale: 1.0,
            })
        } else {
            None
        };
        Ok(AtlasSprite {
            texture,
            uv: UvRect {
                u0: x as f32 / width as f32,
                v0: y as f32 / height as f32,
                u1: right as f32 / width as f32,
                v1: bottom as f32 / height as f32,
            },
            nine_slice,
        })
    }
}
