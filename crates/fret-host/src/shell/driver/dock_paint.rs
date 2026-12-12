use std::collections::BTreeMap;

use dockspace::{
    DropZone, LogicalRect, NodeId, SolvedEdgeDock, SolvedFloating, SolvedOverlay, SolvedSplitter,
    SolvedTabs, SurfaceId, TabMemberInfo,
};
use fret_core::text::TextLayoutCache;
use fret_dockspace::dockspace_chrome::SolvedTabStrip;
use fret_dockspace::{DockPainter, PanePlacement, SolvedOpenPopup, TabLabelMeasurer, TabTextNodes};
use fret_render::{
    BorderWidths, BoxShadow, ClipShape, Color, Corners, DrawCmd, DrawList, GlyphRunSource,
    Gradient, GradientView, QuadDecoration, QuadPaint, Rect, SurfaceMapping,
};
use winit::window::Theme;

use super::super::{HostError, docking::chrome_text_style};

#[derive(Clone, Copy, Debug)]
pub(super) struct DockPalette {
    pub(super) chrome: Color,
    pub(super) selected: Color,
    pub(super) ink: Color,
    pub(super) preview: Color,
    pub(super) preview_border: Color,
    pub(super) guide_fill: Color,
    pub(super) guide_border: Color,
    pub(super) guide_active_fill: Color,
    pub(super) guide_active_border: Color,
    pub(super) guide_cue: Color,
    pub(super) guide_active_cue: Color,
    pub(super) guide_shadow: Color,
}

impl DockPalette {
    pub(super) fn from_environment(theme: Option<Theme>, high_contrast: bool) -> Self {
        match (theme, high_contrast) {
            (Some(Theme::Light), false) => Self::light(),
            (Some(Theme::Light), true) => Self::high_contrast_light(),
            (_, true) => Self::high_contrast_dark(),
            (_, false) => Self::dark(),
        }
    }

    fn dark() -> Self {
        Self {
            chrome: Color::from_linear(0.035, 0.043, 0.053, 1.0),
            selected: Color::from_linear(0.069, 0.091, 0.116, 1.0),
            ink: Color::from_linear(0.88, 0.91, 0.94, 1.0),
            preview: Color::from_linear(0.065, 0.28, 0.66, 0.35),
            preview_border: Color::from_srgb8(96, 165, 250, 220),
            guide_fill: Color::from_srgb8(34, 38, 46, 236),
            guide_border: Color::from_srgb8(130, 146, 170, 225),
            guide_active_fill: Color::from_srgb8(44, 114, 214, 245),
            guide_active_border: Color::from_srgb8(191, 219, 254, 255),
            guide_cue: Color::from_srgb8(216, 226, 240, 240),
            guide_active_cue: Color::from_srgb8(255, 255, 255, 255),
            guide_shadow: Color::from_srgb8(0, 0, 0, 72),
        }
    }

    fn light() -> Self {
        Self {
            chrome: Color::from_srgb8(223, 223, 227, 255),
            selected: Color::from_srgb8(244, 244, 246, 255),
            ink: Color::from_srgb8(27, 27, 30, 255),
            preview: Color::from_srgb8(37, 99, 209, 64),
            preview_border: Color::from_srgb8(37, 99, 209, 220),
            guide_fill: Color::from_srgb8(248, 249, 252, 242),
            guide_border: Color::from_srgb8(120, 128, 142, 230),
            guide_active_fill: Color::from_srgb8(37, 99, 209, 242),
            guide_active_border: Color::from_srgb8(25, 74, 167, 255),
            guide_cue: Color::from_srgb8(54, 62, 74, 240),
            guide_active_cue: Color::from_srgb8(255, 255, 255, 255),
            guide_shadow: Color::from_srgb8(9, 9, 11, 56),
        }
    }

    fn high_contrast_dark() -> Self {
        Self {
            chrome: Color::from_srgb8(0, 0, 0, 255),
            selected: Color::from_srgb8(24, 24, 30, 255),
            ink: Color::from_srgb8(255, 255, 255, 255),
            preview: Color::from_srgb8(56, 189, 248, 96),
            preview_border: Color::from_srgb8(255, 255, 255, 255),
            guide_fill: Color::from_srgb8(12, 12, 16, 250),
            guide_border: Color::from_srgb8(255, 255, 255, 255),
            guide_active_fill: Color::from_srgb8(0, 122, 255, 255),
            guide_active_border: Color::from_srgb8(255, 255, 255, 255),
            guide_cue: Color::from_srgb8(255, 255, 255, 255),
            guide_active_cue: Color::from_srgb8(255, 255, 255, 255),
            guide_shadow: Color::from_srgb8(0, 0, 0, 120),
        }
    }

