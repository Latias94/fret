use dockspace::geometry::LogicalRect;
use dockspace::host::{OwnedRootKind, SurfaceDisplayStep, SurfaceMetrics};
use dockspace::model::{SurfaceId, TabLabel};
use fret_core::text::TextLayoutCache;
use fret_dockspace::{DockPainter, FretSurfaceMeasurer, PanePlacement, TabTextNodes};
use fret_render::{
    ClipShape, Color, DrawCmd, DrawList, GlyphRunSource, Gradient, GradientView, QuadDecoration,
    QuadPaint, Rect, SurfaceMapping,
};

use super::super::{HostError, docking::chrome_text_style};

pub(super) struct Painter<'a, F> {
    pub(super) list: &'a mut DrawList,
    pub(super) text: &'a mut TextLayoutCache,
    pub(super) titles: &'a mut TabTextNodes,
    pub(super) scale: f32,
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

const CHROME: Color = Color::from_linear(0.035, 0.043, 0.053, 1.0);
const SELECTED: Color = Color::from_linear(0.069, 0.091, 0.116, 1.0);
const INK: Color = Color::from_linear(0.88, 0.91, 0.94, 1.0);
const PREVIEW: Color = Color::from_linear(0.065, 0.28, 0.66, 0.35);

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

    fn label(
        &mut self,
        key: dockspace::model::TabKey,
        label: TabLabel<'_>,
        bounds: LogicalRect,
        clip: LogicalRect,
    ) {
        let mut measurer = FretSurfaceMeasurer::new(
            self.text,
            self.titles,
            chrome_text_style(),
            self.scale,
            SurfaceMetrics::new(bounds),
        );
        let bounds = rect(bounds);
        let glyphs = measurer.glyphs_with_width(key, label, Some(bounds.width));
        self.list
            .push(DrawCmd::PushClip(ClipShape::rect(rect(clip))));
        self.list.push_glyph_run_at(
            glyphs,
            INK,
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
        self.list.push_icon(icon, bounds, INK);
    }
}

