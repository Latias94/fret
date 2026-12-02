use fret_render::{
    BackgroundClip, BorderStyle, BoxShadow, Color, Gradient, GradientColorSpace, GradientStop,
    MAX_BOX_SHADOWS, QuadDecoration,
};
use smallvec::{SmallVec, smallvec};

use crate::{UiValue, value::update};

mod syntax;

pub(crate) fn edit_decoration(
    slot: &mut Option<QuadDecoration>,
    edit: impl FnOnce(&mut QuadDecoration) -> Option<bool>,
) -> Option<bool> {
    if let Some(decoration) = slot {
        let changed = edit(decoration)?;
        if changed && *decoration == QuadDecoration::default() {
            *slot = None;
        }
        return Some(changed);
    }
    let mut decoration = QuadDecoration::default();
    let changed = edit(&mut decoration)?;
    if changed {
        *slot = Some(decoration);
    }
    Some(changed)
}

#[derive(Clone, Copy)]
pub(crate) struct ShadowProperty {
    pub inset: bool,
    pub field: ShadowField,
}

#[derive(Clone, Copy)]
pub(crate) enum ShadowField {
    Offset,
    OffsetX,
    OffsetY,
    Blur,
    Spread,
    Color,
}

pub(crate) enum ShadowValue {
    Offset([f32; 2]),
    Scalar(f32),
    Color(Color),
}

impl ShadowProperty {
    fn from_name(name: &str) -> Option<Self> {
        let (inset, field) = name
            .strip_prefix("inset-shadow-")
            .map(|field| (true, field))
            .or_else(|| name.strip_prefix("shadow-").map(|field| (false, field)))?;
        let field = match field {
            "offset" if !inset => ShadowField::Offset,
            "offset-x" => ShadowField::OffsetX,
            "offset-y" => ShadowField::OffsetY,
            "blur" => ShadowField::Blur,
            "spread" => ShadowField::Spread,
            "color" => ShadowField::Color,
            _ => return None,
        };
        Some(Self { inset, field })
    }

    pub(crate) fn parse(self, value: &UiValue) -> Option<ShadowValue> {
        let null = *value == UiValue::Null;
        let scalar = || {
            if null {
                Some(0.0)
            } else {
                value.pixel_scalar()
            }
        };
        Some(match self.field {
            ShadowField::Offset => ShadowValue::Offset(if null {
                [0.0; 2]
            } else {
                let offset = value.as_vec2()?;
                offset.into_iter().all(f32::is_finite).then_some(offset)?
            }),
            ShadowField::Blur => ShadowValue::Scalar(scalar().filter(|blur| *blur >= 0.0)?),
            ShadowField::OffsetX | ShadowField::OffsetY | ShadowField::Spread => {
                ShadowValue::Scalar(scalar()?)
            }
            ShadowField::Color => ShadowValue::Color(if null {
                default_shadow(self.inset).color
            } else {
                value.as_color()?
            }),
        })
    }
}

fn default_shadow(inset: bool) -> BoxShadow {
    BoxShadow {
        inset,
        color: if inset {
            Color::TRANSPARENT
        } else {
            Color::BLACK.modulate_alpha(0.5)
        },
        ..BoxShadow::default()
    }
}

pub(crate) fn has_primary_shadow(decoration: Option<&QuadDecoration>, inset: bool) -> bool {
    decoration.is_some_and(|decoration| {
        decoration
            .shadows
            .iter()
            .take(MAX_BOX_SHADOWS)
            .any(|s| s.inset == inset)
    })
}

pub(crate) fn remove_primary_shadow(slot: &mut Option<QuadDecoration>, inset: bool) -> bool {
    let Some(decoration) = slot.as_mut() else {
        return false;
    };
    let Some(index) = decoration
        .shadows
        .iter()
        .take(MAX_BOX_SHADOWS)
        .position(|s| s.inset == inset)
    else {
        return false;
    };
    decoration.shadows.remove(index);
    if *decoration == QuadDecoration::default() {
        *slot = None;
    }
    true
}

pub(crate) fn primary_shadow(decoration: Option<&QuadDecoration>, inset: bool) -> BoxShadow {
    decoration
        .and_then(|decoration| {
            decoration
                .shadows
                .iter()
                .take(MAX_BOX_SHADOWS)
                .find(|s| s.inset == inset)
        })
        .copied()
        .unwrap_or_else(|| default_shadow(inset))
}

pub(crate) fn edit_shadow(
    decoration: &mut QuadDecoration,
    inset: bool,
    edit: impl FnOnce(&mut BoxShadow) -> bool,
) -> Option<bool> {
    if let Some(shadow) = decoration
        .shadows
        .iter_mut()
        .take(MAX_BOX_SHADOWS)
        .find(|s| s.inset == inset)
    {
        return Some(edit(shadow));
    }
    let mut shadow = default_shadow(inset);
    if !edit(&mut shadow) {
        return Some(false);
    }
    if decoration.shadows.len() >= MAX_BOX_SHADOWS {
        return None;
    }
    decoration.shadows.push(shadow);
    Some(true)
}

