use crate::Color;

/// Pixel encoding of a raster image.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RasterContent {
    /// One linear coverage byte per pixel.
    #[default]
    Mask,
    /// RGBA8 with linear-premultiplied RGB encoded as sRGB and linear alpha.
    Color,
}

/// Pixel rectangle relative to the baseline, with rows stored top to bottom.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RasterPlacement {
    /// Pixels to the right of the glyph pen.
    pub left: i32,
    /// Pixels above the baseline.
    pub top: i32,
    /// Number of columns.
    pub width: u32,
    /// Number of rows.
    pub height: u32,
}

impl RasterPlacement {
    pub(super) fn from_mask(placement: zeno::Placement) -> Self {
        let zeno::Placement {
            left,
            top,
            width,
            height,
        } = placement;
        Self {
            left,
            top,
            width,
            height,
        }
    }
}

/// Reusable, tightly packed glyph or icon pixels.
#[derive(Debug, Default)]
pub struct RasterImage {
    /// Encoding of the pixel data.
    pub content: RasterContent,
    /// Pixel dimensions and pen-relative origin.
    pub placement: RasterPlacement,
    /// Pixels in row-major order with no padding between rows.
    pub data: Vec<u8>,
}

impl RasterImage {
    /// Creates an empty buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets the image and retains the pixel allocation.
    pub fn clear(&mut self) {
        self.content = RasterContent::Mask;
        self.placement = RasterPlacement::default();
        self.data.clear();
    }
}

/// Reduces an oversized raster in place. Compute its layout bounds before resampling.
pub fn fit_image(image: &mut RasterImage, limit: u32) {
    let old = image.placement;
    let longest = old.width.max(old.height);
    if longest <= limit {
        return;
    }
    if old.width == 0 || old.height == 0 || limit == 0 {
        image.clear();
        return;
    }
    let bpp = if image.content == RasterContent::Mask {
        1
    } else {
        4
    };
    let Some(stride) = (old.width as usize).checked_mul(bpp) else {
        image.clear();
        return;
    };
    if stride.checked_mul(old.height as usize) != Some(image.data.len()) {
        image.clear();
        return;
    }
    let reduce = |size| ((u64::from(size) * u64::from(limit)) / u64::from(longest)).max(1) as usize;
    let [width, height] = [reduce(old.width), reduce(old.height)];
    for y in 0..height {
        let source_y = (y as u64 * u64::from(old.height) / height as u64) as usize;
        for x in 0..width {
            let source_x = (x as u64 * u64::from(old.width) / width as u64) as usize;
            let source = source_y * stride + source_x * bpp;
            let target = (y * width + x) * bpp;
            image.data.copy_within(source..source + bpp, target);
        }
    }
    image.data.truncate(width * height * bpp);
    image.placement.width = width as u32;
    image.placement.height = height as u32;
}

pub(super) fn encode_color(srgb: [f32; 4]) -> [u8; 4] {
    let [r, g, b, a] = srgb;
    if a <= 0.0 {
        return [0; 4];
    }
    let color = Color::from_srgb(r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0), a);
    let encode = |channel| (255.0 * encode_srgb(channel * a)).round() as u8;
    [
        encode(color.r),
        encode(color.g),
        encode(color.b),
        (a * 255.0).round() as u8,
    ]
}

pub(super) fn encode_premultiplied(srgb: [f32; 4]) -> [u8; 4] {
    let [r, g, b, a] = srgb;
    if a <= 0.0 {
        return [0; 4];
    }
    encode_color([r / a, g / a, b / a, a])
}

fn encode_srgb(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_color_strike_fits_a_page_with_its_channels_and_placement_intact() {
        let mut image = RasterImage {
            content: RasterContent::Color,
            placement: RasterPlacement {
                width: 12,
                height: 6,
                top: 9,
                left: -2,
            },
            data: Vec::new(),
        };
        for row in 0..6 {
            for column in 0..12 {
                image.data.extend([column, row, 43, 128]);
            }
        }
        fit_image(&mut image, 4);
        assert_eq!((image.placement.width, image.placement.height), (4, 2));
        assert_eq!((image.placement.left, image.placement.top), (-2, 9));
        assert_eq!(
            image.data.as_chunks::<4>().0,
            [
                [0, 0, 43, 128],
                [3, 0, 43, 128],
                [6, 0, 43, 128],
                [9, 0, 43, 128],
                [0, 3, 43, 128],
                [3, 3, 43, 128],
                [6, 3, 43, 128],
                [9, 3, 43, 128],
            ]
        );
    }

    #[test]
    fn straight_color_bitmaps_and_premultiplied_outlines_encode_to_the_same_texels() {
        let alpha = 128.0 / 255.0;
        let bitmap = [
            encode_color([1.0, 0.0, 0.0, alpha]),
            encode_color([0.0, 1.0, 0.0, 0.0]),
        ];
        let outline = [
            encode_premultiplied([alpha, 0.0, 0.0, alpha]),
            encode_premultiplied([0.0; 4]),
        ];
        assert_eq!(bitmap, [[188, 0, 0, 128], [0; 4]]);
        assert_eq!(bitmap, outline);
    }
}
