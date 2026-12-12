use font_test_data::{CBDT, COLRV0V1, EMBEDDED_BITMAPS, NOTO_HANDWRITING_SBIX};
use fret_render::{
    FontScope, FontSource, GlyphKey,
    raster::{
        GlyphRasterizer, GlyphVariant, MAX_MASK_EXTENT, RasterContent, RasterImage, RasterPlacement,
    },
};
use skrifa::{FontRef, GlyphId, MetadataProvider, color::ColorGlyphFormat};

fn rasterize(data: &[u8], glyph: GlyphId, size: u16) -> RasterImage {
    let source = FontSource {
        data,
        index: 0,
        normalized_coords: &[],
        embolden: false,
        skew_degrees: None,
    };
    let variant = GlyphVariant {
        glyph: GlyphKey {
            font_id: 0,
            glyph_id: glyph.to_u32() as u16,
            size_px_q4: size * 16,
        },
        stroke_q4: 0,
        subpixel_x: 0,
        hint_mode: false,
    };
    let mut image = RasterImage::new();
    GlyphRasterizer::default()
        .scale(FontScope::new(0, 0), source, variant, MAX_MASK_EXTENT)
        .unwrap()
        .render_into(&mut image)
        .unwrap();
    let channels = if image.content == RasterContent::Color {
        4
    } else {
        1
    };
    assert_eq!(
        image.data.len(),
        (image.placement.width * image.placement.height * channels) as usize
    );
    image
}

#[test]
fn colr_v0_and_v1_fit_their_palette_layers_without_clip_boxes() {
    let font = FontRef::new(COLRV0V1).unwrap();
    let v0 = font.charmap().map('\u{f0e00}').unwrap();
    let v1 = font.charmap().map('\u{f0e01}').unwrap();
    assert!(
        font.color_glyphs()
            .get_with_format(v0, ColorGlyphFormat::ColrV0)
            .is_some()
    );
    assert!(
        font.color_glyphs()
            .get_with_format(v1, ColorGlyphFormat::ColrV1)
            .is_some()
    );
    let layers = rasterize(COLRV0V1, v0, 128);
    let paints = rasterize(COLRV0V1, v1, 128);
    // Both have the same circles, and the v0 adds a zero where the v1 adds a one.
    let bounds = RasterPlacement {
        left: 19,
        top: 122,
        width: 90,
        height: 90,
    };
    assert_eq!(
        layers.placement,
        RasterPlacement {
            height: 91,
            ..bounds
        }
    );
    assert_eq!(paints.placement, bounds);
    for image in [layers, paints] {
        assert_eq!(image.content, RasterContent::Color);
        let pixels = image.data.as_chunks::<4>().0;
        assert!(pixels.contains(&[0, 0, 0, 0]));
        assert!(pixels.contains(&[255, 0, 0, 255]));
        assert!(pixels.contains(&[0, 0, 255, 255]));
    }
}

#[test]
fn colr_circles_and_sweep_cover_shared_contour_edges() {
    let font = FontRef::new(COLRV0V1).unwrap();
    for ch in ['\u{f0e00}', '\u{f0e01}', '\u{f0224}'] {
        let image = rasterize(COLRV0V1, font.charmap().map(ch).unwrap(), 96);
        assert_eq!(image.content, RasterContent::Color);
        let width = image.placement.width as usize;
        // The circle's four contours meet at y=600 font units. At 96px the
        // shared edge runs through the middle of a device row.
        let row = (image.placement.top as f32 - 600.0 * 0.096).floor() as usize;
        let pixels = image.data.as_chunks::<4>().0;
        let start = row * width + (20 - image.placement.left) as usize;
        let end = row * width + (76 - image.placement.left) as usize;
        assert!(
            pixels[start..end].iter().all(|pixel| pixel[3] == 255),
            "seam in {ch:?} at row {row}"
        );
    }
}

