use fret_render::{
    BlendMode, ClipBox, ColorTransfer, DrawCmd, DrawList, TextureId,
    glyph::{GammaParams, GlyphCoverage},
};
use rustc_hash::FxHashMap;

use crate::blur::Blur;
use crate::geometry::{PixelRect, contains};
use crate::pixel::{
    Pixel, blend, dither_srgb, filter, lerp, premultiply, rgba8, saturate, scale, src_over, unit,
};
use crate::quad::{Quad, clip_coverage};
use crate::scene::{Draw, Layer, Op, Scene, blur_radius};
use crate::texture::Sprite;
use crate::{BackdropPolicy, CpuMaterialHook, CpuMaterialSample, CpuPixelFormat, CpuTexture};

pub(crate) struct Frame<'a> {
    pub list: &'a DrawList,
    pub scene: &'a Scene,
    pub textures: &'a FxHashMap<TextureId, CpuTexture>,
    pub material: Option<&'a dyn CpuMaterialHook>,
    pub backdrop: BackdropPolicy,
    pub clear: Pixel,
    pub glyph_presentation: (GammaParams, ColorTransfer),
    pub extent: PixelRect,
    pub scale: f32,
    pub halo: usize,
}

#[derive(Debug, Default)]
pub(crate) struct Scratch {
    canvases: Vec<Canvas>,
    blur: Blur,
}

#[derive(Debug, Default)]
struct Canvas {
    pixels: Vec<Pixel>,
    coverage: Vec<f32>,
    rect: PixelRect,
    seeded: bool,
}

impl Canvas {
    fn reset(&mut self, rect: PixelRect, clear: Pixel, seed: Option<&Canvas>) {
        self.rect = rect;
        self.seeded = seed.is_some();
        let area = rect.area();
        self.pixels.resize(area, clear);
        self.coverage.clear();
        if let Some(seed) = seed {
            for y in rect.y0..rect.y1 {
                let src = seed.rect.index(rect.x0, y);
                let dst = rect.index(rect.x0, y);
                self.pixels[dst..dst + rect.width()]
                    .copy_from_slice(&seed.pixels[src..src + rect.width()]);
            }
            self.coverage.resize(area, 0.0);
        } else {
            self.pixels.fill(clear);
        }
    }

    fn paint(&mut self, index: usize, source: Pixel) {
        if self.seeded {
            let coverage = &mut self.coverage[index];
            *coverage += source[3] * (1.0 - *coverage);
        }
        self.pixels[index] = src_over(source, self.pixels[index]);
    }
}

pub(crate) struct Band<'a> {
    pub pixels: &'a mut [u8],
    pub y0: usize,
    pub y1: usize,
    pub stride: usize,
    pub format: CpuPixelFormat,
}

