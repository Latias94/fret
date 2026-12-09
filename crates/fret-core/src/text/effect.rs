use std::{f64::consts::TAU, time::Duration};

use fret_render::Color;

use super::{ResolvedTextStyle, TextPresentation};
use crate::{DirtyFlags, NodeId, NodeKind, UiTree};

/// Units used to locate a modifier in logical reading order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TextModifierUnit {
    /// Extended grapheme clusters. A ligature samples its leading cluster.
    #[default]
    Char,
    /// Unicode words in logical reading order.
    Word,
    /// Lines after wrapping, including explicit line breaks.
    Line,
}

/// Reveals the selected interval without changing shaping, wrapping, or semantics.
/// Positions are normalized to the text extent in the selected unit. `falloff` is the
/// width of the alpha ramp in that same space. Units outside `[start, end]` are unaffected.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextModifierRange {
    /// Starting position of the affected interval in normalized text coordinates.
    pub start: f32,
    /// Ending position of the affected interval in normalized text coordinates.
    pub end: f32,
    /// Width of the fading edge in the same normalized coordinate space.
    pub falloff: f32,
    /// Reveal progress, from fully hidden at zero to fully visible at one.
    pub progress: f32,
    /// Unit used to locate glyphs within the normalized interval.
    pub unit: TextModifierUnit,
}

impl TextModifierRange {
    pub(super) fn alpha(self, position: f32) -> f32 {
        let Self {
            start,
            end,
            falloff,
            progress,
            ..
        } = self;
        if ![start, end, falloff, progress, position]
            .into_iter()
            .all(f32::is_finite)
            || end <= start
            || position < start
            || position > end
            || progress >= 1.0
        {
            return 1.0;
        }
        if progress <= 0.0 {
            return 0.0;
        }
        let front = start + (end - start + falloff.max(0.0)) * progress;
        if falloff <= 0.0 {
            if position <= front { 1.0 } else { 0.0 }
        } else {
            ((front - position) / falloff).clamp(0.0, 1.0)
        }
    }
}

/// A paint-only effect sampled at deterministic caller-driven time.
/// Displacements are in logical pixels. Wave and rainbow frequencies are cycles per glyph.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TextEffect {
    /// Vertically oscillates glyphs with a phase that varies across the run.
    Wave {
        /// Maximum vertical displacement in logical pixels.
        amplitude: f32,
        /// Phase change in cycles per glyph.
        frequency: f32,
        /// Motion rate in cycles per second.
        speed: f32,
    },
    /// Oscillates glyphs on both axes, using a faster oscillation vertically.
    Shake {
        /// Maximum displacement per axis in logical pixels.
        amplitude: f32,
        /// Phase change in cycles per glyph for the horizontal component.
        frequency: f32,
        /// Horizontal oscillation rate in cycles per second.
        speed: f32,
    },
    /// Oscillates the opacity of the entire run.
    Pulse {
        /// Lowest opacity multiplier, clamped to `0..=1`.
        min_alpha: f32,
        /// Pulse rate in cycles per second.
        speed: f32,
    },
    /// A repeating fade-in sweep. Speed is glyphs per second, and `span_chars` controls its ramp.
    Fade {
        /// Travel in glyphs per second. Negative values reverse the sweep.
        speed: f32,
        /// Positive width of the alpha ramp in glyphs.
        span_chars: f32,
    },
    /// Cycles glyph ink through the hue wheel while preserving its alpha.
    Rainbow {
        /// Time-dependent hue shift in cycles per second.
        speed: f32,
        /// Hue shift between glyphs in cycles per glyph.
        frequency: f32,
    },
    /// Picks deterministic pseudo-random offsets at discrete time steps.
    Jitter {
        /// Maximum displacement per axis in logical pixels.
        amplitude: f32,
        /// Number of new offset samples per second.
        rate_hz: f32,
    },
}

