//! Screen-space snapping, transform bounds, and glyph raster coordinates.

use fret_render::{Affine2d, Homography2d, PixelSnap, Rect};

use crate::atlas::{GlyphDistance, GlyphRaster};

use super::{Bounds, IDENTITY, Matrix};

/// Computes a top-left orthographic matrix for `ScreenOverlay` and `Offscreen` surfaces.
pub fn ortho_projection(width: f32, height: f32) -> Matrix {
    // A cropped layer can span one physical pixel and a fraction of a logical pixel.
    let extent = |value: f32| {
        if value > 0.0 {
            value.max(f32::MIN_POSITIVE)
        } else {
            1.0
        }
    };
    let [w, h] = [width, height].map(extent);
    [
        [2.0 / w, 0.0, 0.0, 0.0],
        [0.0, -2.0 / h, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 1.0],
    ]
}

pub(super) fn screen_plane(mut projection: Matrix) -> Matrix {
    projection[2][2] = 0.0;
    projection
}

pub(super) fn planar_affine(matrix: Matrix) -> Option<Affine2d> {
    let [x, y, _, offset] = matrix;
    affine_xy(matrix)
        .then(|| Affine2d::from_cols([x[0], x[1]], [y[0], y[1]], [offset[0], offset[1]]))
}

pub(super) fn screen_snap(scale: f32, matrix: Matrix, origin: [f32; 2]) -> Option<PixelSnap> {
    PixelSnap::with_origin(scale, planar_affine(matrix)?, origin)
}

fn translation_xy(matrix: Matrix) -> Option<[f32; 2]> {
    let [x, y, z, translation] = matrix;
    (x == IDENTITY[0]
        && y == IDENTITY[1]
        && z == IDENTITY[2]
        && translation[3] == 1.0
        && translation.into_iter().all(f32::is_finite))
    .then_some([translation[0], translation[1]])
}

pub(super) fn affine_xy(transform: Matrix) -> bool {
    transform[0][3] == 0.0 && transform[1][3] == 0.0 && transform[3][3] == 1.0
}

pub(super) fn transformed_bounds(bounds: Bounds, transform: Matrix) -> Option<Bounds> {
    if bounds.is_empty() {
        return Some(bounds);
    }
    if !affine_xy(transform) {
        let [left, top] = bounds.min;
        let [right, bottom] = bounds.max;
        return projected_bounds(
            [[left, top], [left, bottom], [right, top], [right, bottom]],
            transform,
        );
    }
    let [x, y] = bounds.min;
    let [right, bottom] = bounds.max;
    let origin = |axis| transform[3][axis] + transform[0][axis] * x + transform[1][axis] * y;
    let span_x = |axis| transform[0][axis] * (right - x);
    let span_y = |axis| transform[1][axis] * (bottom - y);
    Some(Bounds {
        min: std::array::from_fn(|axis| {
            origin(axis) + span_x(axis).min(0.0) + span_y(axis).min(0.0)
        }),
        max: std::array::from_fn(|axis| {
            origin(axis) + span_x(axis).max(0.0) + span_y(axis).max(0.0)
        }),
    })
}

pub(super) fn projected_bounds(
    points: impl IntoIterator<Item = [f32; 2]>,
    transform: Matrix,
) -> Option<Bounds> {
    let homography = Homography2d::from_mat4_z0(transform);
    let mut min = [f32::INFINITY; 2];
    let mut max = [f32::NEG_INFINITY; 2];
    for point in points {
        for (axis, edge) in homography.point(point)?.into_iter().enumerate() {
            min[axis] = min[axis].min(edge);
            max[axis] = max[axis].max(edge);
        }
    }
    Some(Bounds { min, max })
}

