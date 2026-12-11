//! Evaluates OpenType COLR v0/v1 paint graphs in font units.

mod blend;
mod clip;
mod gradient;

use skrifa::{
    FontRef, GlyphId, MetadataProvider,
    color::{
        Brush, Color, ColorGlyphFormat, ColorPainter, CompositeMode, Transform as PaintTransform,
    },
    instance::{LocationRef, Size},
    metrics::BoundingBox,
    outline::{DrawSettings, OutlineGlyphCollection},
    raw::TableProvider,
};
use smallvec::SmallVec;
use zeno::{Bounds, Command, Mask, PathData, Point, Scratch, Transform, Vector};

use super::{
    MAX_RASTER_EXTENT, RasterContent, RasterImage, RasterPlacement,
    image::encode_premultiplied,
    outline::{OutlinePath, point_bounds},
};
use blend::{Pixel, composite};
use gradient::Paint;

const MAX_WORK: usize = 32 * 1024 * 1024;
const MAX_LAYER_BYTES: usize = 64 * 1024 * 1024;
const OUTLINE_WORK: usize = 32;
const STOP_WORK: usize = 16;

pub(super) fn render(
    font: &FontRef<'_>,
    glyph: GlyphId,
    size: f32,
    location: LocationRef<'_>,
    transform: Transform,
    image: &mut RasterImage,
) -> Option<()> {
    let scale = size / f32::from(font.head().ok()?.units_per_em());
    let transform = compose(transform, Transform::scale(scale, scale));
    let glyphs = font.color_glyphs();
    let palettes = font.color_palettes();
    let palette = palettes.get(0);
    let palette = palette.as_ref().map_or(&[][..], |palette| palette.colors());
    [ColorGlyphFormat::ColrV1, ColorGlyphFormat::ColrV0]
        .into_iter()
        .filter_map(|format| glyphs.get_with_format(glyph, format))
        .find_map(|color| {
            let mut painter = Painter {
                outlines: font.outline_glyphs(),
                location,
                path: OutlinePath::default(),
                transforms: SmallVec::from_slice(&[transform]),
                bounds: BoundsPass::default(),
                canvas: None,
                palette,
                work: WorkBudget(Some(MAX_WORK)),
            };
            let bounds = if let Some(bounds) = color.bounding_box(location, Size::unscaled()) {
                point_bounds(corners(bounds).map(|point| transform.transform_point(point)))?
            } else {
                color.paint(location, &mut painter).ok()?;
                if painter.work.failed() || !painter.bounds.clips.is_empty() {
                    return None;
                }
                painter.bounds.ink?
            };
            let placement = pixel_bounds(bounds)?;
            let to_pixels = Transform::new(
                1.0,
                0.0,
                0.0,
                -1.0,
                -(placement.left as f32),
                placement.top as f32,
            );
            painter.transforms[0] = compose(to_pixels, transform);
            painter.canvas = Some(Canvas::new(placement, &mut painter.work)?);
            color.paint(location, &mut painter).ok()?;
            let canvas = painter.canvas?;
            if canvas.layers.len() != 1 || !canvas.clips.is_empty() {
                return None;
            }
            let layer = canvas.layers.into_iter().next()?;
            painter.work.charge(layer.pixels.len())?;
            image.clear();
            image.placement = placement;
            image.content = RasterContent::Color;
            image
                .data
                .extend(layer.pixels.into_iter().flat_map(encode_premultiplied));
            Some(())
        })
}

// Apply the local transform first. Compose using Zeno's point/vector convention
// so the off-diagonal coefficients follow the same convention as the mask.
fn compose(parent: Transform, local: Transform) -> Transform {
    let x = parent.transform_vector(Vector::new(local.xx, local.xy));
    let y = parent.transform_vector(Vector::new(local.yx, local.yy));
    let origin = parent.transform_point(Point::new(local.x, local.y));
    Transform::new(x.x, x.y, y.x, y.y, origin.x, origin.y)
}