    fn high_contrast_light() -> Self {
        Self {
            chrome: Color::from_srgb8(255, 255, 255, 255),
            selected: Color::from_srgb8(232, 236, 242, 255),
            ink: Color::from_srgb8(0, 0, 0, 255),
            preview: Color::from_srgb8(0, 59, 153, 72),
            preview_border: Color::from_srgb8(0, 0, 0, 255),
            guide_fill: Color::from_srgb8(255, 255, 255, 250),
            guide_border: Color::from_srgb8(0, 0, 0, 255),
            guide_active_fill: Color::from_srgb8(0, 59, 153, 255),
            guide_active_border: Color::from_srgb8(0, 0, 0, 255),
            guide_cue: Color::from_srgb8(0, 0, 0, 255),
            guide_active_cue: Color::from_srgb8(255, 255, 255, 255),
            guide_shadow: Color::from_srgb8(0, 0, 0, 72),
        }
    }
}

pub(super) struct Painter<'a, F> {
    pub(super) list: &'a mut DrawList,
    pub(super) text: &'a mut TextLayoutCache,
    pub(super) titles: &'a mut TabTextNodes,
    pub(super) strips: &'a BTreeMap<NodeId, SolvedTabStrip>,
    pub(super) scale: f32,
    pub(super) palette: DockPalette,
    pub(super) pane: F,
}

fn rect(bounds: LogicalRect) -> Rect {
    Rect::new(
        bounds.x() as f32,
        bounds.y() as f32,
        bounds.width() as f32,
        bounds.height() as f32,
    )
}

fn shrink_rect(rect: Rect, inset: f32) -> Rect {
    let inset = inset.max(0.0).min(rect.width * 0.5).min(rect.height * 0.5);
    Rect::new(
        rect.x + inset,
        rect.y + inset,
        (rect.width - inset * 2.0).max(0.0),
        (rect.height - inset * 2.0).max(0.0),
    )
}

fn scale_alpha(color: Color, factor: f32) -> Color {
    Color::from_linear(
        color.r,
        color.g,
        color.b,
        (color.a * factor).clamp(0.0, 1.0),
    )
}

const GUIDE_CUE_INSET: f32 = 5.0;
const GUIDE_CUE_EDGE_FRACTION: f32 = 0.38;
const GUIDE_DISABLED_FILL_OPACITY: f32 = 0.35;
const GUIDE_DISABLED_CUE_OPACITY: f32 = 0.5;

fn describe_guide_cue(zone: DropZone, button: Rect) -> (Rect, Rect) {
    let pane = shrink_rect(button, GUIDE_CUE_INSET);
    let inner = shrink_rect(pane, 2.0);
    let width = (inner.width * GUIDE_CUE_EDGE_FRACTION)
        .max(1.0)
        .min(inner.width);
    let height = (inner.height * GUIDE_CUE_EDGE_FRACTION)
        .max(1.0)
        .min(inner.height);
    let emphasis = match zone {
        DropZone::Center => {
            let cw = inner.width * 0.62;
            let ch = inner.height * 0.62;
            Rect::new(
                inner.x + (inner.width - cw) * 0.5,
                inner.y + (inner.height - ch) * 0.5,
                cw,
                ch,
            )
        }
        DropZone::Left => Rect::new(inner.x, inner.y, width, inner.height),
        DropZone::Right => Rect::new(inner.x + inner.width - width, inner.y, width, inner.height),
        DropZone::Top => Rect::new(inner.x, inner.y, inner.width, height),
        DropZone::Bottom => Rect::new(
            inner.x,
            inner.y + inner.height - height,
            inner.width,
            height,
        ),
    };
    (pane, emphasis)
}

use std::sync::LazyLock;
static CLOSE: LazyLock<fret_render::Icon> =
    LazyLock::new(|| line_icon("M 5 5 L 19 19 M 19 5 L 5 19"));
