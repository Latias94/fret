use std::ops::Range;

use fret_render::{
    Affine2d, BlendMode, ClipShape, Color, ColorMatrixId, DrawCmd, DrawList, FontResolver,
    GlyphRunSource, PixelSnap, Rect, TextureId,
};
use rustc_hash::FxHashMap;

use crate::geometry::{PixelRect, Space, affine};
use crate::glyph::{CpuGlyphCache, PlacedMask};
use crate::pixel::unit;
use crate::quad::{Quad, clip_coverage};
use crate::{BackdropPolicy, CpuFrameStats, CpuMaterialHook, CpuRenderError, CpuTexture};

pub(crate) struct Setup<'a> {
    pub list: &'a DrawList,
    pub fonts: &'a dyn FontResolver,
    pub textures: &'a FxHashMap<TextureId, CpuTexture>,
    pub material: Option<&'a dyn CpuMaterialHook>,
    pub dirty: &'a [PixelRect],
    pub halo: usize,
    pub extent: PixelRect,
    pub scale: f32,
    pub backdrop: BackdropPolicy,
}

#[derive(Debug, Default)]
pub(crate) struct Scene {
    pub ops: Vec<Op>,
    pub masks: Vec<(PlacedMask, Color)>,
    pub layers: Vec<Layer>,
    clips: Vec<Clip>,
    transforms: Vec<Option<Space>>,
    clip_stack: Vec<usize>,
    layer_stack: Vec<usize>,
}

#[derive(Debug)]
pub(crate) enum Op {
    Draw(Draw),
    Begin(usize),
    End(usize),
}

#[derive(Debug)]
pub(crate) struct Draw {
    pub command: usize,
    pub space: Space,
    pub clip: Option<usize>,
    pub bounds: PixelRect,
    pub masks: Range<usize>,
    pub ring_visible: bool,
}

#[derive(Debug)]
pub(crate) struct Layer {
    pub bounds: PixelRect,
    pub opacity: f32,
    pub mode: BlendMode,
    pub filter: Option<ColorMatrixId>,
    pub clip: Option<usize>,
    pub seeded: bool,
    pub visible: bool,
    pub end: usize,
    depths: [usize; 2],
    active: bool,
    has_content: bool,
}

#[derive(Debug)]
struct Clip {
    shape: ClipShape,
    space: Option<Space>,
    snap: Option<PixelSnap>,
    parent: Option<usize>,
    surface_bounds: Rect,
    bounds: PixelRect,
}