fn pixel_bounds(bounds: Bounds) -> Option<RasterPlacement> {
    let min = bounds.min.floor();
    let max = bounds.max.ceil();
    let width = (max.x - min.x) as u32;
    let height = (max.y - min.y) as u32;
    ([width, height]
        .into_iter()
        .all(|v| (1..=MAX_RASTER_EXTENT).contains(&v)))
    .then_some(RasterPlacement {
        left: min.x as i32,
        top: max.y as i32,
        width,
        height,
    })
}

fn corners(bounds: BoundingBox) -> [Point; 4] {
    [
        Point::new(bounds.x_min, bounds.y_min),
        Point::new(bounds.x_max, bounds.y_min),
        Point::new(bounds.x_max, bounds.y_max),
        Point::new(bounds.x_min, bounds.y_max),
    ]
}

struct Painter<'a> {
    outlines: OutlineGlyphCollection<'a>,
    location: LocationRef<'a>,
    path: OutlinePath,
    transforms: SmallVec<[Transform; 8]>,
    bounds: BoundsPass,
    canvas: Option<Canvas>,
    palette: &'a [Color],
    work: WorkBudget,
}

#[derive(Default)]
struct BoundsPass {
    clips: SmallVec<[Option<Bounds>; 8]>,
    ink: Option<Bounds>,
}

impl BoundsPass {
    fn push_clip(&mut self, bounds: Option<Bounds>) {
        let effective = match self.clips.last() {
            None => bounds,
            Some(parent) => parent.zip(bounds).and_then(|(parent, child)| {
                let min = Point::new(parent.min.x.max(child.min.x), parent.min.y.max(child.min.y));
                let max = Point::new(parent.max.x.min(child.max.x), parent.max.y.min(child.max.y));
                (min.x < max.x && min.y < max.y).then(|| Bounds::new(min, max))
            }),
        };
        self.clips.push(effective);
    }

    fn fill(&mut self) {
        if let Some(bounds) = self.clips.last().copied().flatten() {
            self.ink = Some(self.ink.map_or(bounds, |previous| {
                Bounds::from_points([previous.min, previous.max, bounds.min, bounds.max])
            }));
        }
    }
}

struct WorkBudget(Option<usize>);

impl WorkBudget {
    fn failed(&self) -> bool {
        self.0.is_none()
    }

    fn charge(&mut self, work: usize) -> Option<()> {
        self.0 = self.0.and_then(|left| left.checked_sub(work));
        self.0.map(|_| ())
    }
}

impl Painter<'_> {
    fn transform(&self) -> Transform {
        self.transforms
            .last()
            .copied()
            .unwrap_or(Transform::IDENTITY)
    }
}

