use fret_render::{
    Affine2d, ClipBox, ClipShape, Color, DrawCmd, DrawList, NineSliceInsets, Rect, TextureFit,
    TextureId, TexturePaint, UvRect, map_sprite_local_to_uv,
};

use crate::{NodeId, UiTree, resource::AtlasRegion, spatial::TransformSpace};

pub(crate) struct AtlasSpritePaint {
    bounds: Rect,
    uv: UvRect,
    paint: TexturePaint,
    transform: Option<Affine2d>,
    clip: Option<ClipBox>,
}

impl AtlasSpritePaint {
    pub(crate) fn new(
        region: AtlasRegion,
        bounds: Rect,
        fit: TextureFit,
        mirrored: bool,
        mut paint: TexturePaint,
    ) -> Option<Self> {
        let fitted = fit.fit_rect(bounds, region.source_size.map(|extent| extent as f32));
        let visible = trimmed_bounds(region, fitted, mirrored);
        if !super::isolation::has_area(visible) {
            return None;
        }
        let cropped = !bounds.contains(visible.x, visible.y)
            || !bounds.contains(visible.x + visible.width, visible.y + visible.height);
        if cropped && bounds.intersection(visible).is_none() {
            return None;
        }
        let clip = (cropped
            || paint.corners != Default::default() && (visible != bounds || region.rotated))
            .then(|| ClipBox::new(bounds, std::mem::take(&mut paint.corners)));

        let mut uv = region.uv;
        let mut insets = atlas_insets(region, paint.nine_slice);
        if mirrored {
            if region.rotated {
                std::mem::swap(&mut uv.v0, &mut uv.v1);
                if let Some(insets) = &mut insets {
                    std::mem::swap(&mut insets.top, &mut insets.bottom);
                }
            } else {
                std::mem::swap(&mut uv.u0, &mut uv.u1);
                if let Some(insets) = &mut insets {
                    std::mem::swap(&mut insets.left, &mut insets.right);
                }
            }
        }
        if region.rotated {
            let style = &mut paint.nine_slice_style;
            std::mem::swap(&mut style.horizontal_stretch, &mut style.vertical_stretch);
            paint.radial_fill = paint.radial_fill.map(|mut fill| {
                fill.start_angle += std::f32::consts::FRAC_PI_2;
                fill.sanitized()
            });
        }
        paint.nine_slice = insets.filter(|insets| {
            insets.to_array() != [0.0; 4] || paint.nine_slice_style != Default::default()
        });
        let (bounds, transform) = if region.rotated {
            (
                Rect::new(0.0, 0.0, visible.height, visible.width),
                Some(Affine2d::from_cols(
                    [0.0, -1.0],
                    [1.0, 0.0],
                    [visible.x, visible.y + visible.height],
                )),
            )
        } else {
            (visible, None)
        };
        Some(Self {
            bounds,
            uv,
            paint,
            transform,
            clip,
        })
    }

    pub(super) fn push(self, out: &mut DrawList, texture: TextureId, tint: Color) {
        if let Some(clip) = self.clip {
            out.push(DrawCmd::PushClip(ClipShape::Box(clip)));
        }
        if let Some(transform) = self.transform {
            out.push_transform(transform.matrix());
        }
        out.push_sprite(self.bounds, texture, self.uv, tint, self.paint);
        if self.transform.is_some() {
            out.push(DrawCmd::PopTransform);
        }
        if self.clip.is_some() {
            out.push(DrawCmd::PopClip);
        }
    }

    pub(crate) fn point_to_uv(
        self,
        tree: &UiTree,
        id: NodeId,
        mut point: [f32; 2],
        texture_size: [f32; 2],
    ) -> Option<[f32; 2]> {
        let world = tree.world_space(id);
        let snap = |world: Option<TransformSpace>| tree.space_snap(id, world?);
        if self
            .clip
            .is_some_and(|clip| !clip.resolve(snap(world)).contains(point))
        {
            return None;
        }
        let mut draw_world = world;
        if let Some(transform) = self.transform {
            point = transform.inverse(0.0)?.point(point);
            draw_world = world.map(|world| world.compose(TransformSpace::Affine(transform)));
        }
        let bounds = snap(draw_world).map_or(self.bounds, |snap| snap.rect(self.bounds));
        if self.paint.corners != Default::default()
            && !ClipBox::new(bounds, self.paint.corners)
                .resolve(None)
                .contains(point)
        {
            return None;
        }
        map_sprite_local_to_uv(
            point,
            bounds,
            self.uv,
            TextureFit::Fill,
            texture_size,
            self.paint,
            false,
        )
    }
}

fn trimmed_bounds(region: AtlasRegion, fitted: Rect, mirrored: bool) -> Rect {
    let [width, height] = region.visible_size;
    let [source_width, source_height] = region.source_size;
    if [width, height] == [source_width, source_height] {
        return fitted;
    }
    let [left, top] = region.trim_offset;
    let left = if mirrored {
        source_width - (left + width)
    } else {
        left
    };
    let scale_x = fitted.width / source_width as f32;
    let scale_y = fitted.height / source_height as f32;
    Rect::new(
        fitted.x + left as f32 * scale_x,
        fitted.y + top as f32 * scale_y,
        width as f32 * scale_x,
        height as f32 * scale_y,
    )
}

fn atlas_insets(region: AtlasRegion, authored: Option<NineSliceInsets>) -> Option<NineSliceInsets> {
    let Some(authored) = authored else {
        return region.nine_slice;
    };
    if authored.to_array() == [0.0; 4]
        && let Some(mut packed) = region.nine_slice
    {
        if authored.inset_scale != 1.0 {
            packed.inset_scale = authored.inset_scale;
        }
        return Some(packed);
    }
    if region.rotated {
        Some(NineSliceInsets {
            left: authored.bottom,
            right: authored.top,
            top: authored.left,
            bottom: authored.right,
            ..authored
        })
    } else {
        Some(authored)
    }
}