impl Scene {
    pub fn prepare(
        &mut self,
        setup: &Setup<'_>,
        (glyphs, private_glyphs): (&mut CpuGlyphCache, &mut Option<Box<CpuGlyphCache>>),
    ) -> Result<CpuFrameStats, CpuRenderError> {
        self.ops.clear();
        self.masks.clear();
        self.layers.clear();
        self.clips.clear();
        self.transforms.clear();
        self.clip_stack.clear();
        self.layer_stack.clear();
        self.transforms.push(Space::new(
            Affine2d::IDENTITY,
            setup.scale,
            fret_render::SnapMode::Pixel,
        ));
        let surface = setup.logical_extent();
        let mut stats = CpuFrameStats::default();
        for (index, command) in setup.list.commands().iter().enumerate() {
            let space = self.transforms.last().copied().flatten();
            let clip = self.clip_stack.last().copied();
            let clip_bounds = clip.map_or(setup.extent, |id| self.clips[id].bounds);
            let parent = self.layer_stack.last().copied();
            let visible = parent.is_none_or(|id| self.layers[id].active);
            let depths = [self.clip_stack.len(), self.transforms.len()];
            let layer_depths = parent.map_or([0, 1], |id| self.layers[id].depths);
            match *command {
                DrawCmd::PushTransform(id) => {
                    let matrix = *setup
                        .list
                        .transform(id)
                        .ok_or(CpuRenderError::InvalidDrawList)?;
                    let transform = affine(matrix);
                    let snap = setup
                        .list
                        .transform_snap(id)
                        .ok_or(CpuRenderError::InvalidDrawList)?;
                    stats.unsupported_transforms +=
                        usize::from(space.is_some() && transform.is_none());
                    self.transforms
                        .push(space.zip(transform).and_then(|(parent, local)| {
                            Space::new(
                                parent.world.compose(local),
                                setup.scale,
                                parent.snap.inherit(snap),
                            )
                        }));
                }
                DrawCmd::PopTransform => {
                    if depths[1] <= layer_depths[1] {
                        return Err(CpuRenderError::InvalidDrawList);
                    }
                    self.transforms.pop();
                }
                DrawCmd::PushClip(shape) => {
                    let snap =
                        space.and_then(|s| s.pixel_snap(setup.scale, setup.list.pixel_origin()));
                    let contour = setup
                        .list
                        .resolve_clip(shape, snap)
                        .ok_or(CpuRenderError::InvalidDrawList)?;
                    let surface_bounds = space
                        .filter(|_| !contour.is_empty())
                        .and_then(|space| {
                            let parent = clip.map_or(surface, |id| self.clips[id].surface_bounds);
                            if contour.axes == [false; 2] {
                                return Some(parent);
                            }
                            let mut bounds = contour.coarse_bounds(space.world);
                            if contour.polygon().is_some()
                                || contour.radii != [0.0; 4]
                                || snap.is_none()
                            {
                                // Shaped clips include their AA fringe in the coarse bounds.
                                bounds = bounds.outset(Default::default(), setup.scale.recip());
                            }
                            parent.intersection(bounds)
                        })
                        .unwrap_or_default();
                    let bounds = PixelRect::cover(surface_bounds, clip_bounds, setup.scale, 0.0);
                    self.clip_stack.push(self.clips.len());
                    self.clips.push(Clip {
                        shape,
                        space,
                        snap,
                        parent: clip,
                        surface_bounds,
                        bounds,
                    });
                }
                DrawCmd::PopClip => {
                    if depths[0] <= layer_depths[0] {
                        return Err(CpuRenderError::InvalidDrawList);
                    }
                    self.clip_stack.pop();
                }
                DrawCmd::PushLayer {
                    opacity,
                    blend_mode,
                    bounds,
                    color_matrix,
                } => {
                    if color_matrix.is_some_and(|id| setup.list.color_matrix(id).is_none()) {
                        return Err(CpuRenderError::InvalidDrawList);
                    }
                    let opacity = unit(opacity);
                    let active = visible
                        && space.is_some()
                        && (opacity > 0.0 || blend_mode == BlendMode::DstIn);
                    let bounds = space.map_or(PixelRect::default(), |space| {
                        space.bounds(bounds, clip_bounds, setup.scale, 0.0)
                    });
                    self.ops.push(Op::Begin(self.layers.len()));
                    self.layer_stack.push(self.layers.len());
                    self.layers.push(Layer {
                        bounds,
                        opacity,
                        mode: blend_mode,
                        filter: color_matrix,
                        clip,
                        seeded: false,
                        visible: false,
                        end: 0,
                        depths,
                        active,
                        has_content: false,
                    });
                }
                DrawCmd::PopLayer => {
                    let Some(id) = self.layer_stack.pop().filter(|_| layer_depths == depths) else {
                        return Err(CpuRenderError::InvalidDrawList);
                    };
                    self.ops.push(Op::End(id));
                    let layer = &mut self.layers[id];
                    layer.end = self.ops.len();
                    layer.visible =
                        layer.active && (layer.has_content || layer.mode == BlendMode::DstIn);
                    let (bounds, seeded) = (layer.bounds, layer.seeded);
                    if layer.visible
                        && layer.mode != BlendMode::DstIn
                        && let Some(&parent) = self.layer_stack.last()
                    {
                        let parent = &mut self.layers[parent];
                        parent.bounds = parent.bounds.union(bounds);
                        parent.has_content = true;
                        parent.seeded |= seeded && parent.mode == BlendMode::SrcOver;
                    }
                }
                _ if visible => {
                    if let Some(space) = space {
                        self.draw(
                            setup,
                            (glyphs, private_glyphs),
                            &mut stats,
                            Draw {
                                command: index,
                                space,
                                clip,
                                bounds: clip_bounds,
                                masks: 0..0,
                                ring_visible: false,
                            },
                        );
                    } else {
                        stats.unsupported_slots +=
                            usize::from(matches!(command, DrawCmd::RenderSlot { .. }));
                        stats.unsupported_materials +=
                            usize::from(matches!(command, DrawCmd::CustomMaterial { .. }));
                    }
                }
                _ => {}
            }
        }
        if !self.layer_stack.is_empty() || !self.clip_stack.is_empty() || self.transforms.len() != 1
        {
            return Err(CpuRenderError::InvalidDrawList);
        }
        Ok(stats)
    }