impl ColorPainter for Painter<'_> {
    fn push_transform(&mut self, transform: PaintTransform) {
        if self.work.failed() {
            return;
        }
        self.transforms.push(compose(
            self.transform(),
            Transform::new(
                transform.xx,
                transform.yx,
                transform.xy,
                transform.yy,
                transform.dx,
                transform.dy,
            ),
        ));
    }

    fn pop_transform(&mut self) {
        if !self.work.failed() {
            self.transforms.pop();
        }
    }

    fn push_clip_glyph(&mut self, glyph_id: GlyphId) {
        let pixels = if let Some(canvas) = &self.canvas {
            let Some(len) = canvas.charge(&mut self.work, 1) else {
                return;
            };
            len
        } else {
            0
        };
        let Some(left) = self.work.0 else { return };
        let transform = self.transform();
        let bounds = if let Some(outline) = self.outlines.get(glyph_id) {
            let Some(drawn) = self.path.draw_bounded(
                &outline,
                DrawSettings::unhinted(Size::unscaled(), self.location),
                left / OUTLINE_WORK,
            ) else {
                self.work.0 = None;
                return;
            };
            if self.work.charge(self.path.work() * OUTLINE_WORK).is_none() {
                return;
            }
            drawn.then(|| self.path.bounds(transform)).flatten()
        } else {
            None
        };
        if let Some(canvas) = &mut self.canvas {
            if bounds.is_some() {
                clip::orient_disjoint_contours(&mut self.path);
            }
            canvas.push_clip(self.path.data(), transform, bounds.is_some(), pixels);
        } else {
            self.bounds.push_clip(bounds);
        }
    }

    fn push_clip_box(&mut self, clip_box: BoundingBox) {
        if self.work.charge(9 * OUTLINE_WORK).is_none() {
            return;
        }
        let transform = self.transform();
        let points = corners(clip_box);
        let bounds = point_bounds(points.map(|point| transform.transform_point(point)));
        if let Some(canvas) = &mut self.canvas {
            let Some(len) = canvas.charge(&mut self.work, 1) else {
                return;
            };
            let [a, b, c, d] = points;
            let path = [
                Command::MoveTo(a),
                Command::LineTo(b),
                Command::LineTo(c),
                Command::LineTo(d),
                Command::Close,
            ];
            canvas.push_clip(path.as_slice(), transform, bounds.is_some(), len);
        } else {
            self.bounds.push_clip(bounds);
        }
    }

    fn pop_clip(&mut self) {
        if self.work.failed() {
            return;
        }
        if let Some(canvas) = &mut self.canvas {
            canvas.clips.pop();
        } else {
            self.bounds.clips.pop();
        }
    }

    fn fill(&mut self, brush: Brush<'_>) {
        let stops = match brush {
            Brush::Solid { .. } => 1,
            Brush::LinearGradient { color_stops, .. }
            | Brush::RadialGradient { color_stops, .. }
            | Brush::SweepGradient { color_stops, .. } => color_stops.len().max(1),
        };
        if self.work.charge(stops.saturating_mul(STOP_WORK)).is_none() {
            return;
        }
        let transform = self.transform();
        if let Some(canvas) = &mut self.canvas {
            if canvas.charge(&mut self.work, 0).is_some() {
                canvas.fill(Paint::new(brush, self.palette), transform);
            }
        } else {
            self.bounds.fill();
        }
    }

    fn push_layer(&mut self, mode: CompositeMode) {
        if let Some(canvas) = &mut self.canvas {
            canvas.push_layer(mode, &mut self.work);
        }
    }

    fn pop_layer(&mut self) {
        if let Some(canvas) = &mut self.canvas {
            canvas.pop_layer(&mut self.work);
        }
    }
}

struct Layer {
    pixels: Vec<Pixel>,
    mode: CompositeMode,
    // The parent's clip is applied when compositing the layer back into it.
    clip_floor: usize,
}

impl Layer {
    fn new(len: usize, mode: CompositeMode, clip_floor: usize) -> Self {
        Self {
            pixels: vec![[0.0; 4]; len],
            mode,
            clip_floor,
        }
    }

    fn clip<'a>(&self, clips: &'a [Vec<u8>]) -> Option<&'a [u8]> {
        clips.get(self.clip_floor..)?.last().map(Vec::as_slice)
    }
}

struct Canvas {
    size: [u32; 2],
    clips: Vec<Vec<u8>>,
    layers: Vec<Layer>,
    scratch: Scratch,
}

impl Canvas {
    fn new(placement: RasterPlacement, work: &mut WorkBudget) -> Option<Self> {
        let pixels = placement.width as usize * placement.height as usize;
        work.charge(pixels)?;
        Some(Self {
            size: [placement.width, placement.height],
            clips: Vec::new(),
            layers: vec![Layer::new(pixels, CompositeMode::SrcOver, 0)],
            scratch: Scratch::new(),
        })
    }

    fn charge(&self, work: &mut WorkBudget, extra_bytes_per_pixel: usize) -> Option<usize> {
        let len = self.size[0] as usize * self.size[1] as usize;
        let bytes_per_pixel =
            self.layers.len() * size_of::<Pixel>() + self.clips.len() + extra_bytes_per_pixel;
        if !storage_fits(len, bytes_per_pixel) {
            work.0 = None;
        }
        work.charge(len).map(|()| len)
    }

    fn push_clip(&mut self, path: impl PathData, transform: Transform, valid: bool, len: usize) {
        let mut coverage = vec![0; len];
        if valid {
            Mask::with_scratch(path, &mut self.scratch)
                .transform(Some(transform))
                .size(self.size[0], self.size[1])
                .render_into(&mut coverage, None);
        }
        if let Some(parent) = self.layers.last().and_then(|layer| layer.clip(&self.clips)) {
            for (coverage, &parent) in coverage.iter_mut().zip(parent) {
                *coverage = ((u16::from(*coverage) * u16::from(parent) + 127) / 255) as u8;
            }
        }
        self.clips.push(coverage);
    }

