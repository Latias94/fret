//! Canonical property names and literal kinds shared by parsing and the cascade.

use crate::ValueKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropType {
    Any,
    Bool,
    Text,
    Color,
    Length,
    Scalar,
    Asset,
    Enum(&'static [&'static str]),
}

impl PropType {
    pub(crate) fn coerces_literal(self) -> bool {
        matches!(self, Self::Color | Self::Length | Self::Scalar)
    }

    pub(crate) fn value_kind(self) -> Option<ValueKind> {
        match self {
            Self::Bool => Some(ValueKind::Bool),
            Self::Color => Some(ValueKind::Color),
            Self::Length => Some(ValueKind::Length),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PropSchema<'a> {
    pub name: &'a str,
    pub kind: PropType,
    pub edge: Option<(&'a str, &'static [&'static str; 6])>,
}

impl<'a> PropSchema<'a> {
    pub fn lookup(tag: &str, name: &'a str) -> Self {
        use PropType::*;
        let name = canonical_property(tag, name);
        let edge = edges(name);
        let kind = match name {
            "mirror-rtl" | "isolate-layer" | "clip-children" | "secret" | "aria-expanded"
            | "hide-when-detached" => Bool,
            "background" | "text-color" | "tint" | "border-color" | "rim-color" | "ring-color"
            | "shadow-color" | "gradient-start" | "gradient-end" | "scrim-color" => Color,
            "width" | "height" | "min-width" | "max-width" | "min-height" | "max-height"
            | "gap" | "row-gap" | "column-gap" | "hit-slop" | "font-size" | "line-height"
            | "letter-spacing" => Length,
            "ring-width" | "ring-offset" | "shadow-offset-x" | "shadow-offset-y"
            | "shadow-spread" | "gradient-angle" | "backdrop-blur" | "shadow-blur"
            | "font-weight" | "flex-grow" | "flex-shrink" | "opacity" | "duration" | "delay"
            | "z-index" | "tab-index" | "translate-x" | "translate-y" | "scale-x" | "scale-y"
            | "rotation" | "stroke-width" | "inset-scale" | "aspect-ratio" | "placement-inset" => {
                Scalar
            }
            "material" | "texture" | "font" | "font-src" | "image" | "src" => Asset,
            "display" => Enum(&["none", "flex", "grid"]),
            "scroll-axis" => Enum(&["vertical", "horizontal", "both"]),
            "pointer-filter" => Enum(&["pass", "stop", "ignore-self", "ignore-tree"]),
            "font-variant-numeric" => Enum(&["normal", "tabular"]),
            "vertical-align" => Enum(&["top", "center", "bottom"]),
            "aria-live" => Enum(&["off", "polite", "assertive"]),
            "direction" => Enum(&["inherit", "ltr", "rtl"]),
            "fill-rule" => Enum(&["evenodd", "nonzero"]),
            "stroke-linecap" => Enum(&["butt", "round", "square"]),
            "stroke-linejoin" => Enum(&["miter", "round", "bevel"]),
            "fit" => Enum(&["fill", "contain", "cover"]),
            "flex-direction" => Enum(&["row", "row-reverse", "column", "column-reverse"]),
            "align-self" => Enum(&["auto", "start", "center", "end", "stretch", "baseline"]),
            "grid-template-columns" | "grid-template-rows" | "view-box" => Text,
            "value" | "text" | "label" | "icon-path" | "font-family" | "locale" | "haptic"
            | "class" | "id" | "item" | "key" | "commit" | "fallback" | "labelled-by"
            | "described-by" | "aria-label" | "role" | "cursor" | "blend-mode" | "placeholder"
            | "test-id" | "tooltip" => Text,
            field if field.starts_with("on-") => Text,
            field if field.starts_with("cue-") => Asset,
            _ if edge.is_some() => Length,
            _ if scalar_edges(name).is_some() => Scalar,
            _ => Any,
        };
        Self { name, kind, edge }
    }
}

/// Returns the property name used by the cascade and write bindings.
pub fn canonical_property<'a>(tag: &str, name: &'a str) -> &'a str {
    match name.strip_prefix("bind:").unwrap_or(name) {
        "bg" => "background",
        "color" => "text-color",
        "align" => "align-items",
        "text" | "label" if is_text_tag(tag) => "value",
        "value" | "path" if tag == "icon" => "icon-path",
        "atlas" => "texture",
        name => name,
    }
}

pub(crate) fn replacement_for(name: &str) -> Option<&'static str> {
    match name {
        "pointer-events" | "input-shield" => Some("pointer-filter"),
        "overflow" | "overflow-x" | "overflow-y" => Some("clip-children or scroll-axis"),
        "object-fit" => Some("fit"),
        "isolation" => Some("isolate-layer"),
        "tabular-nums" => Some("font-variant-numeric"),
        "border-top-left-radius" => Some("radius-top-left"),
        "border-top-right-radius" => Some("radius-top-right"),
        "border-bottom-right-radius" => Some("radius-bottom-right"),
        "border-bottom-left-radius" => Some("radius-bottom-left"),
        _ => None,
    }
}

pub(crate) fn is_text_tag(tag: &str) -> bool {
    matches!(
        tag,
        "text" | "button" | "text_input" | "text-input" | "text_area" | "text-area"
    )
}

macro_rules! edge_groups {
    ($group:expr; $($part:literal),+) => {
        match $group {
            "padding" => &[$(concat!("padding-", $part)),+],
            "margin" => &[$(concat!("margin-", $part)),+],
            "inset" => &[$(concat!("inset-", $part)),+],
            _ => return None,
        }
    };
}

pub(crate) fn edge_group(name: &str) -> Option<(&str, &'static [&'static str; 6])> {
    let group = name.split_once('-').map_or(name, |(group, _)| group);
    Some((
        group,
        edge_groups!(group; "start", "end", "top", "bottom", "left", "right"),
    ))
}

