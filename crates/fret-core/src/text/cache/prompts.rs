use fret_render::{
    ClipBox, ClipShape, Corners, DrawCmd, DrawList, GlyphKey, PositionedGlyph, QuadPaint,
    SpriteRadialFill, TexturePaint,
};
use parley::layout::PositionedLayoutItem;
use smol_str::SmolStr;

use super::{CachedTextLayout, TextShaper};
use crate::{
    layout::{Direction, Length},
    text::{MirrorPolicy, ResolvedTextStyle, RichTokenVisual, TextLayout, TextStyle},
};

pub(super) struct KeycapLabel {
    caption: SmolStr,
    size: f32,
    scale: f32,
    width: f32,
    height: f32,
    glyphs: Vec<PositionedGlyph>,
}

impl TextShaper {
    fn keycap_label(&mut self, caption: &SmolStr, size: f32, scale: f32) -> &KeycapLabel {
        const CAPACITY: usize = 32;
        let index = self.keycaps.iter().position(|label| {
            label.caption == *caption && label.size == size && label.scale == scale
        });
        if let Some(index) = index {
            return &self.keycaps[index];
        }
        let mut layout = TextLayout::new();
        let style = TextStyle::default().with(|style| {
            style.font_size = Length::Px(size);
            style.wrap = false;
        });
        self.build(
            &mut layout,
            caption,
            None,
            None,
            style.resolve(Direction::Ltr, None, size),
            scale,
        );
        layout.break_all_lines(None);
        let height = layout.height() / scale;
        let width = layout.width() / scale;
        let mut glyphs = Vec::new();
        for item in layout.lines().flat_map(|line| line.items()) {
            if let PositionedLayoutItem::GlyphRun(run) = item {
                let font_id = self.intern(run.run());
                let size_px_q4 = (run.run().font_size() * 16.0).round() as u16;
                glyphs.extend(run.positioned_glyphs().map(|glyph| PositionedGlyph {
                    key: GlyphKey {
                        font_id,
                        glyph_id: glyph.id as u16,
                        size_px_q4,
                    },
                    x: glyph.x / scale,
                    y: glyph.y / scale,
                }));
            }
        }
        if self.keycaps.len() == CAPACITY {
            self.keycaps.pop_front();
        }
        self.keycaps.push_back(KeycapLabel {
            caption: caption.clone(),
            size,
            scale,
            width,
            height,
            glyphs,
        });
        self.keycaps.back().expect("inserted caption")
    }
}

pub(super) fn paint_inline_prompts(
    shaper: &mut TextShaper,
    entry: &CachedTextLayout,
    out: &mut DrawList,
    style: ResolvedTextStyle<'_>,
    origin: [f32; 2],
    opacity: f32,
    (editing, reveal): (bool, Option<usize>),
) {
    for (slot, local) in entry.inline_rects(editing, reveal) {
        let Some(paint) = style
            .inline_token_paints
            .iter()
            .find(|paint| paint.slot == slot)
        else {
            continue;
        };
        let bounds = local.translated(origin);
        match &paint.visual {
            RichTokenVisual::Sprite {
                texture,
                uv,
                tint,
                mirror,
                hold,
            } => {
                let mut uv = *uv;
                if *mirror == MirrorPolicy::Directional && entry.layout.is_rtl() {
                    std::mem::swap(&mut uv.u0, &mut uv.u1);
                }
                out.push_sprite(
                    bounds,
                    *texture,
                    uv,
                    tint.modulate_alpha(opacity),
                    TexturePaint::default(),
                );
                if let Some(hold) =
                    hold.filter(|hold| hold.progress.is_finite() && hold.progress > 0.0)
                {
                    out.push_sprite(
                        bounds,
                        hold.texture,
                        hold.uv,
                        hold.tint.modulate_alpha(opacity),
                        TexturePaint {
                            radial_fill: Some(SpriteRadialFill {
                                amount: hold.progress.clamp(0.0, 1.0),
                                start_angle: 0.0,
                                clockwise: true,
                            }),
                            ..Default::default()
                        },
                    );
                }
            }
            RichTokenVisual::Keycap { caption, fill, ink } => {
                let corners = Corners::all(bounds.height * 0.5);
                out.push_quad(
                    bounds,
                    *fill,
                    Default::default(),
                    opacity,
                    QuadPaint {
                        corners,
                        ..Default::default()
                    },
                );
                if caption.is_empty() || ink.a <= 0.0 || bounds.height <= 0.0 {
                    continue;
                }
                let label = shaper.keycap_label(caption, bounds.height * 0.62, entry.scale());
                if label.glyphs.is_empty() {
                    continue;
                }
                out.push(DrawCmd::PushClip(ClipShape::Box(ClipBox::new(
                    bounds, corners,
                ))));
                let source = out.append_glyphs_at(
                    &label.glyphs,
                    [
                        bounds.x + (bounds.width - label.width) * 0.5,
                        bounds.y + (bounds.height - label.height) * 0.5,
                    ],
                );
                out.push_glyph_pass(source, ink.modulate_alpha(opacity), [0.0; 2], 0.0);
                out.push(DrawCmd::PopClip);
            }
        }
    }
}
