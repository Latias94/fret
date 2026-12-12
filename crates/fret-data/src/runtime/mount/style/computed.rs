//! Converts VM lengths to node-owned core lengths and caches sized styles.

use super::super::{BundleError, tree_error, vm};
use crate::UiValue;
use fret_core::{
    NodeId, NodeStyle,
    layout::{DisplayMode, Length, ViewportMetrics},
};

#[derive(Clone, Copy)]
pub(in crate::runtime::mount) struct PixelUnits {
    pub(in crate::runtime::mount) density: f32,
    pub(in crate::runtime::mount) view: ViewportMetrics,
    pub(in crate::runtime::mount) percent_basis: f32,
}

impl PixelUnits {
    pub(in crate::runtime::mount) fn pixels(self, length: vm::LengthValue) -> Option<f32> {
        use vm::LengthUnit::*;
        if let Some(Length::Px(px)) = length.to_core(self.density) {
            return Some(px);
        }
        let [w, h] = self.view.size;
        let pixels = length
            .terms()
            .map(|(unit, coefficient)| {
                let factor = match unit {
                    Px => 1.0,
                    Dp => self.density,
                    Rem => self.view.root_font_size,
                    Percent => self.percent_basis / 100.0,
                    Vw => w / 100.0,
                    Vh => h / 100.0,
                    Vmin => w.min(h) / 100.0,
                    Vmax => w.max(h) / 100.0,
                };
                f64::from(coefficient) * f64::from(factor)
            })
            .sum::<f64>() as f32;
        pixels.is_finite().then_some(pixels)
    }

    pub(in crate::runtime::mount) fn for_font(mut self) -> Self {
        self.percent_basis = self.view.root_font_size;
        self
    }

    pub(in crate::runtime::mount) fn core_pixels(self, length: Length) -> Option<f32> {
        let [w, h] = self.view.size;
        let px = match length {
            Length::Px(n) => n,
            Length::Rem(n) => n * self.view.root_font_size,
            Length::Percent(n) => n * self.percent_basis / 100.0,
            Length::Vw(n) => n * w / 100.0,
            Length::Vh(n) => n * h / 100.0,
            Length::Vmin(n) => n * w.min(h) / 100.0,
            Length::Vmax(n) => n * w.max(h) / 100.0,
            _ => return None,
        };
        px.is_finite().then_some(px)
    }
}

pub(super) fn computed_length(
    style: &mut NodeStyle,
    value: vm::LengthValue,
    density: f32,
) -> Option<Length> {
    use std::io::Write as _;
    use vm::LengthUnit as U;
    if let Some(length) = value.to_core(density) {
        return Some(length);
    }
    let mut buffer = [0; 512];
    let mut text = std::io::Cursor::new(&mut buffer[..]);
    text.write_all(b"calc(0px").ok()?;
    for (unit, n) in value.terms() {
        let (suffix, n) = match unit {
            U::Px => ("px", n),
            U::Dp => ("px", n * density),
            U::Rem => ("rem", n),
            U::Percent => ("%", n),
            U::Vw => ("vw", n),
            U::Vh => ("vh", n),
            U::Vmin => ("vmin", n),
            U::Vmax => ("vmax", n),
        };
        if !n.is_finite() {
            return None;
        }
        write!(
            &mut text,
            " {} {}{suffix}",
            if n < 0.0 { '-' } else { '+' },
            n.abs()
        )
        .ok()?;
    }
    text.write_all(b")").ok()?;
    let len = text.position() as usize;
    style.calc_length(std::str::from_utf8(&buffer[..len]).ok()?)
}

#[derive(Default, PartialEq)]
pub(super) struct ComputedLengths {
    axes: [Option<vm::SizeValue>; 2],
    offsets: [Option<vm::LengthValue>; 2],
}

pub(in crate::runtime::mount) type ComputedStyles = rustc_hash::FxHashMap<NodeId, ComputedStyle>;

pub(in crate::runtime::mount) struct ComputedStyle {
    lengths: ComputedLengths,
    style: NodeStyle,
    density: f32,
}