    fn draw(
        &mut self,
        setup: &Setup<'_>,
        (glyphs, private_glyphs): (&mut CpuGlyphCache, &mut Option<Box<CpuGlyphCache>>),
        stats: &mut CpuFrameStats,
        mut draw: Draw,
    ) {
        let command = &setup.list.commands()[draw.command];
        let snap = draw
            .space
            .pixel_snap(setup.scale, setup.list.pixel_origin());
        let draw_bounds = |rect, pad| draw.space.bounds(rect, draw.bounds, setup.scale, pad);
        let snapped = |rect| snap.map_or(rect, |snap| snap.rect(rect));
        let mut blur = 0;
        let bounds = match *command {
            DrawCmd::SdfQuad { .. } => {
                let ring_visible = |caster| {
                    let clip = draw.clip.map_or_else(
                        || setup.logical_extent(),
                        |id| self.clips[id].surface_bounds,
                    );
                    clip.intersection(draw.space.world.bounds(caster)).is_some()
                };
                let Some(quad) = Quad::new(
                    setup.list,
                    command,
                    snap,
                    draw.space.derivative,
                    ring_visible,
                ) else {
                    return;
                };
                draw.ring_visible = quad.has_ring();
                draw.space.bounds(
                    quad.bounds(),
                    if draw.ring_visible {
                        setup.extent
                    } else {
                        draw.bounds
                    },
                    setup.scale,
                    quad.aa_padding(),
                )
            }
            DrawCmd::Sprite {
                bounds, texture, ..
            }
            | DrawCmd::ExternalTexture {
                bounds, texture, ..
            } => {
                let bounds = draw_bounds(snapped(bounds), 0.0);
                if !setup.textures.contains_key(&texture) {
                    stats.missing_textures += usize::from(setup.intersects(bounds));
                    return;
                }
                bounds
            }
            DrawCmd::GlyphRun {
                source,
                color,
                offset,
                stroke_width,
                tint_color_glyphs,
            } => {
                if unit(color.a) == 0.0 {
                    return;
                }
                let mut bounds = PixelRect::default();
                let start = self.masks.len();
                let mut include = |mask: PlacedMask, color| {
                    let pixels = draw_bounds(mask.bounds, 0.0);
                    bounds = bounds.union(pixels);
                    if setup.intersects(pixels) {
                        self.masks.push((mask, color));
                    }
                };
                match source {
                    GlyphRunSource::Text { start, count }
                    | GlyphRunSource::PrivateText { start, count } => {
                        let start = start as usize;
                        let Some(glyph_run) = start
                            .checked_add(count as usize)
                            .and_then(|end| setup.list.glyphs().get(start..end))
                        else {
                            stats.unsupported_commands += 1;
                            return;
                        };
                        let cache = if matches!(source, GlyphRunSource::PrivateText { .. }) {
                            private_glyphs
                                .get_or_insert_with(|| Box::new(CpuGlyphCache::new(256 * 1024)))
                        } else {
                            glyphs
                        };
                        let modulation = setup.list.glyph_modulations(source).unwrap_or_default();
                        for (index, &glyph) in glyph_run.iter().enumerate() {
                            let color = modulation.get(index).map_or(color, |sample| {
                                sample.apply(color, stroke_width == 0.0 && !tint_color_glyphs)
                            });
                            if unit(color.a) == 0.0 {
                                continue;
                            }
                            match cache.glyph(
                                setup.list.font_scope(),
                                glyph,
                                (offset, stroke_width),
                                (
                                    draw.space.world,
                                    setup.scale,
                                    draw.space.snap,
                                    setup.list.pixel_origin(),
                                ),
                                setup.fonts,
                            ) {
                                Ok(Some(mask)) => include(mask, color),
                                Ok(None) => {}
                                Err(_) => stats.missing_glyphs += 1,
                            }
                        }
                    }
                    GlyphRunSource::Icon { index, bounds } => {
                        if let Some(icon) = setup.list.icons().get(index as usize) {
                            if let Some(mask) = glyphs.icon(
                                icon,
                                bounds,
                                draw.space.world,
                                setup.scale,
                                draw.space.snap,
                                setup.list.pixel_origin(),
                            ) {
                                include(mask, color);
                            }
                        } else {
                            stats.unsupported_commands += 1;
                        }
                    }
                }
                draw.masks = start..self.masks.len();
                bounds
            }
            DrawCmd::BackdropBlur {
                bounds,
                radius,
                opacity,
                ..
            } => {
                if blur_radius(radius, setup.scale, setup.extent) == 0 || unit(opacity) == 0.0 {
                    return;
                }
                if matches!(setup.backdrop, BackdropPolicy::Blur) {
                    blur = blur_radius(radius, setup.scale, setup.extent);
                }
                draw_bounds(snapped(bounds), 0.0)
            }
            DrawCmd::CustomMaterial {
                bounds,
                material,
                opacity,
                ..
            } => {
                let bounds = draw_bounds(bounds, 0.0);
                if !setup.material.is_some_and(|hook| hook.supports(material)) {
                    stats.unsupported_materials += usize::from(setup.intersects(bounds));
                    return;
                }
                if unit(opacity) == 0.0 {
                    return;
                }
                bounds
            }
            DrawCmd::RenderSlot { bounds, .. } => {
                stats.unsupported_slots += usize::from(setup.intersects(draw_bounds(bounds, 0.0)));
                return;
            }
            _ => {
                stats.unsupported_commands += 1;
                return;
            }
        };
        if bounds.is_empty() {
            return;
        }
        if let Some(&layer) = self.layer_stack.last() {
            let layer = &mut self.layers[layer];
            layer.has_content = true;
            layer.bounds = layer.bounds.union(bounds.expand(blur, setup.extent));
            layer.seeded |= blur != 0 && layer.mode == BlendMode::SrcOver;
        }
        if setup.intersects(bounds) {
            draw.bounds = bounds;
            stats.commands_drawn += 1;
            self.ops.push(Op::Draw(draw));
        }
    }