/// Uses `fallback` when a visible projection overflows the finite bounds representation.
pub(super) fn visible_projected_bounds(
    local: Bounds,
    transform: Matrix,
    fallback: Bounds,
) -> Option<Bounds> {
    let homography = Homography2d::from_mat4_z0(transform);
    if let Some(bounds) = homography.bounds(local.as_rect()) {
        return Some(Bounds::from_rect(bounds));
    }
    if !homography.0.iter().flatten().all(|value| value.is_finite()) {
        return None;
    }
    let [x, y, offset] = homography.0.map(|column| f64::from(column[2]));
    let far_edge = |axis: usize, coefficient| {
        f64::from(if coefficient >= 0.0 {
            local.max[axis]
        } else {
            local.min[axis]
        })
    };
    let max_w = x * far_edge(0, x) + y * far_edge(1, y) + offset;
    (max_w > f64::from(1e-4_f32)).then_some(fallback)
}

pub(super) fn glyph_raster(scale: f32, transform: Matrix, world_space: bool) -> GlyphRaster {
    let mut raster = GlyphRaster {
        scale,
        zoom: 1.0,
        offset: [0.0; 2],
        snap: false,
    };
    if affine_xy(transform) {
        let [x, y, ..] = transform;
        let zoom = x[0].hypot(x[1]).max(y[0].hypot(y[1]));
        raster.zoom = GlyphRaster::zoom_bucket(zoom);
    }
    if let Some(offset) = translation_xy(transform).filter(|_| !world_space && raster.zoom == 1.0) {
        raster.offset = offset.map(|v| v * scale);
        raster.snap = true;
    }
    raster
}

pub(super) fn glyph_distance(transform: Matrix, world_space: bool) -> GlyphDistance {
    if world_space {
        return GlyphDistance::World;
    }
    let [x_axis, y_axis, ..] = transform;
    if affine_xy(transform)
        && x_axis[0] > 0.0
        && x_axis[0] == y_axis[1]
        && x_axis[1] == 0.0
        && y_axis[0] == 0.0
    {
        GlyphDistance::Upright
    } else {
        GlyphDistance::Transformed
    }
}

pub(super) fn icon_raster_bounds(
    fitted: Rect,
    snap: Option<PixelSnap>,
    raster: GlyphRaster,
) -> (Rect, Rect, [f32; 2]) {
    let Some(snap) = snap else {
        return (fitted, fitted, [raster.scale * raster.zoom; 2]);
    };
    let placement = snap.rect(fitted);
    let density = snap.density();
    if density == [raster.scale; 2] {
        (placement, placement, density)
    } else {
        (
            fitted,
            placement,
            density.map(|axis| raster.scale * GlyphRaster::zoom_bucket(axis / raster.scale)),
        )
    }
}

#[cfg(test)]
#[test]
fn icon_zoom_buckets_do_not_change_final_screen_snapping_or_resting_dpr() {
    use std::collections::BTreeSet;

    use fret_render::{Icon, IconPath, IconStyle, raster::IconRasterSize};

    let icon = Icon::new([IconPath::new("M2 2H22V22H2Z", IconStyle::Fill)]);
    let fitted = Rect::new(3.2, 8.4, 128.0, 128.0);
    for dpr in [1.0, 1.25, 1.5, 2.0] {
        let mut sizes = BTreeSet::new();
        for frame in 0..=120 {
            let zoom = 1.0 + frame as f32 / 120.0;
            let mut transform = IDENTITY;
            transform[0][0] = zoom;
            transform[1][1] = zoom;
            let snap = screen_snap(dpr, transform, [0.0; 2]).unwrap();
            let (raster, placement, density) =
                icon_raster_bounds(fitted, Some(snap), glyph_raster(dpr, transform, false));
            assert_eq!(placement, snap.rect(fitted));
            let size = IconRasterSize::new(&icon, raster, density, 2048)
                .unwrap()
                .pixels();
            sizes.insert(size);
            if frame == 0 {
                assert_eq!(density, [dpr; 2]);
                assert_eq!(raster, placement);
                assert_eq!(size, [(128.0 * dpr) as u32; 2]);
            }
        }
        assert_eq!(sizes.len(), 5, "DPR {dpr}: {sizes:?}");
    }
}