impl TextEffect {
    fn valid(self) -> bool {
        match self {
            Self::Wave {
                amplitude,
                frequency,
                speed,
            }
            | Self::Shake {
                amplitude,
                frequency,
                speed,
            } => amplitude.is_finite() && frequency.is_finite() && speed.is_finite(),
            Self::Pulse { min_alpha, speed } => min_alpha.is_finite() && speed.is_finite(),
            Self::Fade { speed, span_chars } => {
                speed.is_finite() && span_chars.is_finite() && span_chars > 0.0
            }
            Self::Rainbow { speed, frequency } => speed.is_finite() && frequency.is_finite(),
            Self::Jitter { amplitude, rate_hz } => {
                amplitude.is_finite() && rate_hz.is_finite() && rate_hz >= 0.0
            }
        }
    }

    fn animated(self) -> bool {
        self.valid()
            && match self {
                Self::Wave {
                    amplitude, speed, ..
                }
                | Self::Shake {
                    amplitude, speed, ..
                } => amplitude != 0.0 && speed != 0.0,
                Self::Pulse { min_alpha, speed } => min_alpha < 1.0 && speed != 0.0,
                Self::Fade { speed, .. } | Self::Rainbow { speed, .. } => speed != 0.0,
                Self::Jitter { amplitude, rate_hz } => amplitude != 0.0 && rate_hz > 0.0,
            }
    }