    fn fill(&mut self, paint: Paint, transform: Transform) {
        let Some(layer) = self.layers.last_mut() else {
            return;
        };
        let Some(sample) = paint.sampler(transform) else {
            return;
        };
        let clip = layer.clip(&self.clips);
        let width = self.size[0] as usize;
        for (i, dest) in layer.pixels.iter_mut().enumerate() {
            let coverage = clip.map_or(255, |mask| mask[i]);
            if coverage == 0 {
                continue;
            }
            let ink = sample(Point::new(
                (i % width) as f32 + 0.5,
                (i / width) as f32 + 0.5,
            ));
            let source = ink.map(|channel| channel * (f32::from(coverage) / 255.0));
            *dest = blend::over(source, *dest);
        }
    }

    fn push_layer(&mut self, mode: CompositeMode, work: &mut WorkBudget) {
        if let Some(len) = self.charge(work, size_of::<Pixel>()) {
            self.layers.push(Layer::new(len, mode, self.clips.len()));
        }
    }

    fn pop_layer(&mut self, work: &mut WorkBudget) {
        if self.layers.len() < 2 || self.charge(work, 0).is_none() {
            return;
        }
        let Some(source) = self.layers.pop() else {
            return;
        };
        let Some(dest) = self.layers.last_mut() else {
            return;
        };
        let clip = dest.clip(&self.clips);
        for (i, (dest, source_pixel)) in dest.pixels.iter_mut().zip(source.pixels).enumerate() {
            let coverage = clip.map_or(255, |mask| mask[i]);
            if coverage != 0 {
                let result = composite(source.mode, source_pixel, *dest);
                let t = f32::from(coverage) / 255.0;
                *dest = std::array::from_fn(|c| dest[c] + (result[c] - dest[c]) * t);
            }
        }
    }
}