static LEFT: LazyLock<fret_render::Icon> = LazyLock::new(|| line_icon("M 15 5 L 8 12 L 15 19"));
static RIGHT: LazyLock<fret_render::Icon> = LazyLock::new(|| line_icon("M 9 5 L 16 12 L 9 19"));
static MENU: LazyLock<fret_render::Icon> = LazyLock::new(|| line_icon("M 5 8 L 12 15 L 19 8"));

impl<F> Painter<'_, F> {
    fn fill(&mut self, bounds: LogicalRect, color: Color) {
        self.list.push_quad(
            rect(bounds),
            color,
            Default::default(),
            1.0,
            QuadPaint::default(),
        );
    }

    fn fill_framed(&mut self, bounds: LogicalRect, color: Color, border: Color) {
        self.list.push_quad(
            rect(bounds),
            color,
            BorderWidths::all(1.0),
            1.0,
            QuadPaint {
                border_color: border,
                corners: Corners::all(4.0),
                decoration: None,
            },
        );
    }

    fn fill_preview(&mut self, bounds: LogicalRect) {
        self.list.push_quad(
            rect(bounds),
            self.palette.preview,
            BorderWidths::all(1.5),
            1.0,
            QuadPaint {
                border_color: self.palette.preview_border,
                corners: Corners::all(4.0),
                decoration: None,
            },
        );
    }

    fn paint_drop_guide_button(
        &mut self,
        zone: DropZone,
        draw_bounds: LogicalRect,
        active: bool,
        eligible: bool,
    ) {
        let button = rect(draw_bounds);
        let base_fill = if active {
            self.palette.guide_active_fill
        } else {
            self.palette.guide_fill
        };
        let base_border = if active {
            self.palette.guide_active_border
        } else {
            self.palette.guide_border
        };
        let base_cue = if active {
            self.palette.guide_active_cue
        } else {
            self.palette.guide_cue
        };
        let fill = if eligible {
            base_fill
        } else {
            scale_alpha(base_fill, GUIDE_DISABLED_FILL_OPACITY)
        };
        // Keep active border legible even when hovering a rejected target.
        let border_color = if eligible || active {
            base_border
        } else {
            scale_alpha(base_border, GUIDE_DISABLED_CUE_OPACITY)
        };
        let cue_color = if eligible {
            base_cue
        } else {
            scale_alpha(base_cue, GUIDE_DISABLED_CUE_OPACITY)
        };

        let face = shrink_rect(button, 1.5_f32.min(button.width.min(button.height) * 0.25));
        let shadow = self.list.push_decoration(&QuadDecoration {
            shadows: std::iter::once(BoxShadow {
                offset: [0.0, 1.0],
                blur: 4.0,
                spread: 0.0,
                color: self.palette.guide_shadow,
                inset: false,
            })
            .collect(),
            ..Default::default()
        });
        self.list.push_quad(
            face,
            fill,
            BorderWidths::all(if active { 1.75 } else { 1.0 }),
            1.0,
            QuadPaint {
                border_color,
                corners: Corners::all(6.0),
                decoration: Some(shadow),
            },
        );

        let (cue_rect, emphasis_rect) = describe_guide_cue(zone, button);
        self.list.push_quad(
            cue_rect,
            Color::TRANSPARENT,
            BorderWidths::all(1.0),
            1.0,
            QuadPaint {
                border_color: cue_color,
                corners: Corners::all(2.0),
                decoration: None,
            },
        );
        self.list.push_quad(
            emphasis_rect,
            cue_color,
            BorderWidths::default(),
            1.0,
            QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::all(1.0),
                decoration: None,
            },
        );
    }

    fn label(&mut self, member: &TabMemberInfo, bounds: LogicalRect, clip: LogicalRect) {
        let mut measurer =
            TabLabelMeasurer::new(self.text, self.titles, chrome_text_style(), self.scale);
        let bounds = rect(bounds);
        let glyphs = measurer.glyphs_with_width(member, Some(bounds.width));
        self.list
            .push(DrawCmd::PushClip(ClipShape::rect(rect(clip))));
        self.list.push_glyph_run_at(
            glyphs,
            self.palette.ink,
            (bounds.x, bounds.y + (bounds.height - 16.0).max(0.0) * 0.5),
        );
        self.list.push(DrawCmd::PopClip);
    }

    fn control(&mut self, bounds: LogicalRect, icon: &fret_render::Icon) {
        let bounds = rect(bounds);
        let size = bounds.width.min(bounds.height).min(12.0);
        let bounds = Rect::new(
            bounds.x + (bounds.width - size) * 0.5,
            bounds.y + (bounds.height - size) * 0.5,
            size,
            size,
        );
        self.list.push_icon(icon, bounds, self.palette.ink);
    }
}

