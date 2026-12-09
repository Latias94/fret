use fret_render::{Color, DrawList, Rect};
use serde::Serialize;

use super::{Measurements, OracleFinding, OracleVerdict, valid_bounds};

const INK: Color = Color::from_linear(1.0, 0.0, 0.0, 1.0);
const BADGE: Color = Color::from_linear(0.45, 0.0, 0.0, 1.0);
const GLYPH_SCALE: u32 = 2;
const BADGE_HEIGHT: u32 = 14;
const GLYPHS: [[u8; 5]; 11] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
    [0b101, 0b111, 0b101, 0b111, 0b101],
];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OverlayMark {
    pub id: String,
    pub rule_id: String,
    pub node_key: Option<String>,
    /// Zero-based index into the exact findings array used to draw this overlay.
    pub finding: usize,
    pub bounds: Option<Rect>,
    /// Outline position and size in physical image pixels.
    pub pixel_box: [u32; 4],
    /// Label position and size in physical image pixels.
    pub badge_box: [u32; 4],
}

/// Numbers violations in report order and pins offscreen violations to the closest image edge.
pub fn overlay_marks(findings: &[OracleFinding], size: [u32; 2], scale: f32) -> Vec<OverlayMark> {
    if size.contains(&0) || !scale.is_finite() || scale <= 0.0 {
        return Vec::new();
    }
    let mut marks: Vec<OverlayMark> = Vec::new();
    for (index, finding) in findings.iter().enumerate() {
        if finding.verdict != OracleVerdict::Fail {
            continue;
        }
        let bounds = match &finding.measurements {
            Measurements::Geometry { bounds, .. } => finding.visual_bounds.or(*bounds),
            Measurements::Focus { visible_bounds, .. } => visible_bounds.or(finding.visual_bounds),
            Measurements::Text { .. }
            | Measurements::Contrast { .. }
            | Measurements::ConcentricRadius { .. }
            | Measurements::GlyphCoverage { .. }
            | Measurements::GlyphDescender { .. } => finding.visual_bounds,
            Measurements::TextScalePair {
                new_overlap: Some(bounds),
                ..
            } => Some(*bounds),
            _ => continue,
        }
        .filter(|bounds| valid_bounds(*bounds));
        let pixel_box = bounds.map_or([0, 0, size[0], size[1]], |bounds| {
            let axis = |start: f32, span: f32, limit: u32| {
                let min_extent = 3.min(limit);
                let first = ((start * scale).floor() as u32).min(limit - min_extent);
                let last =
                    (((start + span) * scale).ceil() as u32).clamp(first + min_extent, limit);
                (first, last - first)
            };
            let (left, width) = axis(bounds.x, bounds.width, size[0]);
            let (top, height) = axis(bounds.y, bounds.height, size[1]);
            [left, top, width, height]
        });
        let id = format!("#{}", marks.len() + 1);
        let badge_box = place_badge(&marks, pixel_box, size, id.len() as u32);
        marks.push(OverlayMark {
            id,
            rule_id: finding.rule_id.clone(),
            node_key: finding.node_key.clone(),
            finding: index,
            bounds,
            pixel_box,
            badge_box,
        });
    }
    marks
}

fn place_badge(
    marks: &[OverlayMark],
    [left, top, outline_width, outline_height]: [u32; 4],
    size: [u32; 2],
    chars: u32,
) -> [u32; 4] {
    let width = (chars * 4 * GLYPH_SCALE + 2).min(size[0]);
    let height = BADGE_HEIGHT.min(size[1]);
    let at = |x: u32, y: u32| {
        [
            x.min(size[0] - width),
            y.min(size[1] - height),
            width,
            height,
        ]
    };
    let free = |spot: &[u32; 4]| {
        marks.iter().all(|mark| {
            let [x, y, w, h] = mark.badge_box;
            spot[0] + spot[2] <= x || x + w <= spot[0] || spot[1] + spot[3] <= y || y + h <= spot[1]
        })
    };
    let above = at(left, top.saturating_sub(height));
    [
        above,
        at(left + outline_width, top),
        at(left, top + outline_height),
        at(left.saturating_sub(width), top),
    ]
    .into_iter()
    .chain(
        (0..=size[1] - height)
            .step_by(BADGE_HEIGHT as usize)
            .map(|row| at(left, row)),
    )
    .find(free)
    .unwrap_or(above)
}

/// Appends pixel-aligned quads to the public draw list. The CPU presenter paints them in
/// its normal pass without text shaping, glyph uploads, or another full-surface copy.
pub fn append_overlay(list: &mut DrawList, marks: &[OverlayMark], scale: f32) {
    if !scale.is_finite() || scale <= 0.0 {
        return;
    }
    let mut quad = |[left, top, width, height]: [u32; 4], color| {
        if width > 0 && height > 0 {
            list.push_quad(
                Rect::new(
                    left as f32 / scale,
                    top as f32 / scale,
                    width as f32 / scale,
                    height as f32 / scale,
                ),
                color,
                Default::default(),
                1.0,
                Default::default(),
            );
        }
    };
    for mark in marks {
        let [left, top, width, height] = mark.pixel_box;
        let thickness = 2.min(width).min(height);
        quad([left, top, width, thickness], INK);
        quad([left, top + height - thickness, width, thickness], INK);
        quad([left, top, thickness, height], INK);
        quad([left + width - thickness, top, thickness, height], INK);
    }
    for mark in marks {
        let [left, top, width, height] = mark.badge_box;
        quad(mark.badge_box, BADGE);
        for (column, glyph) in mark.id.bytes().enumerate() {
            let glyph = match glyph {
                b'#' => 10,
                b'0'..=b'9' => usize::from(glyph - b'0'),
                _ => continue,
            };
            let x_offset = 2 + (column as u32 * 4 * GLYPH_SCALE);
            for (row, pattern) in GLYPHS[glyph].into_iter().enumerate() {
                let mut col = 0;
                let dy = 2 + row as u32 * GLYPH_SCALE;
                while col < 3 {
                    let start = col;
                    while col < 3 && pattern & (0b100 >> col) != 0 {
                        col += 1;
                    }
                    if start == col {
                        col += 1;
                        continue;
                    }
                    let dx = x_offset + start * GLYPH_SCALE;
                    quad(
                        [
                            left + dx,
                            top + dy,
                            ((col - start) * GLYPH_SCALE).min(width.saturating_sub(dx)),
                            GLYPH_SCALE.min(height.saturating_sub(dy)),
                        ],
                        Color::WHITE,
                    );
                }
            }
        }
    }
}