    pub fn coverage(
        &self,
        list: &DrawList,
        mut index: Option<usize>,
        pixel: [usize; 2],
        point: [f32; 2],
    ) -> f32 {
        let mut coverage = 1.0_f32;
        while let Some(id) = index {
            let clip = &self.clips[id];
            if !clip.bounds.contains(pixel[0], pixel[1]) {
                return 0.0;
            }
            if let Some(space) = clip.space
                && let Some(contour) = list.resolve_clip(clip.shape, clip.snap)
            {
                coverage = coverage.min(clip_coverage(
                    contour,
                    space.inverse.point(point),
                    space.derivative,
                ));
            }
            if coverage == 0.0 {
                break;
            }
            index = clip.parent;
        }
        coverage
    }
}

impl Setup<'_> {
    fn logical_extent(&self) -> Rect {
        Rect::new(
            0.0,
            0.0,
            self.extent.width() as f32 / self.scale,
            self.extent.height() as f32 / self.scale,
        )
    }

    fn intersects(&self, bounds: PixelRect) -> bool {
        !bounds.is_empty()
            && self.dirty.iter().any(|&region| {
                !bounds
                    .intersection(region.expand(self.halo, self.extent))
                    .is_empty()
            })
    }
}

pub(crate) fn blur_radius(radius: f32, scale: f32, extent: PixelRect) -> usize {
    if radius.is_finite() && radius > 0.0 {
        ((f64::from(radius) * f64::from(scale)).ceil() as usize).min(extent.x1.max(extent.y1))
    } else {
        0
    }
}

pub(crate) fn backdrop_halo(list: &DrawList, scale: f32, extent: PixelRect) -> usize {
    // A pixel can sample through more than one earlier blur. Use the sum of the
    // kernel radii so any dirty tile matches a complete paint-order replay.
    list.commands().iter().fold(0_usize, |total, command| {
        if let DrawCmd::BackdropBlur {
            radius, opacity, ..
        } = *command
            && unit(opacity) > 0.0
        {
            total
                .saturating_add(blur_radius(radius, scale, extent))
                .min(extent.x1.max(extent.y1))
        } else {
            total
        }
    })
}