impl ComputedLengths {
    pub(super) fn project_axes(
        &mut self,
        style: &mut NodeStyle,
        [width, height]: [bool; 2],
        value: vm::ValueRef<'_>,
        density: f32,
    ) {
        let input = axis_input(value);
        let (axis, mixed) = simple_sizing(value, density);
        let deferred = input.filter(|_| mixed);
        if width {
            self.axes[0] = deferred;
            style.w = axis;
        }
        if height {
            self.axes[1] = deferred;
            style.h = axis;
        }
    }

    pub(super) fn project_offset(
        &mut self,
        style: &mut NodeStyle,
        index: usize,
        value: vm::ValueRef<'_>,
        density: f32,
    ) {
        let input = value.as_length();
        let length = input.and_then(|value| value.to_core(density));
        self.offsets[index] = input.filter(|_| length.is_none());
        if index == 0 {
            style.offset_x = length;
        } else {
            style.offset_y = length;
        }
    }

    pub(super) fn resolve_style(&self, style: NodeStyle, density: f32) -> NodeStyle {
        if *self == Self::default() {
            return style;
        }
        let mut resolved = style;
        for (index, size) in self.axes.into_iter().enumerate() {
            if let Some(size) = size {
                let axis = sizing(size, |length| {
                    computed_length(&mut resolved, length, density)
                });
                if index == 0 {
                    resolved.w = axis;
                } else {
                    resolved.h = axis;
                }
            }
        }
        for (index, length) in self.offsets.into_iter().enumerate() {
            if let Some(length) = length {
                let offset = computed_length(&mut resolved, length, density);
                if index == 0 {
                    resolved.offset_x = offset;
                } else {
                    resolved.offset_y = offset;
                }
            }
        }
        resolved
    }

    pub(super) fn publish(
        self,
        mut style: NodeStyle,
        density: f32,
        previous_display: Option<DisplayMode>,
        current_display: Option<fret_core::layout::Display>,
        node: &mut fret_core::NodeMut<'_>,
        cache: &mut ComputedStyles,
    ) -> Result<(), BundleError> {
        if self == Self::default() {
            cache.remove(&node.id());
            if previous_display == Some(style.display_mode)
                && style.display_mode != DisplayMode::None
                && current_display == Some(fret_core::layout::Display::None)
            {
                style.display = fret_core::layout::Display::None;
            }
            return node.set_style(style).map_err(tree_error);
        }
        if let Some(old) = cache.get_mut(&node.id())
            && old.lengths == self
            && old.density == density
            && update_computed_paint(&mut old.style, &style, node)?
        {
            return Ok(());
        }

        // The core style owns its calc table. Keep the evaluated operands so that
        // paint-only updates never need to reconstruct that table.
        let resolved = self.resolve_style(style.clone(), density);
        node.set_style(resolved).map_err(tree_error)?;
        cache.insert(
            node.id(),
            ComputedStyle {
                lengths: self,
                style,
                density,
            },
        );
        Ok(())
    }
}

fn update_computed_paint(
    old: &mut NodeStyle,
    next: &NodeStyle,
    node: &mut fret_core::NodeMut<'_>,
) -> Result<bool, BundleError> {
    let opacity = std::mem::replace(&mut old.opacity, next.opacity);
    let background = std::mem::replace(&mut old.background, next.background);
    let text_color = std::mem::replace(&mut old.text_color, next.text_color);
    let border_color = std::mem::replace(&mut old.border_color, next.border_color);
    if *old != *next {
        old.opacity = opacity;
        old.background = background;
        old.text_color = text_color;
        old.border_color = border_color;
        return Ok(false);
    }
    if opacity != next.opacity {
        node.set_opacity(next.opacity).map_err(tree_error)?;
    }
    if background != next.background {
        node.set_background(next.background).map_err(tree_error)?;
    }
    if text_color != next.text_color {
        node.set_text_color(next.text_color).map_err(tree_error)?;
    }
    if border_color != next.border_color {
        let _ = node.apply_property("border-color", &UiValue::Color(next.border_color));
    }
    Ok(true)
}