pub(super) enum DecorationEdit {
    RingColor(Color),
    RingWidth(f32),
    RingOffset(f32),
    BorderStyle(BorderStyle),
    BackgroundClip(BackgroundClip),
    Shadows(SmallVec<[BoxShadow; 2]>),
    Shadow(ShadowProperty, ShadowValue),
    Gradient(Option<Gradient>),
    GradientAngle(f32),
    GradientStop(usize, Color),
}

impl DecorationEdit {
    pub(super) fn parse(name: &str, value: &UiValue) -> Option<Self> {
        let null = *value == UiValue::Null;
        let scalar = || {
            if null {
                Some(0.0)
            } else {
                value.pixel_scalar()
            }
        };
        let color = || {
            if null {
                Some(Color::TRANSPARENT)
            } else {
                value.as_color()
            }
        };
        let text = || if null { Some("none") } else { value.as_str() };
        Some(match name {
            "ring-color" => Self::RingColor(color()?),
            "ring-width" => Self::RingWidth(scalar()?),
            "ring-offset" => Self::RingOffset(scalar()?),
            "border-style" => Self::BorderStyle(match text()? {
                "solid" => BorderStyle::Solid,
                "dashed" => BorderStyle::Dashed,
                _ if null => BorderStyle::default(),
                _ => return None,
            }),
            "background-clip" => Self::BackgroundClip(match text()? {
                "border-box" => BackgroundClip::BorderBox,
                "padding-box" => BackgroundClip::PaddingBox,
                _ if null => BackgroundClip::default(),
                _ => return None,
            }),
            "box-shadow" => Self::Shadows(syntax::box_shadows(text()?)?),
            "gradient" => Self::Gradient(syntax::gradient(text()?)?),
            "gradient-angle" => Self::GradientAngle(value.pixel_scalar()?),
            "gradient-start" => Self::GradientStop(0, value.as_color()?),
            "gradient-end" => Self::GradientStop(1, value.as_color()?),
            _ => {
                let property = ShadowProperty::from_name(name)?;
                Self::Shadow(property, property.parse(value)?)
            }
        })
    }

    pub(super) fn apply(self, decoration: &mut QuadDecoration) -> Option<bool> {
        Some(match self {
            Self::RingColor(color) => update(&mut decoration.ring_color, color),
            Self::RingWidth(width) => update(&mut decoration.ring_width, width),
            Self::RingOffset(offset) => update(&mut decoration.ring_offset, offset),
            Self::BorderStyle(style) => update(&mut decoration.border_style, style),
            Self::BackgroundClip(clip) => update(&mut decoration.background_clip, clip),
            Self::Shadows(shadows) => update(&mut decoration.shadows, shadows),
            Self::Shadow(property, value) => {
                edit_shadow(decoration, property.inset, |shadow| {
                    match (property.field, value) {
                        (ShadowField::Offset, ShadowValue::Offset(offset)) => {
                            update(&mut shadow.offset, offset)
                        }
                        (ShadowField::OffsetX, ShadowValue::Scalar(offset)) => {
                            update(&mut shadow.offset[0], offset)
                        }
                        (ShadowField::OffsetY, ShadowValue::Scalar(offset)) => {
                            update(&mut shadow.offset[1], offset)
                        }
                        (ShadowField::Blur, ShadowValue::Scalar(blur)) => {
                            update(&mut shadow.blur, blur)
                        }
                        (ShadowField::Spread, ShadowValue::Scalar(spread)) => {
                            update(&mut shadow.spread, spread)
                        }
                        (ShadowField::Color, ShadowValue::Color(color)) => {
                            update(&mut shadow.color, color)
                        }
                        _ => unreachable!("parsed shadow field and value disagree"),
                    }
                })?
            }
            Self::Gradient(gradient) => update(&mut decoration.gradient, gradient),
            Self::GradientAngle(angle) => {
                edit_linear(&mut decoration.gradient, |slot, _| update(slot, angle))
            }
            Self::GradientStop(index, color) => {
                edit_linear(&mut decoration.gradient, |_, stops| {
                    update(&mut stops[index].color, color)
                })
            }
        })
    }
}

fn edit_linear(
    slot: &mut Option<Gradient>,
    edit: impl FnOnce(&mut f32, &mut [GradientStop]) -> bool,
) -> bool {
    if let Some(Gradient::Linear { angle, stops, .. }) = slot
        && stops.len() == 2
    {
        return edit(angle, stops);
    }
    let mut angle = 0.0;
    let mut stops = smallvec![
        GradientStop {
            offset: 0.0,
            color: Color::TRANSPARENT
        },
        GradientStop {
            offset: 1.0,
            color: Color::TRANSPARENT
        },
    ];
    edit(&mut angle, &mut stops);
    *slot = Some(Gradient::Linear {
        angle,
        stops,
        color_space: GradientColorSpace::Linear,
    });
    true
}
