use fret_core::{NodeId, NodeKind, UiTree};
use fret_render::{AxisStretchMode, ColorMatrix, NineSliceStyle, SpriteRadialFill};
use smol_str::SmolStr;

use super::find_prop;
use crate::UiValue;
use crate::schema::material::UniformField;
use UiValue::Null;

#[derive(Clone, Copy)]
enum Group {
    Filter,
    Backdrop,
    NineSlice,
    Radial,
}

const GROUPS: [Group; 4] = [
    Group::Filter,
    Group::Backdrop,
    Group::NineSlice,
    Group::Radial,
];

impl Group {
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Filter => &["filter"],
            Self::Backdrop => &["backdrop-saturation"],
            Self::NineSlice => &["nine-slice-x", "nine-slice-y", "omit-center"],
            Self::Radial => &["radial-fill", "radial-start-angle", "radial-clockwise"],
        }
    }

    fn applies(self, is_sprite: bool) -> bool {
        is_sprite || matches!(self, Self::Filter | Self::Backdrop)
    }

    fn read<'a>(self, value: impl Fn(&str) -> &'a UiValue) -> Option<Visual> {
        Some(match self {
            Self::Filter => Visual::Filter(filter(value("filter"))?),
            Self::Backdrop => Visual::Backdrop(saturation(value("backdrop-saturation"))?),
            Self::NineSlice => Visual::NineSlice(NineSliceStyle {
                horizontal_stretch: stretch(value("nine-slice-x"))?,
                vertical_stretch: stretch(value("nine-slice-y"))?,
                omit_center: boolean(value("omit-center"), false)?,
            }),
            Self::Radial => {
                let amount = value("radial-fill");
                Visual::Radial(if *amount == Null {
                    None
                } else {
                    let fill = SpriteRadialFill {
                        amount: ratio(amount)?,
                        start_angle: angle(value("radial-start-angle"))?,
                        clockwise: boolean(value("radial-clockwise"), true)?,
                    };
                    (fill.amount < 1.0).then(|| fill.sanitized())
                })
            }
        })
    }
}

enum Visual {
    Filter(Option<ColorMatrix>),
    Backdrop(f32),
    NineSlice(NineSliceStyle),
    Radial(Option<SpriteRadialFill>),
}

impl Visual {
    fn apply(self, tree: &mut UiTree, id: NodeId) -> bool {
        match self {
            Self::Filter(matrix) if matrix.as_ref() != tree.color_matrix(id) => {
                tree.set_color_matrix(id, matrix)
            }
            Self::Backdrop(saturation) if saturation != tree.backdrop_saturation(id) => {
                tree.set_backdrop_saturation(id, saturation)
            }
            Self::NineSlice(style) if style != tree.nine_slice_style(id) => {
                tree.set_nine_slice_style(id, style)
            }
            Self::Radial(fill) if fill != tree.sprite_radial_fill(id) => {
                tree.set_sprite_radial_fill(id, fill)
            }
            _ => return false,
        }
        .is_ok()
    }
}

pub(super) fn refresh(
    tree: &mut UiTree,
    id: NodeId,
    previous: &[(SmolStr, UiValue)],
    next: &[(SmolStr, UiValue)],
    was_sprite: bool,
) {
    if matches!(tree.kind(id), Some(NodeKind::Custom { .. })) {
        let had_uniforms = previous
            .iter()
            .any(|(name, _)| UniformField::from_key(name).is_some());
        refresh_uniforms(tree, id, next, None, had_uniforms);
    }
    let is_sprite = matches!(tree.kind(id), Some(NodeKind::Sprite { .. }));
    let previous = |name: &str| find_prop(previous, name);
    let next = |name: &str| find_prop(next, name);
    for group in GROUPS {
        if group.applies(is_sprite)
            && group.names().iter().any(|name| {
                let value = next(name);
                value != previous(name) || !group.applies(was_sprite) && value.is_some()
            })
            && let Some(style) = group.read(|name| next(name).unwrap_or(&Null))
        {
            style.apply(tree, id);
        }
    }
}

pub(super) fn patch_binding(
    tree: &mut UiTree,
    id: NodeId,
    props: &[(SmolStr, UiValue)],
    name: &str,
    value: &UiValue,
) -> Option<bool> {
    if UniformField::from_key(name).is_some() {
        return Some(refresh_uniforms(
            tree,
            id,
            props,
            Some((name, value)),
            false,
        ));
    }
    if name == "material"
        && props
            .iter()
            .any(|(name, _)| UniformField::from_key(name).is_some())
    {
        let changed = tree
            .node_mut(id)
            .is_ok_and(|mut node| node.apply_property(name, value));
        return Some(refresh_uniforms(tree, id, props, None, false) || changed);
    }
    let group = GROUPS
        .into_iter()
        .find(|group| group.names().contains(&name))?;
    if !group.applies(matches!(tree.kind(id), Some(NodeKind::Sprite { .. }))) {
        return Some(false);
    }
    let next = group.read(|prop| {
        if prop == name {
            value
        } else {
            find_prop(props, prop).unwrap_or(&Null)
        }
    });
    Some(next.is_some_and(|style| style.apply(tree, id)))
}

