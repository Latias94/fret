//! Canonical property names and literal kinds shared by parsing and the cascade.

use crate::ValueKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropType {
    Any,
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
            "background" | "text-color" | "tint" | "border-color" | "rim-color" | "ring-color"
            | "shadow-color" | "gradient-start" | "gradient-end" => Color,
            "width" | "height" | "min-width" | "max-width" | "min-height" | "max-height"
            | "gap" | "font-size" | "line-height" | "letter-spacing" => Length,
            "ring-width" | "ring-offset" | "shadow-offset-x" | "shadow-offset-y"
            | "shadow-spread" | "gradient-angle" | "backdrop-blur" | "radius" | "border-width"
            | "shadow-blur" | "font-weight" | "flex-grow" | "flex-shrink" | "opacity"
            | "duration" | "delay" | "z-index" | "tab-index" | "translate-x" | "translate-y"
            | "scale-x" | "scale-y" | "rotation" => Scalar,
            "material" | "texture" | "font" | "font-src" | "image" | "src" => Asset,
            "display" => Enum(&["none", "flex", "grid"]),
            "overflow" | "overflow-x" | "overflow-y" => {
                Enum(&["visible", "clip", "hidden", "scroll"])
            }
            "direction" => Enum(&["inherit", "ltr", "rtl"]),
            "flex-direction" => Enum(&["row", "row-reverse", "column", "column-reverse"]),
            "pointer-events" => Enum(&["auto", "none", "box-none", "box-only"]),
            "value" | "text" | "label" | "font-family" | "locale" | "haptic" | "class" | "id"
            | "item" | "key" | "commit" | "fallback" | "labelled-by" | "described-by"
            | "aria-label" | "role" | "cursor" | "isolation" | "blend-mode" => Text,
            field if field.starts_with("on-") => Text,
            field if field.starts_with("cue-") => Asset,
            _ if edge.is_some() => Length,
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
        "atlas" => "texture",
        name => name,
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
    edge_group(name).filter(|(group, sides)| name == *group || sides.contains(&name))
}