pub(super) fn material_scissor(
    clip: Bounds,
    scale: f32,
    [pixel_width, pixel_height]: [u32; 2],
) -> Option<[u32; 4]> {
    if clip.is_empty() {
        return None;
    }
    let [left, top, right, bottom] = clip.as_array();
    // Match the shader's half-open bounds at physical pixel centers. This also avoids
    // opening a neighboring column when a snapped edge round-trips through logical units.
    let edge = |value| (f64::from(value) * f64::from(scale) - 0.5).ceil() as u32;
    let x = edge(left).min(pixel_width);
    let y = edge(top).min(pixel_height);
    let right = edge(right).min(pixel_width);
    let bottom = edge(bottom).min(pixel_height);
    (x < right && y < bottom).then(|| [x, y, right - x, bottom - y])
}

pub(super) fn mul(a: Matrix, b: Matrix) -> Matrix {
    b.map(|column| {
        std::array::from_fn(|row| {
            a[0][row] * column[0]
                + a[1][row] * column[1]
                + a[2][row] * column[2]
                + a[3][row] * column[3]
        })
    })
}

#[cfg(test)]
#[test]
fn w2a_screen_plane_suppresses_depth_only() {
    let mut projection = ortho_projection(100.0, 50.0);
    projection[2] = [0.1, 0.2, 3.0, -0.01];
    assert_eq!(screen_plane(projection)[2], [0.1, 0.2, 0.0, -0.01]);
    let mut local = IDENTITY;
    local[3][2] = 20.0;
    assert_eq!(
        mul(screen_plane(ortho_projection(100.0, 50.0)), local)[3][2],
        0.0
    );
    assert_eq!(mul(ortho_projection(100.0, 50.0), local)[3][2], 20.0);
}

#[cfg(test)]
#[test]
fn glyph_scale_animation_preserves_resting_gpu_raster_size_and_snapping() {
    use fret_render::{GlyphKey, PositionedGlyph, Rect};

    for (dpr, subpixel_x) in [(1.0, 1), (1.25, 1), (1.5, 2), (2.0, 2)] {
        let glyph = PositionedGlyph {
            key: GlyphKey {
                size_px_q4: (23.25 * dpr * 16.0) as u16,
                ..GlyphKey::default()
            },
            x: 12.25,
            y: 32.25,
        };
        let placement = glyph_raster(dpr, IDENTITY, false)
            .placement(glyph, 0.0)
            .unwrap();
        assert_eq!(placement.variant.glyph, glyph.key, "DPR {dpr}");
        assert_eq!(placement.variant.subpixel_x, subpixel_x, "DPR {dpr}");
        assert!(!placement.variant.hint_mode, "display size at DPR {dpr}");
        let bounds = placement.bounds(Rect::new(0.0, 0.0, 1.0, 1.0));
        assert_eq!(bounds.y, (glyph.y * dpr).round() / dpr, "DPR {dpr}");
    }
}