fn refresh_uniforms(
    tree: &mut UiTree,
    id: NodeId,
    props: &[(SmolStr, UiValue)],
    replacement: Option<(&str, &UiValue)>,
    clear_if_absent: bool,
) -> bool {
    let mut bytes = [0; 64];
    let mut end = 0;
    for (name, value) in props {
        if let Some(field) = UniformField::from_key(name) {
            let value = replacement
                .filter(|(key, _)| key == name)
                .map_or(value, |(_, value)| value);
            end = end.max(field.pack(value, &mut bytes));
        }
    }
    (end != 0 || clear_if_absent)
        && tree.node_mut(id).is_ok_and(|mut node| {
            node.set_material_parameters((end != 0).then_some(&bytes[..end]))
                .is_ok()
        })
}

pub(super) fn valid(name: &str, value: &UiValue) -> Option<bool> {
    if let Some(field) = UniformField::from_key(name) {
        return Some(field.accepts(value));
    }
    Some(match name {
        "filter" => filter(value).is_some(),
        "backdrop-saturation" => saturation(value).is_some(),
        "nine-slice-x" | "nine-slice-y" => stretch(value).is_some(),
        "omit-center" | "radial-clockwise" => *value == Null || value.as_bool().is_some(),
        "radial-fill" => *value == Null || ratio(value).is_some(),
        "radial-start-angle" => angle(value).is_some(),
        _ => return None,
    })
}

fn scalar(value: &UiValue) -> Option<f32> {
    let number = match value {
        UiValue::I64(number) => *number as f32,
        UiValue::F64(number) => *number as f32,
        _ => return None,
    };
    number.is_finite().then_some(number)
}

fn finite(text: &str) -> Option<f32> {
    let number = text.parse::<f32>().ok()?;
    number.is_finite().then_some(number)
}

fn ratio(value: &UiValue) -> Option<f32> {
    scalar(value).filter(|number| (0.0..=1.0).contains(number))
}

fn saturation(value: &UiValue) -> Option<f32> {
    if *value == Null {
        return Some(1.0);
    }
    scalar(value).filter(|&number| number >= 0.0)
}

fn boolean(value: &UiValue, default: bool) -> Option<bool> {
    if *value == Null {
        return Some(default);
    }
    value.as_bool()
}

fn stretch(value: &UiValue) -> Option<AxisStretchMode> {
    Some(match (value, value.as_str()) {
        (Null, _) | (_, Some("stretch")) => AxisStretchMode::Stretch,
        (_, Some("tile")) => AxisStretchMode::Tile,
        (_, Some("tile-fit")) => AxisStretchMode::TileFit,
        _ => return None,
    })
}

fn angle(value: &UiValue) -> Option<f32> {
    match value {
        Null => Some(0.0),
        UiValue::Str(angle) => parse_angle(angle.trim()),
        _ => scalar(value),
    }
}

fn parse_angle(text: &str) -> Option<f32> {
    if let Some(degrees) = text.strip_suffix("deg") {
        return Some(finite(degrees)?.to_radians());
    }
    finite(text.strip_suffix("rad").unwrap_or(text))
}

pub(crate) fn parse_color_matrix(source: &str) -> Option<Option<ColorMatrix>> {
    let mut source = source.trim();
    if source == "none" {
        return Some(None);
    }
    if source.is_empty() {
        return None;
    }
    let mut matrix = ColorMatrix::IDENTITY;
    while !source.is_empty() {
        let (name, rest) = source.split_once('(')?;
        let (argument, rest) = rest.split_once(')')?;
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let argument = argument.trim();
        let component = if name == "hue-rotate" {
            ColorMatrix::hue_rotate(parse_angle(argument)?)
        } else {
            let amount = match argument.strip_suffix('%') {
                Some(percent) => finite(percent)? / 100.0,
                None => finite(argument)?,
            };
            if amount < 0.0 {
                return None;
            }
            match name {
                "grayscale" => ColorMatrix::grayscale(amount),
                "saturate" => ColorMatrix::saturate(amount),
                "brightness" => ColorMatrix::brightness(amount),
                "contrast" => ColorMatrix::contrast(amount),
                "sepia" => ColorMatrix::sepia(amount),
                _ => return None,
            }
        };
        matrix = component.concat(matrix);
        source = rest.trim_start();
    }
    matrix
        .rows
        .iter()
        .flatten()
        .all(|value| value.is_finite())
        .then_some((matrix != ColorMatrix::IDENTITY).then_some(matrix))
}

fn filter(value: &UiValue) -> Option<Option<ColorMatrix>> {
    if *value == Null {
        return Some(None);
    }
    parse_color_matrix(value.as_str()?)
}