impl Frame<'_> {
    pub fn render_band(
        &self,
        scratch: &mut Scratch,
        band: Band<'_>,
        damage: &[PixelRect],
    ) -> usize {
        let clip = PixelRect {
            y0: band.y0,
            y1: band.y1,
            ..self.extent
        };
        let mut count = 0;
        for (i, &region) in damage.iter().enumerate() {
            let dirty = region.intersection(clip);
            if dirty.is_empty() {
                continue;
            }
            let replay = dirty.expand(self.halo, self.extent);
            self.replay(scratch, replay);
            let canvas = &scratch.canvases[0];
            for y in dirty.y0..dirty.y1 {
                let start = (y - band.y0) * band.stride;
                let row = &mut band.pixels[start + dirty.x0 * 4..start + dirty.x1 * 4];
                for (x, pixel) in (dirty.x0..dirty.x1).zip(row.as_chunks_mut::<4>().0) {
                    // Outward rounding can create a shared physical edge pixel.
                    if damage[..i].iter().any(|&prior| prior.contains(x, y)) {
                        continue;
                    }
                    *pixel = rgba8(canvas.pixels[canvas.rect.index(x, y)]);
                    if band.format == CpuPixelFormat::Bgra8Srgb {
                        pixel.swap(0, 2);
                    }
                    count += 1;
                }
            }
        }
        count
    }

    fn replay(&self, scratch: &mut Scratch, bounds: PixelRect) {
        let Scratch { canvases, blur } = scratch;
        if canvases.is_empty() {
            canvases.push(Canvas::default());
        }
        canvases[0].reset(bounds, self.clear, None);
        let mut depth = 0;
        let mut cursor = 0;
        while let Some(op) = self.scene.ops.get(cursor) {
            match *op {
                Op::Draw(ref draw) => self.draw(draw, &mut canvases[depth], blur, depth == 0),
                Op::Begin(id) => {
                    let layer = &self.scene.layers[id];
                    let parent = canvases[depth].rect;
                    let rect = if depth > 0 && layer.mode == BlendMode::DstIn {
                        parent
                    } else {
                        layer.bounds.intersection(parent)
                    };
                    if !layer.visible || rect.is_empty() {
                        cursor = layer.end;
                        continue;
                    }
                    depth += 1;
                    if canvases.len() <= depth {
                        canvases.push(Canvas::default());
                    }
                    let (stack, top) = canvases.split_at_mut(depth);
                    top[0].reset(rect, [0.0; 4], layer.seeded.then(|| &stack[depth - 1]));
                }
                Op::End(id) => {
                    let (stack, top) = canvases.split_at_mut(depth);
                    let (ancestors, parent) = stack.split_at_mut(depth - 1);
                    self.resolve_layer(
                        &self.scene.layers[id],
                        &top[0],
                        &mut parent[0],
                        ancestors.last(),
                    );
                    depth -= 1;
                }
            }
            cursor += 1;
        }
    }

    fn resolve_layer(
        &self,
        layer: &Layer,
        source: &Canvas,
        parent: &mut Canvas,
        underlay: Option<&Canvas>,
    ) {
        let matrix = layer.filter.and_then(|id| self.list.color_matrix(id));
        for y in source.rect.y0..source.rect.y1 {
            for x in source.rect.x0..source.rect.x1 {
                let j = source.rect.index(x, y);
                let i = parent.rect.index(x, y);
                let src = source.pixels[j];
                let dst = parent.pixels[i];
                let clip = if layer.mode == BlendMode::DstIn || matrix.is_some() || source.seeded {
                    self.coverage(layer.clip, x, y)
                } else {
                    1.0
                };
                if layer.mode == BlendMode::DstIn {
                    let alpha =
                        matrix.map_or(src, |matrix| filter(src, matrix, clip))[3] * layer.opacity;
                    let keep = unit(1.0 - clip + alpha);
                    if parent.seeded
                        && let Some(underlay) = underlay
                    {
                        let background = underlay.pixels[underlay.rect.index(x, y)];
                        parent.pixels[i] = lerp(background, dst, keep);
                        parent.coverage[i] *= keep;
                    } else {
                        parent.pixels[i] = scale(dst, keep);
                    }
                } else if source.seeded {
                    let mut keep = scene_keep(dst, src, source.coverage[j]);
                    let (color, opacity) = if let Some(matrix) = matrix {
                        let isolated =
                            std::array::from_fn(|channel| src[channel] - dst[channel] * keep);
                        let mapped = filter(isolated, matrix, clip);
                        let max_keep = if dst[3] > 0.0 {
                            ((1.0 - mapped[3]) / dst[3]).min(1.0)
                        } else {
                            1.0
                        };
                        keep = (keep + isolated[3] - mapped[3]).clamp(0.0, max_keep);
                        (
                            std::array::from_fn(|channel| dst[channel] * keep + mapped[channel]),
                            layer.opacity,
                        )
                    } else {
                        (src, layer.opacity * clip)
                    };
                    parent.pixels[i] = lerp(dst, color, opacity);
                    if parent.seeded {
                        let coverage = &mut parent.coverage[i];
                        *coverage += opacity * (1.0 - keep) * (1.0 - *coverage);
                    }
                } else {
                    let mut src = scale(
                        matrix.map_or(src, |matrix| filter(src, matrix, clip)),
                        layer.opacity,
                    );
                    if underlay.is_none() {
                        src = dither_srgb(src, x, y);
                    }
                    parent.pixels[i] = blend(src, dst, layer.mode);
                    if parent.seeded {
                        let coverage = &mut parent.coverage[i];
                        *coverage += src[3] * (1.0 - *coverage);
                    }
                }
            }
        }
    }

    fn draw(&self, draw: &Draw, canvas: &mut Canvas, blur: &mut Blur, root: bool) {
        let pixels = draw.bounds.intersection(canvas.rect);
        if pixels.is_empty() {
            return;
        }
        let command = &self.list.commands()[draw.command];
        let snap = draw.space.pixel_snap(self.scale, self.list.pixel_origin());
        let snapped = |bounds| snap.map_or(bounds, |snap| snap.rect(bounds));
        let derivative = draw.space.derivative;
        let local = |x, y| draw.space.inverse.point(self.point(x, y));
        let clip = |x, y| self.coverage(draw.clip, x, y);
        match *command {
            DrawCmd::SdfQuad { .. } => {
                if let Some(quad) =
                    Quad::new(self.list, command, snap, derivative, |_| draw.ring_visible)
                {
                    paint_pixels(canvas, pixels, |x, y| {
                        let color = quad.paint(local(x, y), clip(x, y));
                        if root {
                            dither_srgb(color, x, y)
                        } else {
                            color
                        }
                    });
                }
            }
            DrawCmd::Sprite {
                bounds,
                texture,
                uv,
                tint,
                paint,
            }
            | DrawCmd::ExternalTexture {
                bounds,
                texture,
                uv,
                tint,
                paint,
            } => {
                let Some(texture) = self.textures.get(&texture) else {
                    return;
                };
                let external = matches!(command, DrawCmd::ExternalTexture { .. });
                let bg_image = if !external
                    && let Some(image) = paint.and_then(|id| self.list.texture_bg_image(id))
                {
                    let Some(payload) = self
                        .list
                        .paint_payloads()
                        .and_then(|buffer| buffer.bg_image(image.index))
                    else {
                        return;
                    };
                    Some((image, payload))
                } else {
                    None
                };
                let paint_params = paint
                    .and_then(|id| self.list.texture_paint(id))
                    .copied()
                    .unwrap_or_default();
                let bounds = snapped(bounds);
                let contour = ClipBox::new(bounds, paint_params.corners).resolve(None);
                let sprite = Sprite {
                    texture,
                    bounds,
                    uv,
                    tint,
                    paint: paint_params,
                    fit: paint
                        .and_then(|id| self.list.texture_fit(id))
                        .unwrap_or_default(),
                    external,
                };
                paint_pixels(canvas, pixels, |x, y| {
                    let point = local(x, y);
                    if !contains(bounds, point) {
                        return [0.0; 4];
                    }
                    let coverage = clip(x, y).min(clip_coverage(contour, point, derivative));
                    let sample = match bg_image {
                        Some((image, payload)) => sprite.sample_bg_image(point, payload, image),
                        None => sprite.sample(point),
                    };
                    let color = scale(sample, coverage);
                    if root && external {
                        dither_srgb(color, x, y)
                    } else {
                        color
                    }
                });
            }
            DrawCmd::GlyphRun {
                tint_color_glyphs, ..
            } => {
                let (gamma, transfer) = self.glyph_presentation;
                let mut ink = None;
                for (mask, color) in &self.scene.masks[draw.masks.clone()] {
                    let color = *color;
                    let coverage = match ink {
                        Some((previous, coverage)) if previous == color => coverage,
                        _ => {
                            let coverage = GlyphCoverage::new(color, gamma, transfer);
                            ink = Some((color, coverage));
                            coverage
                        }
                    };
                    let pixels = draw.space.bounds(mask.bounds, pixels, self.scale, 0.0);
                    paint_pixels(canvas, pixels, |x, y| {
                        let point = local(x, y);
                        if contains(mask.bounds, point) {
                            scale(
                                mask.sample(point, color, tint_color_glyphs, coverage),
                                clip(x, y),
                            )
                        } else {
                            [0.0; 4]
                        }
                    });
                }
            }
            DrawCmd::BackdropBlur {
                bounds,
                corners,
                radius,
                opacity,
                saturation,
            } => {
                let bounds = snapped(bounds);
                let contour = ClipBox::new(bounds, corners).resolve(None);
                let opacity = unit(opacity);
                let backdrop_coverage = |x, y| {
                    let point = local(x, y);
                    if contains(bounds, point) {
                        opacity * clip(x, y).min(clip_coverage(contour, point, derivative))
                    } else {
                        0.0
                    }
                };
                match self.backdrop {
                    BackdropPolicy::Blur => {
                        let Canvas {
                            pixels: dst,
                            rect,
                            seeded,
                            coverage,
                        } = canvas;
                        let saturation = if saturation.is_finite() {
                            saturation.max(0.0)
                        } else {
                            1.0
                        };
                        blur.apply(
                            dst,
                            *rect,
                            pixels,
                            blur_radius(radius, self.scale, self.extent),
                            |x, y, filtered, dst| {
                                let weight = backdrop_coverage(x, y);
                                if weight > 0.0 {
                                    *dst = lerp(*dst, saturate(filtered, saturation), weight);
                                    if *seeded {
                                        let coverage = &mut coverage[rect.index(x, y)];
                                        *coverage += weight * (1.0 - *coverage);
                                    }
                                }
                            },
                        );
                    }
                    BackdropPolicy::TintedFallback { tint } => {
                        let tint = premultiply(tint);
                        paint_pixels(canvas, pixels, |x, y| scale(tint, backdrop_coverage(x, y)));
                    }
                }
            }
            DrawCmd::CustomMaterial {
                bounds,
                material,
                payload,
                opacity,
                vertex_count,
            } => {
                let Some(hook) = self.material else {
                    return;
                };
                let payload = self.list.material_payload(payload).unwrap_or_default();
                paint_pixels(canvas, pixels, |x, y| {
                    let point = local(x, y);
                    let coverage = clip(x, y);
                    if coverage == 0.0 || !contains(bounds, point) {
                        return [0.0; 4];
                    }
                    let color = hook.sample(CpuMaterialSample {
                        material,
                        bounds,
                        point,
                        payload,
                        vertex_count,
                    });
                    scale(premultiply(color), coverage * unit(opacity))
                });
            }
            _ => {}
        }
    }

    fn point(&self, x: usize, y: usize) -> [f32; 2] {
        [(x as f32 + 0.5) / self.scale, (y as f32 + 0.5) / self.scale]
    }

    fn coverage(&self, clip: Option<usize>, x: usize, y: usize) -> f32 {
        self.scene
            .coverage(self.list, clip, [x, y], self.point(x, y))
    }
}

fn paint_pixels(
    canvas: &mut Canvas,
    rect: PixelRect,
    mut sample: impl FnMut(usize, usize) -> Pixel,
) {
    for y in rect.y0..rect.y1 {
        for x in rect.x0..rect.x1 {
            let source = sample(x, y);
            if source[3] > 0.0 {
                canvas.paint(canvas.rect.index(x, y), source);
            }
        }
    }
}

fn scene_keep(underlay: Pixel, result: Pixel, coverage: f32) -> f32 {
    underlay
        .into_iter()
        .zip(result)
        .fold(1.0 - coverage, |keep, (before, after)| {
            if before > 0.0 {
                keep.min(after / before.max(1e-20))
            } else {
                keep
            }
        })
        .clamp(0.0, 1.0)
}