fn storage_fits(pixels: usize, bytes_per_pixel: usize) -> bool {
    pixels
        .checked_mul(bytes_per_pixel)
        .is_some_and(|bytes| bytes <= MAX_LAYER_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_layers_and_clips_share_a_bounded_work_budget() {
        let mut work = WorkBudget(Some(MAX_WORK));
        let mut canvas = Canvas::new(
            RasterPlacement {
                width: 1024,
                height: 1024,
                ..Default::default()
            },
            &mut work,
        )
        .unwrap();
        for _ in 0..3 {
            canvas.push_layer(CompositeMode::SrcOver, &mut work);
        }
        assert_eq!(canvas.layers.len(), 4);
        assert!(!work.failed());
        canvas.push_layer(CompositeMode::SrcOver, &mut work);
        assert!(work.failed());
        assert_eq!(canvas.layers.len(), 4);
        assert_eq!(canvas.charge(&mut work, 0), None);

        assert!(storage_fits(1024 * 1024, 16));
        assert!(storage_fits(1024 * 1024, 64));
        assert!(!storage_fits(1024 * 1024, 65));
        assert!(!storage_fits(1024 * 1024 + 1, 64));
    }

    fn test_painter() -> Painter<'static> {
        let font = FontRef::new(include_bytes!(
            "../../../fret-wgpu/tests/fixtures/atlas_cjk.otf"
        ))
        .unwrap();
        Painter {
            outlines: font.outline_glyphs(),
            location: LocationRef::default(),
            path: OutlinePath::default(),
            transforms: SmallVec::from_slice(&[Transform::IDENTITY]),
            bounds: BoundsPass::default(),
            canvas: None,
            palette: &[],
            work: WorkBudget(Some(MAX_WORK)),
        }
    }

    const INK: Brush<'static> = Brush::Solid {
        palette_index: 0,
        alpha: 1.0,
    };

    #[test]
    fn bounds_without_root_clip_box_take_intersections_of_painted_clips() {
        let mut painter = test_painter();
        let clip = |x_min, y_min, x_max, y_max| BoundingBox {
            x_min,
            y_min,
            x_max,
            y_max,
        };
        painter.push_clip_box(clip(0.0, 0.0, 5.0, 5.0));
        painter.push_clip_box(clip(2.0, -4000.0, 4000.0, 4000.0));
        painter.fill(INK);
        painter.pop_clip();
        painter.push_clip_box(clip(100.0, 100.0, 4000.0, 4000.0));
        painter.fill(INK);
        painter.pop_clip();
        painter.pop_clip();
        painter.push_clip_box(clip(-4000.0, -4000.0, 4000.0, 4000.0));
        painter.pop_clip();
        assert_eq!(
            pixel_bounds(painter.bounds.ink.unwrap()),
            Some(RasterPlacement {
                left: 2,
                top: 5,
                width: 3,
                height: 5,
            })
        );
    }

    #[test]
    fn prepass_and_paint_share_outline_stop_and_pixel_budget() {
        use skrifa::color::{ColorStop, Extend};
        use skrifa::raw::types::Point as FontPoint;

        let mut painter = test_painter();
        let glyph = GlyphId::new(1);
        painter.push_clip_glyph(glyph);
        let outline_work = painter.path.work() * OUTLINE_WORK;
        assert!(outline_work > 0);
        let brush = Brush::LinearGradient {
            p0: FontPoint::new(0.0, 0.0),
            p1: FontPoint::new(2.0, 0.0),
            color_stops: &[ColorStop {
                offset: 0.0,
                palette_index: 0,
                alpha: 1.0,
            }; 9],
            extend: Extend::Pad,
        };
        painter.work = WorkBudget(Some(2 * outline_work + 2 * 9 * STOP_WORK + 2 * 4));
        painter.pop_clip();
        painter.push_clip_glyph(glyph);
        painter.fill(brush.clone());
        painter.pop_clip();
        let placement = RasterPlacement {
            width: 2,
            height: 2,
            ..Default::default()
        };
        painter.canvas = Some(Canvas::new(placement, &mut painter.work).unwrap());
        painter.push_clip_glyph(glyph);
        assert_eq!(painter.work.0, Some(9 * STOP_WORK));
        painter.fill(brush);
        assert!(painter.work.failed());
        let canvas = painter.canvas.as_ref().unwrap();
        assert_eq!(canvas.clips.len(), 1);
        assert!(
            canvas.layers[0]
                .pixels
                .iter()
                .all(|&pixel| pixel == [0.0; 4])
        );
        painter.push_clip_glyph(glyph);
        painter.push_layer(CompositeMode::SrcOver);
        assert_eq!(painter.path.work() * OUTLINE_WORK, outline_work);
        assert_eq!(painter.canvas.as_ref().unwrap().layers.len(), 1);

        let mut painter = test_painter();
        painter.work = WorkBudget(Some(outline_work - 1));
        painter.push_clip_glyph(glyph);
        assert!(painter.work.failed());
        assert!(painter.path.work() * OUTLINE_WORK < outline_work);
        assert!(painter.bounds.clips.is_empty());
    }

    #[test]
    fn gradient_interpolates_premultiplied_stops() {
        use skrifa::{
            color::{ColorStop, Extend},
            raw::types::Point as FontPoint,
        };

        let brush = Brush::LinearGradient {
            p0: FontPoint::new(0.0, 0.0),
            p1: FontPoint::new(2.0, 0.0),
            color_stops: &[
                ColorStop {
                    offset: 0.0,
                    alpha: 1.0,
                    palette_index: 0,
                },
                ColorStop {
                    offset: 1.0,
                    alpha: 0.0,
                    palette_index: 1,
                },
            ],
            extend: Extend::Pad,
        };
        let palette = [
            Color {
                red: 255,
                green: 0,
                blue: 0,
                alpha: 255,
            },
            Color {
                red: 0,
                green: 0,
                blue: 255,
                alpha: 255,
            },
        ];
        let paint = Paint::new(brush, &palette);
        let sample = paint.sampler(Transform::IDENTITY).unwrap();
        assert_eq!(sample(Point::new(1.0, 0.0)), [0.5, 0.0, 0.0, 0.5]);
        assert_eq!(
            encode_premultiplied(sample(Point::new(1.0, 0.0))),
            [188, 0, 0, 128]
        );
    }
}