impl<F> DockPainter for Painter<'_, F>
where
    F: FnMut(PanePlacement, &mut DrawList, &mut TextLayoutCache) -> Result<(), HostError>,
{
    type Error = HostError;

    fn paint_edge_dock(
        &mut self,
        _surface: SurfaceId,
        dock: &SolvedEdgeDock,
    ) -> Result<(), HostError> {
        let bounds = if dock.open {
            dock.bounds
        } else {
            dock.collapsed_strip_bounds.unwrap_or(dock.bounds)
        };
        self.fill(bounds, self.palette.chrome);
        Ok(())
    }

    fn paint_floating_frame(
        &mut self,
        _surface: SurfaceId,
        floating: &SolvedFloating,
    ) -> Result<(), HostError> {
        self.fill_framed(
            floating.outer_bounds,
            self.palette.chrome,
            if floating.is_frontmost {
                self.palette.guide_active_border
            } else {
                self.palette.guide_border
            },
        );
        self.fill(
            floating.title_bounds,
            if floating.is_frontmost {
                self.palette.selected
            } else {
                self.palette.chrome
            },
        );
        Ok(())
    }

    fn paint_tabs_chrome(
        &mut self,
        _surface: SurfaceId,
        tabs: &SolvedTabs,
        strip: Option<&SolvedTabStrip>,
    ) -> Result<(), HostError> {
        let palette = self.palette;
        self.fill(tabs.bounds, palette.chrome);
        let Some(strip) = strip else {
            return Ok(());
        };
        self.fill(strip.header_bounds, palette.chrome);
        for tab in &strip.tabs {
            if tab.selected {
                self.fill(tab.visible_bounds, palette.selected);
            }
            if let Some(member) = tabs.members.iter().find(|m| m.key == tab.key) {
                self.label(member, tab.text_bounds, tab.text_bounds);
            }
            if let Some(close) = tab.close_bounds {
                self.control(close, &CLOSE);
            }
        }
        if let Some(bounds) = strip.scroll_backward {
            self.fill(bounds, palette.chrome);
            self.control(bounds, &LEFT);
        }
        if let Some(bounds) = strip.scroll_forward {
            self.fill(bounds, palette.chrome);
            self.control(bounds, &RIGHT);
        }
        if let Some(bounds) = strip.overflow_menu {
            self.fill(bounds, palette.chrome);
            self.control(bounds, &MENU);
        }
        Ok(())
    }

    fn paint_splitter(
        &mut self,
        _surface: SurfaceId,
        splitter: &SolvedSplitter,
    ) -> Result<(), HostError> {
        self.fill(splitter.draw_bounds, self.palette.chrome);
        Ok(())
    }

    fn paint_pane(&mut self, placement: PanePlacement) -> Result<(), HostError> {
        (self.pane)(placement, self.list, self.text)
    }

    fn paint_overlay(
        &mut self,
        _surface: SurfaceId,
        overlay: &SolvedOverlay,
    ) -> Result<(), HostError> {
        if let Some(preview) = overlay.drop_preview {
            self.fill_preview(preview);
        }
        if let Some(floating) = overlay.floating_preview {
            self.fill_preview(floating);
        }
        if let Some(gap) = overlay.tab_gap {
            let marker_x = self
                .strips
                .get(&gap.tabs_node)
                .and_then(|strip| {
                    strip
                        .tabs
                        .iter()
                        .find(|tab| tab.ordinal == gap.index)
                        .map(|tab| tab.visible_bounds.x())
                        .or_else(|| strip.tabs.last().map(|tab| tab.visible_bounds.max().x()))
                })
                .unwrap_or_else(|| gap.header_bounds.x());
            let clamped_x = marker_x.clamp(
                gap.header_bounds.x(),
                (gap.header_bounds.max().x() - 2.0).max(gap.header_bounds.x()),
            );
            if let Ok(bar) = LogicalRect::new(
                clamped_x,
                gap.header_bounds.y() + 2.0,
                2.0,
                (gap.header_bounds.height() - 4.0).max(2.0),
            ) {
                self.fill(bar, self.palette.preview_border);
            }
        }
        for cluster in &overlay.guide_clusters {
            for button in &cluster.buttons {
                self.paint_drop_guide_button(
                    button.zone,
                    button.bounds,
                    button.active,
                    button.enabled,
                );
            }
        }
        Ok(())
    }

    fn paint_popup(
        &mut self,
        _surface: SurfaceId,
        popup: &SolvedOpenPopup,
    ) -> Result<(), HostError> {
        let palette = self.palette;
        self.fill_framed(popup.menu.bounds, palette.chrome, palette.guide_border);
        for row in &popup.menu.rows {
            if let Some(clip) = row.visible_bounds {
                if row.selected {
                    self.fill(clip, palette.selected);
                }
                if let Some(member) = popup.members.iter().find(|m| m.key == row.key) {
                    self.label(member, row.bounds, clip);
                }
            }
        }
        Ok(())
    }
}