pub(crate) fn edges(name: &str) -> Option<(&str, &'static [&'static str; 6])> {
    edge_group(name).filter(|(group, sides)| {
        name == *group || sides.contains(&name) || edge_axis(name).is_some()
    })
}

fn edge_axis(name: &str) -> Option<bool> {
    match name {
        "padding-x" | "margin-x" => Some(true),
        "padding-y" | "margin-y" => Some(false),
        _ => None,
    }
}

fn scalar_edges(name: &str) -> Option<(&'static str, &'static [&'static str])> {
    let (group, sides): (_, &[_]) = match name.split('-').next()? {
        "border" => (
            "border-width",
            &[
                "border-start-width",
                "border-end-width",
                "border-top-width",
                "border-bottom-width",
                "border-left-width",
                "border-right-width",
            ],
        ),
        "radius" => (
            "radius",
            &[
                "radius-top-left",
                "radius-top-right",
                "radius-bottom-right",
                "radius-bottom-left",
            ],
        ),
        _ => return None,
    };
    (name == group || sides.contains(&name)).then_some((group, sides))
}

/// Expands a canonical property to its longhands, with their group index and physical-clear flag.
pub(crate) fn edge_targets(
    name: &str,
) -> Option<(&str, impl Iterator<Item = (usize, &'static str, bool)> + '_)> {
    let (group, sides): (_, &[_]) = match edges(name) {
        Some((group, sides)) => (group, sides),
        None => scalar_edges(name)?,
    };
    let axis = edge_axis(name);
    let targets = sides.iter().enumerate().filter_map(move |(index, &side)| {
        let horizontal = !matches!(index, 2 | 3);
        let shorthand = name == group || axis == Some(horizontal);
        (shorthand || name == side).then_some((index, side, shorthand && index >= 4))
    });
    Some((group, targets))
}