pub(super) fn axis(
    style: &mut NodeStyle,
    value: vm::ValueRef<'_>,
    density: f32,
) -> Option<fret_core::layout::AxisSizing> {
    sizing(axis_input(value)?, |length| {
        computed_length(style, length, density)
    })
}

pub(super) fn simple_sizing(
    value: vm::ValueRef<'_>,
    density: f32,
) -> (Option<fret_core::layout::AxisSizing>, bool) {
    let mut mixed = false;
    let axis = axis_input(value).and_then(|input| {
        sizing(input, |value| {
            let length = value.to_core(density);
            mixed |= length.is_none();
            length
        })
    });
    (axis.filter(|_| !mixed), mixed)
}

fn axis_input(value: vm::ValueRef<'_>) -> Option<vm::SizeValue> {
    value
        .as_length()
        .map(|value| vm::SizeValue::Simple(vm::SizeAtom::Length(value)))
        .or_else(|| value.as_size())
}

fn sizing(
    value: vm::SizeValue,
    mut resolve: impl FnMut(vm::LengthValue) -> Option<Length>,
) -> Option<fret_core::layout::AxisSizing> {
    use fret_core::layout::AxisSizing as A;
    use vm::{SizeAtom as S, SizeValue};
    let mut size = |length| match resolve(length)? {
        Length::Percent(n) => Some(A::Percent(n)),
        calc @ Length::Calc(_) => Some(A::Calc(calc)),
        length => Some(A::Fixed(length)),
    };
    match value {
        SizeValue::Simple(atom) => match atom {
            S::Auto => Some(A::Auto),
            S::Fit => Some(A::Fit),
            S::Fr(n) => Some(A::Fr(n)),
            S::SplitLead => Some(A::SplitLead),
            S::Length(length) => size(length),
            S::FlexFit(n) => Some(A::FlexFit(n)),
            S::Unbounded => None,
        },
        SizeValue::Clamp {
            min,
            preferred,
            max,
        } => {
            let mut length = |v| match v {
                S::Length(length) => resolve(length),
                _ => None,
            };
            let min = length(min)?;
            match preferred {
                S::Fr(fr) => Some(A::ClampFr {
                    min,
                    fr,
                    max: length(max),
                }),
                S::Fit => Some(A::BoundedFit {
                    min,
                    max: length(max),
                }),
                _ => Some(A::ClampLength {
                    min,
                    pref: length(preferred)?,
                    max: length(max)?,
                }),
            }
        }
    }
}

pub(super) fn grid_tracks(
    style: &mut NodeStyle,
    value: vm::ValueRef<'_>,
    density: f32,
) -> Option<Vec<fret_core::layout::GridTrack>> {
    use fret_core::layout::{GridMax, GridMin, GridTrack, TrackSize};
    use vm::TrackBreadth as B;
    let count = value.len()?;
    if count > 64 {
        return None;
    }
    let mut tracks = Vec::with_capacity(count);
    for i in 0..count {
        let vm::TrackValue { min, max, repeat } = value.field(i)?.as_track()?;
        if tracks.len() + usize::from(repeat) > 64 {
            return None;
        }
        let min = match min {
            B::Auto => GridMin::Length(Length::Auto),
            B::Fit => GridMin::MinContent,
            B::Length(v) => GridMin::Length(computed_length(style, v, density)?),
            _ => return None,
        };
        let max = match max {
            B::Auto => GridMax::Length(Length::Auto),
            B::Fit => GridMax::MaxContent,
            B::Length(v) => GridMax::Length(computed_length(style, v, density)?),
            B::Fraction(n) => GridMax::Fraction(n),
            B::FitContent(v) => GridMax::FitContent(computed_length(style, v, density)?),
        };
        tracks.extend(std::iter::repeat_n(
            GridTrack::Single(TrackSize { min, max }),
            usize::from(repeat),
        ));
    }
    Some(tracks)
}