fn line_icon(path: &'static str) -> fret_render::Icon {
    fret_render::Icon::new([fret_render::IconPath::new(
        path,
        fret_render::IconStyle::Stroke { width: 2.0 },
    )])
}

fn own_gradient(gradient: GradientView<'_>) -> Gradient {
    match gradient {
        GradientView::Linear {
            angle,
            stops,
            color_space,
        } => Gradient::Linear {
            angle,
            stops: stops.iter().copied().collect(),
            color_space,
        },
        GradientView::Radial {
            center,
            radius,
            stops,
            color_space,
        } => Gradient::Radial {
            center,
            radius,
            stops: stops.iter().copied().collect(),
            color_space,
        },
        GradientView::Conic {
            center,
            start_angle,
            stops,
            color_space,
        } => Gradient::Conic {
            center,
            start_angle,
            stops: stops.iter().copied().collect(),
            color_space,
        },
    }
}

pub(super) fn compose_surface(
    list: &mut DrawList,
    mapping: SurfaceMapping,
    paint: impl FnOnce(&mut DrawList) -> Result<(), HostError>,
) -> Result<(), HostError> {
    let Some(clip) = mapping.letterbox_clip() else {
        return paint(list);
    };
    let origin = mapping.physical_content_rect();
    let scale = mapping.scale();
    list.push_transform([
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [origin.x / scale, origin.y / scale, 0.0, 1.0],
    ]);
    list.push(DrawCmd::PushClip(ClipShape::rect(clip)));
    let result = paint(list);
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PopTransform);
    result
}