impl<F> DockPainter for Painter<'_, F>
where
    F: FnMut(PanePlacement, &mut DrawList, &mut TextLayoutCache) -> Result<(), HostError>,
{
    type Error = HostError;

    fn paint_step(
        &mut self,
        surface: SurfaceId,
        step: &SurfaceDisplayStep,
    ) -> Result<(), HostError> {
        use SurfaceDisplayStep::*;
        use dockspace::runtime::paint::TabStripControlKind;
        match step {
            Tabs(tabs) => self.fill(tabs.clip, CHROME),
            TabBar(bar) => self.fill(bar.bounds, CHROME),
            Tab(tab) => {
                if tab.selected {
                    self.fill(tab.visible_bounds, SELECTED);
                }
                self.label(
                    tab.key,
                    tab.label.as_borrowed(),
                    tab.text_layout_bounds,
                    tab.text_bounds,
                );
                if let Some(close) = tab.close_visual_bounds {
                    self.control(close, &CLOSE);
                }
            }
            Splitter(split) => self.fill(split.draw_bounds, CHROME),
            TabStripControl(control) => {
                self.fill(
                    control.bounds,
                    if control.menu_open { SELECTED } else { CHROME },
                );
                let icon = match control.kind {
                    TabStripControlKind::ScrollBackward => &LEFT,
                    TabStripControlKind::ScrollForward => &RIGHT,
                    _ => &MENU,
                };
                self.control(control.bounds, icon);
            }
            ContainedControls { frame, .. } => {
                self.fill(
                    frame.title_bounds,
                    if frame.is_frontmost { SELECTED } else { CHROME },
                );
                if let Some(close) = frame.close_bounds {
                    self.control(close, &CLOSE);
                }
            }
            RootBegin { root, paint } if !paint.is_source_gap() => {
                if let OwnedRootKind::Contained(frame) = &root.kind {
                    self.fill(frame.outer_bounds, CHROME);
                }
            }
            PresentationMenuAnchor(anchor) => self.control(anchor.bounds, &MENU),
            PopupMenu(menu) => {
                self.fill(menu.bounds, CHROME);
                for row in &menu.rows {
                    if let Some(clip) = row.interaction_bounds {
                        if row.selected || row.focused {
                            self.fill(clip, SELECTED);
                        }
                        self.label(row.key, row.label.as_borrowed(), row.bounds, clip);
                    }
                }
            }
            DragPreview(preview) if !preview.is_layout_projected => {
                if let Some((owner, bounds)) = preview.logical_rect()
                    && owner == surface
                {
                    self.fill(bounds, PREVIEW);
                }
            }
            ContainedTransformPreview(preview) if !preview.is_layout_projected => {
                self.fill(preview.rect, PREVIEW)
            }
            DropGuide(guide) => {
                for target in guide.active_targets() {
                    self.fill(
                        target.draw_bounds,
                        if target.is_active { INK } else { SELECTED },
                    );
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn paint_pane(&mut self, placement: PanePlacement) -> Result<(), HostError> {
        (self.pane)(placement, self.list, self.text)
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
            | DrawCmd::BackdropBlur { .. }
            | DrawCmd::RenderSlot { .. } => destination.push(command.clone()),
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
    use dockspace::{
        host::{LogicalHost, LogicalPaintOutcome},
        model::{DockspaceAxis, DockspaceLayout, DockspaceNode, ItemId},
        policy::DockPolicy,
        runtime::paint::SurfacePresentationResult,
    };
    use fret_core::{UiScalePolicy, UiScaleSnap};
    use fret_cpu::{CpuTarget, CpuUiRenderer};
    use fret_render::DamageRegion;

    let surface = SurfaceId::new(1);
    let [scene, console, preview] = [1, 2, 3].map(ItemId::new);
    let layout = DockspaceLayout::single(
        DockspaceNode::equal_split(
            DockspaceAxis::Horizontal,
            [
                DockspaceNode::tabs([scene, preview]),
                DockspaceNode::pane(console),
            ],
        )
        .unwrap(),
    )
    .unwrap();
    let mut host = LogicalHost::from_layout(layout, DockPolicy::default()).unwrap();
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
    let mut metrics =
        SurfaceMetrics::new(LogicalRect::new(0.0, 0.0, width.into(), height.into()).unwrap());
    let LogicalPaintOutcome::Ready {
        payload,
        presentation,
        ..
    } = host.paint_display_list(surface, &mut metrics).unwrap()
    else {
        panic!("dock layout should be ready to compose");
    };
    let mut text = TextLayoutCache::new();
    text.register_font_bytes(ttf_noto_sans::REGULAR);
    let mut titles = TabTextNodes::new();
    for (item, title) in [(scene, "Scene"), (console, "Console"), (preview, "Preview")] {
        titles.set_title(item, title);
    }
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
            CHROME,
            Default::default(),
            1.0,
            QuadPaint::default(),
        );
        fret_dockspace::paint_display_list(
            &payload,
            &mut Painter {
                list,
                text: &mut text,
                titles: &mut titles,
                scale: mapping.scale(),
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
                    compose_pane(list, &source, pane)
                },
            },
        )
    })
    .unwrap();
    host.finish_presentation(presentation, SurfacePresentationResult::Presented)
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
    for pane in payload.panes() {
        let pane = PanePlacement::from_owned(surface, pane);
        let point = [pane.layout_bounds.x + 20.0, pane.layout_bounds.y + 20.0];
        let [x, y] = mapping.physical_point(point);
        let [red, green, blue] = pane_ink(pane.item);
        assert_eq!(pixel(x as u32, y as u32), [red, green, blue, 255]);
    }
    if let Some(path) = std::env::var_os("FRET_DOCK_CAPTURE_RGBA") {
        std::fs::write(path, pixels).unwrap();
    }
}