#[test]
fn colr_v1_nested_transforms_keep_the_glyph_clip_and_brush_in_their_spaces() {
    let font = FontRef::new(COLRV0V1).unwrap();
    let glyph = font.charmap().map('\u{f140d}').unwrap();
    let image = rasterize(COLRV0V1, glyph, 100);
    assert_eq!(image.content, RasterContent::Color);
    assert_eq!((image.placement.width, image.placement.height), (100, 100));
    let pixels = image.data.as_chunks::<4>().0;
    // The parent rotates the triangle 60° about (500, 510). Only the
    // brush gets the inner (120, 120) translation before that rotation.
    let [r, g, b, a] = pixels[54 * 100 + 59];
    assert_eq!([g, a], [0, 255]);
    assert!(
        (82..=86).contains(&r) && (169..=173).contains(&b),
        "{r}, {b}"
    );
    assert_eq!(pixels[75 * 100 + 82], [0; 4]);
}

#[test]
fn colr_v1_linear_gradient_uses_the_clip_box_and_font_coordinates() {
    let font = FontRef::new(COLRV0V1).unwrap();
    let glyph = font.charmap().map('\u{f0100}').unwrap();
    let image = rasterize(COLRV0V1, glyph, 100);
    assert_eq!(image.content, RasterContent::Color);
    assert_eq!(
        image.placement,
        RasterPlacement {
            left: 10,
            top: 95,
            width: 80,
            height: 70
        }
    );
    let row = &image.data.as_chunks::<4>().0[800..880];
    assert_eq!(row[0], [253, 0, 2, 255]);
    assert_eq!(row[39], [129, 0, 126, 255]);
    assert_eq!(row[79], [2, 0, 253, 255]);
}

#[test]
fn colr_v1_composite_clear_removes_the_backdrop_inside_the_group() {
    let font = FontRef::new(COLRV0V1).unwrap();
    let rasterize_char = |ch| rasterize(COLRV0V1, font.charmap().map(ch).unwrap(), 100);
    let clear = rasterize_char('\u{f0a00}');
    let over = rasterize_char('\u{f0a03}');
    assert_eq!(clear.content, RasterContent::Color);
    assert_eq!(over.content, RasterContent::Color);
    assert_eq!(clear.placement, over.placement);
    let pixels = |image: &RasterImage| {
        image
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[3] > 0)
            .count()
    };
    assert!(pixels(&clear) > 0);
    assert!(pixels(&over) > pixels(&clear));
    assert!(
        clear
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .zip(over.data.as_chunks::<4>().0)
            .any(|(clear, over)| clear[3] == 0 && over[3] == 255)
    );
}

#[test]
fn cbdt_png_uses_top_left_metrics_and_keeps_rgba() {
    let image = rasterize(CBDT, GlyphId::new(2), 64);
    assert_eq!(
        image.placement,
        RasterPlacement {
            left: 6,
            top: 52,
            width: 39,
            height: 52
        }
    );
    assert_eq!(image.content, RasterContent::Color);
    let pixels = image.data.as_chunks::<4>().0;
    assert!(
        pixels
            .iter()
            .any(|&[red, _, blue, alpha]| red > blue && alpha == 255)
    );
    assert!(pixels.contains(&[0; 4]));
}

#[test]
fn sbix_png_uses_bottom_left_metrics_and_preserves_descent() {
    let image = rasterize(NOTO_HANDWRITING_SBIX, GlyphId::new(7), 109);
    assert_eq!(image.content, RasterContent::Color);
    assert_eq!(
        [image.placement.left, image.placement.top],
        [4, image.placement.height as i32 - 27]
    );
    assert!(
        image
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[3] > 0)
    );
}

#[test]
fn ebdt_packed_strike_decodes_to_linear_coverage() {
    let image = rasterize(EMBEDDED_BITMAPS, GlyphId::new(1), 7);
    assert_eq!(image.content, RasterContent::Mask);
    assert_eq!(
        image.placement,
        RasterPlacement {
            left: 1,
            top: 6,
            width: 3,
            height: 8
        }
    );
    assert_eq!(&image.data[..6], [255, 255, 255, 0, 255, 255]);
}