pub(super) fn compose_pane(
    destination: &mut DrawList,
    source: &DrawList,
    pane: PanePlacement,
    mut place_slot: impl FnMut(u32) -> u32,
) -> Result<(), HostError> {
    if source.font_scope() != destination.font_scope() && !source.glyphs().is_empty() {
        return Err(HostError::InvalidDockDrawList);
    }
    destination.push(DrawCmd::PushClip(ClipShape::rect(pane.clip)));
    destination.push_transform([
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [pane.layout_bounds.x, pane.layout_bounds.y, 0.0, 1.0],
    ]);
    let GlyphRunSource::Text {
        start: glyph_offset,
        ..
    } = destination.append_glyphs_at(source.glyphs(), [0.0; 2])
    else {
        unreachable!()
    };
    for command in source.commands() {
        match *command {
            DrawCmd::SdfQuad {
                bounds,
                fill,
                border_width,
                paint,
                opacity,
            } => {
                let mut paint = paint
                    .and_then(|id| source.quad_paint(id))
                    .copied()
                    .unwrap_or_default();
                paint.decoration =
                    paint
                        .decoration
                        .and_then(|id| source.decoration(id))
                        .map(|view| {
                            destination.push_decoration(&QuadDecoration {
                                ring_width: view.ring_width,
                                ring_offset: view.ring_offset,
                                ring_color: view.ring_color,
                                shadows: view.shadows.iter().copied().collect(),
                                gradient: view.gradient.map(own_gradient),
                                border_style: view.border_style,
                                border_colors: view.border_colors,
                                background_clip: view.background_clip,
                            })
                        });
                destination.push_quad(bounds, fill, border_width, opacity, paint);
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
                let fit = paint
                    .and_then(|id| source.texture_fit(id))
                    .unwrap_or_default();
                let paint = paint
                    .and_then(|id| source.texture_paint(id))
                    .copied()
                    .unwrap_or_default();
                destination.push_fitted_sprite(bounds, texture, uv, tint, paint, fit);
                if matches!(command, DrawCmd::ExternalTexture { .. }) {
                    let last = destination
                        .commands_mut()
                        .last_mut()
                        .expect("just appended sprite");
                    let DrawCmd::Sprite { paint, .. } = *last else {
                        unreachable!()
                    };
                    *last = DrawCmd::ExternalTexture {
                        bounds,
                        texture,
                        uv,
                        tint,
                        paint,
                    };
                }
            }
            DrawCmd::GlyphRun {
                source: glyphs,
                color,
                offset,
                stroke_width,
                tint_color_glyphs,
            } => {
                let glyphs = match glyphs {
                    GlyphRunSource::Text { start, count } => GlyphRunSource::Text {
                        start: start + glyph_offset,
                        count,
                    },
                    GlyphRunSource::PrivateText { start, count } => GlyphRunSource::PrivateText {
                        start: start + glyph_offset,
                        count,
                    },
                    GlyphRunSource::Icon { index, bounds } => {
                        let mapped = GlyphRunSource::Icon {
                            index: destination.icons().len() as u32,
                            bounds,
                        };
                        destination.push_icon(
                            source
                                .icons()
                                .get(index as usize)
                                .ok_or(HostError::InvalidDockDrawList)?,
                            bounds,
                            color,
                        );
                        *destination
                            .commands_mut()
                            .last_mut()
                            .expect("just appended icon") = DrawCmd::GlyphRun {
                            source: mapped,
                            color,
                            offset,
                            stroke_width,
                            tint_color_glyphs,
                        };
                        continue;
                    }
                };
                destination.push(DrawCmd::GlyphRun {
                    source: glyphs,
                    color,
                    offset,
                    stroke_width,
                    tint_color_glyphs,
                });
            }
            DrawCmd::CustomMaterial {
                bounds,
                material,
                payload,
                opacity,
                vertex_count,
            } => {
                destination.push_material(
                    bounds,
                    material,
                    source
                        .material_payload(payload)
                        .ok_or(HostError::InvalidDockDrawList)?,
                    opacity,
                    vertex_count,
                );
            }
            DrawCmd::PushClip(ClipShape::Polygon(id)) => destination.push_clip_polygon(
                source
                    .clip_polygon(id)
                    .ok_or(HostError::InvalidDockDrawList)?
                    .clone(),
            ),
            DrawCmd::PushTransform(id) => destination
                .push_transform(*source.transform(id).ok_or(HostError::InvalidDockDrawList)?),
            DrawCmd::PushLayer {
                opacity,
                blend_mode,
                bounds,
                color_matrix,
            } => {
                let color_matrix = color_matrix
                    .and_then(|id| source.color_matrix(id))
                    .map(|matrix| destination.push_color_matrix(*matrix));
                destination.push(DrawCmd::PushLayer {
                    opacity,
                    blend_mode,
                    bounds,
                    color_matrix,
                });
            }
            DrawCmd::PushClip(_)
            | DrawCmd::PopClip
            | DrawCmd::PopTransform
            | DrawCmd::PopLayer
            | DrawCmd::BackdropBlur { .. } => destination.push(command.clone()),
            DrawCmd::RenderSlot { id, bounds } => destination.push(DrawCmd::RenderSlot {
                id: place_slot(id),
                bounds,
            }),
            _ => return Err(HostError::InvalidDockDrawList),
        }
    }
    destination.push(DrawCmd::PopTransform);
    destination.push(DrawCmd::PopClip);
    Ok(())
}