    pub(super) fn displacement(self) -> f32 {
        match self {
            Self::Wave { amplitude, .. }
            | Self::Shake { amplitude, .. }
            | Self::Jitter { amplitude, .. }
                if amplitude.is_finite() =>
            {
                amplitude.abs()
            }
            _ => 0.0,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct EffectSample {
    pub(super) effect: TextEffect,
    seconds: f64,
}

impl EffectSample {
    pub(super) fn new(effect: TextEffect, time: Duration) -> Option<Self> {
        effect.valid().then_some(Self {
            effect,
            seconds: time.as_secs_f64(),
        })
    }

    pub(super) fn offset(self, index: usize) -> [f32; 2] {
        match self.effect {
            TextEffect::Wave {
                amplitude,
                frequency,
                speed,
            } => {
                let phase = self.phase(index, speed, frequency);
                [0.0, amplitude * (phase * TAU).sin() as f32]
            }
            TextEffect::Shake {
                amplitude,
                frequency,
                speed,
            } => {
                let phase = self.phase(index, speed, frequency) * TAU;
                [
                    amplitude * phase.sin() as f32,
                    amplitude * (phase * 2.0).cos() as f32,
                ]
            }
            TextEffect::Jitter { amplitude, rate_hz } => {
                let step = (self.seconds * f64::from(rate_hz)).floor() as u64;
                let sample = jitter_hash(index as u64, step);
                [sample as u32, (sample >> 32) as u32]
                    .map(|bits| amplitude * ((bits >> 8) as f32 / 8_388_608.0 - 1.0))
            }
            _ => [0.0; 2],
        }
    }

    pub(super) fn ink(self, index: usize, count: usize, fill: Color) -> (Color, f32) {
        match self.effect {
            TextEffect::Pulse { min_alpha, speed } => {
                let phase = self.phase(0, speed, 0.0) * TAU;
                let min_alpha = min_alpha.clamp(0.0, 1.0);
                (
                    fill,
                    min_alpha + (1.0 - min_alpha) * (0.5 + 0.5 * phase.cos() as f32),
                )
            }
            TextEffect::Fade { speed, span_chars } if speed != 0.0 => {
                let span = f64::from(span_chars);
                let period = count as f64 + span;
                let elapsed = self.seconds * f64::from(speed.abs());
                let travel = if elapsed.is_finite() && period.is_finite() && period > 0.0 {
                    elapsed.rem_euclid(period)
                } else {
                    0.0
                };
                let distance = if speed < 0.0 {
                    count.saturating_sub(1).saturating_sub(index)
                } else {
                    index
                };
                (
                    fill,
                    ((travel - distance as f64) / span).clamp(0.0, 1.0) as f32,
                )
            }
            TextEffect::Rainbow { speed, frequency } => {
                let hue = self.phase(index, speed, frequency) as f32;
                let [red, green, blue] = [0.0, 4.0, 2.0]
                    .map(|shift| (((hue * 6.0 + shift) % 6.0 - 3.0).abs() - 1.0).clamp(0.0, 1.0));
                (Color::from_srgb(red, green, blue, fill.a), 1.0)
            }
            _ => (fill, 1.0),
        }
    }

    pub(super) fn run_ink(
        self,
        range: &std::ops::Range<usize>,
        count: usize,
        fill: Color,
    ) -> (Color, f32) {
        match self.effect {
            TextEffect::Fade { speed, .. } => {
                let leading = if speed < 0.0 {
                    range.end.saturating_sub(1)
                } else {
                    range.start
                };
                self.ink(leading, count, fill)
            }
            TextEffect::Rainbow { .. } => {
                let [red, green, blue, _] = self.ink(range.start, count, fill).0.to_array();
                (
                    Color::from_linear(red.max(0.25), green.max(0.25), blue.max(0.25), fill.a),
                    1.0,
                )
            }
            _ => self.ink(range.start, count, fill),
        }
    }

    fn phase(self, index: usize, speed: f32, frequency: f32) -> f64 {
        let raw = self.seconds * f64::from(speed) + index as f64 * f64::from(frequency);
        if raw.is_finite() {
            raw.rem_euclid(1.0)
        } else {
            0.0
        }
    }
}

fn jitter_hash(index: u64, step: u64) -> u64 {
    let bits = index.wrapping_mul(0x9e37_79b9_7f4a_7c15).wrapping_add(step);
    let bits = (bits ^ (bits >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let bits = (bits ^ (bits >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    bits ^ (bits >> 31)
}

impl UiTree {
    /// Updates a paint-only range without touching text geometry or animation scheduling.
    pub fn set_text_modifier_range(
        &mut self,
        id: NodeId,
        modifier: Option<TextModifierRange>,
    ) -> bool {
        if self.kind(id).and_then(NodeKind::text_content).is_none()
            || self
                .text_style(id)
                .and_then(|style| style.text_modifier_range)
                == modifier
        {
            return false;
        }
        self.text_styles
            .entry(id)
            .expect("live text node")
            .or_default()
            .text_modifier_range = modifier;
        self.mark_dirty(id, DirtyFlags::PAINT);
        true
    }

    pub(crate) fn has_text_effect_work(&self) -> bool {
        !self.reduced_motion()
            && self
                .text_effect_nodes
                .iter()
                .any(|&id| self.text_effect_visible(id, true))
    }

    pub(crate) fn invalidate_visible_text_effects(&mut self, animated_only: bool) -> bool {
        let nodes = std::mem::take(&mut self.text_effect_nodes);
        let mut changed = false;
        for &id in &nodes {
            if self.text_effect_visible(id, animated_only) {
                self.mark_dirty(id, DirtyFlags::PAINT);
                changed = true;
            }
        }
        self.text_effect_nodes = nodes;
        changed
    }

    pub(crate) fn text_effect_visible(&self, id: NodeId, animated_only: bool) -> bool {
        let Some(effect) = self.text_style(id).and_then(|style| style.text_effect) else {
            return false;
        };
        if (animated_only && !effect.animated()) || !self.has_painted_text_branch(id) {
            return false;
        }
        let Some(content) = self.kind(id).and_then(NodeKind::text_content) else {
            return false;
        };
        let (text, rich) = match content {
            super::TextContent::Plain(text) => (text, None),
            super::TextContent::Rich(rich) => (rich.text.as_str(), Some(rich)),
        };
        let Some(bounds) = self.bounds(id) else {
            return false;
        };
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return false;
        }
        let style = self.text_layout_inputs(id).1;
        let presentation = self.text_presentation(id);
        let limit = presentation
            .reveal_allowed()
            .then(|| style.reveal_limit(text))
            .flatten();
        let has_ink = if let Some(hint) =
            TextPresentation::placeholder(self.text_edit(id), self.authored_semantics(id))
        {
            !hint.trim().is_empty()
                && visible_ink(
                    style,
                    style
                        .placeholder_color
                        .unwrap_or(self.styles.visual[id].text_color),
                )
        } else {
            !text[..limit.unwrap_or(text.len())].trim().is_empty()
                && (visible_ink(style, self.styles.visual[id].text_color)
                    || rich.is_some_and(|rich| {
                        rich.spans
                            .iter()
                            .any(|span| span.color.is_some_and(|color| color.a > 0.0))
                    }))
        };
        has_ink
            && self
                .placement_viewport(self.interaction_root(id))
                .is_some_and(|viewport| self.visible_anchor_rect(id, bounds, viewport).is_some())
    }

    pub(super) fn has_painted_text_branch(&self, id: NodeId) -> bool {
        self.surface_ancestors(id).all(|node| {
            self.eligibility(node).is_painted() && self.styles.flags[node].opacity > 0.0
        })
    }

    pub(super) fn glyph_effect(&self, style: ResolvedTextStyle<'_>) -> Option<EffectSample> {
        if self.reduced_motion() {
            return None;
        }
        EffectSample::new(style.text_effect?, self.motion.text_effect_time)
    }
}

fn visible_ink(style: ResolvedTextStyle<'_>, color: Color) -> bool {
    color.a > 0.0
        || style.shadow.is_some_and(|shadow| shadow.color.a > 0.0)
        || style
            .stroke
            .is_some_and(|stroke| stroke.color.a > 0.0 && stroke.width > 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UiValue;
    use crate::text::TextStyle;

    #[test]
    fn text_effect_reverse_fade_and_extreme_time_stay_finite_without_underflow() {
        let white = Color::from_srgb(1.0, 1.0, 1.0, 1.0);
        let reverse_fade = EffectSample::new(
            TextEffect::Fade {
                speed: -8.0,
                span_chars: 2.0,
            },
            Duration::from_secs(1),
        )
        .unwrap();
        let (color, alpha) = reverse_fade.ink(5, 0, white);
        assert!(color.a.is_finite() && alpha.is_finite());
        let (color, alpha) = reverse_fade.run_ink(&(0..0), 0, white);
        assert!(color.a.is_finite() && alpha.is_finite());

        let rainbow = EffectSample::new(
            TextEffect::Rainbow {
                speed: f32::MAX,
                frequency: 0.25,
            },
            Duration::MAX,
        )
        .unwrap();
        let (color, alpha) = rainbow.ink(0, 4, white);
        assert!(color.to_array().into_iter().all(f32::is_finite));
        assert!(alpha.is_finite());

        let wave = EffectSample::new(
            TextEffect::Wave {
                amplitude: 4.0,
                frequency: 0.2,
                speed: f32::MAX,
            },
            Duration::MAX,
        )
        .unwrap();
        assert!(wave.offset(0).into_iter().all(f32::is_finite));
    }

    #[test]
    fn visible_chars_and_max_lines_accept_u64_and_clear_on_null() {
        let mut style = TextStyle::default();
        assert!(style.apply_property("visible-chars", &UiValue::U64(12)));
        assert_eq!(style.visible_chars, Some(12));
        assert!(!style.apply_property("visible-chars", &UiValue::U64(u64::MAX)));
        assert!(style.apply_property("visible-chars", &UiValue::Null));
        assert_eq!(style.visible_chars, None);

        assert!(style.apply_property("max-lines", &UiValue::U64(3)));
        assert_eq!(style.max_lines.map(std::num::NonZeroU32::get), Some(3));
        assert!(!style.apply_property("max-lines", &UiValue::U64(0)));
        assert!(!style.apply_property("max-lines", &UiValue::U64(u64::MAX)));
        assert!(style.apply_property("max-lines", &UiValue::Null));
        assert_eq!(style.max_lines, None);
    }
}