#[cfg(test)]
#[test]
fn only_one_to_one_screen_text_gets_exact_texels() {
    use fret_render::{GlyphKey, PositionedGlyph, glyph::GlyphMaskKind};

    let glyph = PositionedGlyph {
        key: GlyphKey {
            size_px_q4: 14 * 16,
            ..GlyphKey::default()
        },
        x: 5.25,
        y: 16.7,
    };
    let translation = glam::Mat4::from_translation(glam::vec3(0.25, 0.5, 0.0)).to_cols_array_2d();
    let zoom = glam::Mat4::from_scale(glam::vec3(2.0, 2.0, 1.0)).to_cols_array_2d();
    let rotation = glam::Mat4::from_rotation_z(0.125).to_cols_array_2d();
    let mut skew = translation;
    skew[1][0] = 0.125;
    let bounds = Rect::new(-1.0, -10.0, 8.0, 11.0);

    for (name, transform, world, exact) in [
        ("screen", translation, false, true),
        ("world", translation, true, false),
        ("zoom", zoom, false, false),
        ("rotation", rotation, false, false),
        ("skew", skew, false, false),
    ] {
        let placement = glyph_raster(1.25, transform, world)
            .placement(glyph, 0.0)
            .unwrap();
        let meta = |kind, extent| placement.mask_meta(kind, bounds, extent);
        assert_eq!(
            meta(GlyphMaskKind::MonochromeText, [8, 11]).exact_texel(),
            exact,
            "{name}"
        );
        assert!(
            !meta(GlyphMaskKind::MonochromeText, [4, 5]).exact_texel(),
            "reduced atlas tile: {name}"
        );
        assert!(
            !meta(GlyphMaskKind::ColorBitmap, [8, 11]).exact_texel(),
            "color emoji: {name}"
        );
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn glyph_scale_animation_reuses_one_distance_field_per_glyph() {
    use fret_render::{FontScope, FontSource, GlyphKey, PositionedGlyph};

    use super::{TextureSamplerDesc, texture_layout};
    use crate::atlas::{GlyphAtlas, GlyphAtlasBudget};

    const FRAMES: u32 = 60;
    const DPR: f32 = 1.25;
    let font = ttf_noto_sans::REGULAR;
    use skrifa::MetadataProvider;
    let charmap = skrifa::FontRef::from_index(font, 0).unwrap().charmap();
    let glyphs =
        [('A', 8.0), ('B', 40.0), ('C', 72.0), ('D', 104.0)].map(|(ch, x)| PositionedGlyph {
            key: GlyphKey {
                font_id: 0,
                glyph_id: charmap.map(ch).unwrap_or_default().to_u32() as u16,
                size_px_q4: 48 * 16,
            },
            x,
            y: 40.0,
        });
    let source = FontSource {
        data: font,
        index: 0,
        normalized_coords: &[],
        embolden: false,
        skew_degrees: None,
    };
    let (_, device, queue) = super::noop_device();
    let layout = texture_layout(&device);
    let sampler = TextureSamplerDesc::LINEAR.create(&device);
    let sdf_layout =
        super::resources::sampled_texture_layout(&device, wgpu::TextureViewDimension::D2Array);
    let mut atlas = GlyphAtlas::new(&layout, &sdf_layout, &sampler);
    atlas.set_budget(GlyphAtlasBudget {
        max_pages: 2,
        max_bytes: 2 * 1024 * 1024,
    });
    let revision = atlas.revision();
    let scope = FontScope::new(1, 0);
    let mut pins = Vec::new();
    let mut ink = crate::atlas::ClippedInk::default();
    let mut prepare_frame = |atlas: &mut GlyphAtlas, frame, source| {
        let zoom = 1.0 + 0.5 * frame as f32 / (FRAMES - 1) as f32;
        let mut transform = IDENTITY;
        transform[0][0] = zoom;
        transform[1][1] = zoom;
        let raster = glyph_raster(DPR, transform, false);
        atlas.begin_frame();
        pins.clear();
        for glyph in glyphs {
            let tile = atlas
                .tile(
                    &device,
                    (scope, glyph, 0.0),
                    (
                        raster,
                        glyph_distance(transform, false),
                        fret_render::SnapMode::Pixel,
                    ),
                    &|_| source,
                    (&mut pins, &mut ink),
                    |_| true,
                )
                .unwrap_or_else(|err| panic!("animation frame {frame}: {err}"));
            assert!(tile.is_some(), "missing glyph in frame {frame}");
        }
        assert_eq!(atlas.revision(), revision, "frame {frame}");
        atlas.flush(&queue).unwrap()
    };
    assert_ne!(prepare_frame(&mut atlas, 0, Some(source)), 0);
    assert_eq!(atlas.page_count(), 1);
    let mut rasterizations = atlas.rasterizations;
    let mut upload_frames = 1;
    for frame in 1..FRAMES {
        upload_frames += u32::from(prepare_frame(&mut atlas, frame, Some(source)) != 0);
        rasterizations += atlas.rasterizations;
    }
    assert_eq!(atlas.page_count(), 2);
    assert_eq!(rasterizations, 2 * glyphs.len() as u32);
    assert_eq!(upload_frames, 2);

    for frame in [0, FRAMES / 2, FRAMES - 1] {
        assert_eq!(prepare_frame(&mut atlas, frame, None), 0, "frame {frame}");
        assert_eq!(atlas.rasterizations, 0, "frame {frame}");
    }
}