#[cfg(all(test, feature = "backend-cpu"))]
#[test]
fn dock_composition_uses_the_content_origin_and_clip_at_native_scale() {
    use dockspace::{Axis, DockLayout, DockNode, DockPolicy, Dockspace, ItemId, LayoutDirection};
    use fret_core::{UiScalePolicy, UiScaleSnap};
    use fret_cpu::{CpuTarget, CpuUiRenderer};
    use fret_dockspace::{DockChromeState, StaticMetrics};
    use fret_render::DamageRegion;

    let surface = SurfaceId::new(1);
    let [scene, console, preview] = [1, 2, 3].map(ItemId::new);
    let layout = DockLayout::single(
        DockNode::equal_split(
            Axis::Horizontal,
            [DockNode::tabs([scene, preview]), DockNode::pane(console)],
        )
        .unwrap(),
    );
    let dock = Dockspace::from_layout(layout, DockPolicy::default()).unwrap();
    let size = [640, 480];
    let mapping = UiScalePolicy::ContainAspect {
        reference: [320.0, 180.0],
    }
    .resolve(
        size.map(|size| size as f32),
        2.0,
        1.0,
        UiScaleSnap::Continuous,
        Default::default(),
    );
    let [width, height] = mapping.logical_size();
    let bounds = LogicalRect::new(0.0, 0.0, width.into(), height.into()).unwrap();
    let mut text = TextLayoutCache::new();
    text.register_font_bytes(ttf_noto_sans::REGULAR);
    let mut titles = TabTextNodes::new();
    for (item, title) in [(scene, "Scene"), (console, "Console"), (preview, "Preview")] {
        titles.set_title(item, title);
    }
    let mut chrome = DockChromeState::new();
    let metrics = StaticMetrics::default();
    let solved = {
        let mut measurer =
            TabLabelMeasurer::new(&mut text, &mut titles, chrome_text_style(), mapping.scale());
        chrome
            .solve(
                &dock,
                surface,
                bounds,
                LayoutDirection::Ltr,
                &metrics,
                &mut measurer,
            )
            .unwrap()
    };
    let mut list = DrawList::new();
    list.set_font_scope(text.font_scope());
    let pane_ink = |item| {
        if item == scene {
            [33, 90, 118]
        } else {
            [56, 119, 93]
        }
    };
    compose_surface(&mut list, mapping, |list| {
        // An oversized background exercises the surface clip independently of pane clipping.
        list.push_quad(
            Rect::new(-40.0, -40.0, 400.0, 260.0),
            DockPalette::dark().chrome,
            Default::default(),
            1.0,
            QuadPaint::default(),
        );
        fret_dockspace::paint_surface(
            &solved,
            &mut Painter {
                list,
                text: &mut text,
                titles: &mut titles,
                strips: solved.strips(),
                scale: mapping.scale(),
                palette: DockPalette::dark(),
                pane: |pane: PanePlacement, list: &mut DrawList, _: &mut TextLayoutCache| {
                    let [red, green, blue] = pane_ink(pane.item);
                    let mut source = DrawList::new();
                    source.push_quad(
                        Rect::new(
                            0.0,
                            0.0,
                            pane.layout_bounds.width,
                            pane.layout_bounds.height,
                        ),
                        Color::from_srgb8(red, green, blue, 255),
                        Default::default(),
                        1.0,
                        QuadPaint::default(),
                    );
                    compose_pane(list, &source, pane, |id| id)
                },
            },
        )
    })
    .unwrap();
    let [width, height] = size;
    let stride = width as usize * 4;
    let mut pixels = vec![0; stride * height as usize];
    let mut renderer = CpuUiRenderer::new();
    renderer.set_clear_color(Color::from_srgb8(12, 16, 20, 255));
    renderer
        .render(
            &list,
            CpuTarget {
                pixels: &mut pixels,
                width,
                height,
                stride,
                format: Default::default(),
                scale_factor: mapping.scale(),
            },
            DamageRegion::FULL,
            &text,
        )
        .unwrap();
    let pixel = |x: u32, y: u32| {
        let i = y as usize * stride + x as usize * 4;
        &pixels[i..i + 4]
    };
    let content = mapping.physical_content_rect();
    assert_eq!(pixel(10, content.y as u32 - 1), [12, 16, 20, 255]);
    assert_eq!(
        pixel(10, (content.y + content.height) as u32),
        [12, 16, 20, 255]
    );
    assert_ne!(pixel(10, content.y as u32), [12, 16, 20, 255]);
    for &pane in solved.panes() {
        let point = [pane.layout_bounds.x + 20.0, pane.layout_bounds.y + 20.0];
        let [x, y] = mapping.physical_point(point);
        let [red, green, blue] = pane_ink(pane.item);
        assert_eq!(pixel(x as u32, y as u32), [red, green, blue, 255]);
    }
    if let Some(path) = std::env::var_os("FRET_DOCK_CAPTURE_RGBA") {
        std::fs::write(path, pixels).unwrap();
    }
}

#[cfg(all(test, feature = "backend-cpu"))]
#[test]
fn drop_guide_renders_five_way_directional_cues_in_dark_and_light() {
    use fret_cpu::{CpuTarget, CpuUiRenderer};
    use fret_render::DamageRegion;

    let size = [320_u32, 160_u32];
    let stride = size[0] as usize * 4;
    let mut pixels = vec![0_u8; stride * size[1] as usize];
    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    let mut titles = TabTextNodes::new();
    let strips = BTreeMap::new();

    // Left half: Dark theme backdrop + 5-way compass (Center active).
    // Right half: Light theme backdrop + 5-way compass (Right active, Bottom rejected).
    list.push_quad(
        Rect::new(0.0, 0.0, 160.0, 160.0),
        DockPalette::dark().chrome,
        Default::default(),
        1.0,
        QuadPaint::default(),
    );
    list.push_quad(
        Rect::new(160.0, 0.0, 160.0, 160.0),
        DockPalette::light().chrome,
        Default::default(),
        1.0,
        QuadPaint::default(),
    );

    let compass = |ox: f64, oy: f64| {
        [
            (
                DropZone::Top,
                LogicalRect::new(ox + 40.0, oy, 32.0, 32.0).unwrap(),
            ),
            (
                DropZone::Left,
                LogicalRect::new(ox, oy + 40.0, 32.0, 32.0).unwrap(),
            ),
            (
                DropZone::Center,
                LogicalRect::new(ox + 40.0, oy + 40.0, 32.0, 32.0).unwrap(),
            ),
            (
                DropZone::Right,
                LogicalRect::new(ox + 80.0, oy + 40.0, 32.0, 32.0).unwrap(),
            ),
            (
                DropZone::Bottom,
                LogicalRect::new(ox + 40.0, oy + 80.0, 32.0, 32.0).unwrap(),
            ),
        ]
    };

    for (palette, ox, active_dir, rejected_dir) in [
        (DockPalette::dark(), 24.0, DropZone::Center, None),
        (
            DockPalette::light(),
            184.0,
            DropZone::Right,
            Some(DropZone::Bottom),
        ),
    ] {
        let mut painter = Painter {
            list: &mut list,
            text: &mut text,
            titles: &mut titles,
            strips: &strips,
            scale: 1.0,
            palette,
            pane: |_: PanePlacement, _: &mut DrawList, _: &mut TextLayoutCache| {
                Ok::<(), HostError>(())
            },
        };
        for (zone, draw_bounds) in compass(ox, 24.0) {
            painter.paint_drop_guide_button(
                zone,
                draw_bounds,
                zone == active_dir,
                Some(zone) != rejected_dir,
            );
        }
    }

    let mut renderer = CpuUiRenderer::new();
    renderer
        .render(
            &list,
            CpuTarget {
                pixels: &mut pixels,
                width: size[0],
                height: size[1],
                stride,
                format: Default::default(),
                scale_factor: 1.0,
            },
            DamageRegion::FULL,
            &text,
        )
        .unwrap();

    // Sample interior left vs right pixels of Left vs Right buttons to prove directional cues render.
    let pixel = |x: u32, y: u32| -> [u8; 4] {
        let i = y as usize * stride + x as usize * 4;
        pixels[i..i + 4].try_into().unwrap()
    };
    assert_ne!(
        pixel(33, 80),
        pixel(47, 80),
        "Left compass button must paint left directional cue"
    );
    assert_ne!(
        pixel(127, 80),
        pixel(113, 80),
        "Right compass button must paint right directional cue"
    );
    assert_ne!(
        pixel(80, 33),
        pixel(80, 47),
        "Top compass button must paint top directional cue"
    );
    assert_ne!(
        pixel(80, 127),
        pixel(80, 113),
        "Bottom compass button must paint bottom directional cue"
    );
    assert!(pixel(165, 5)[0] > 200 && pixel(5, 5)[0] < 80);

    if let Some(path) = std::env::var_os("FRET_COMPASS_PNG") {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(file, size[0], size[1]);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&pixels).unwrap();
    }
}
