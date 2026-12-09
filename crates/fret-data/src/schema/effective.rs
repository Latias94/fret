//! The shared property slots and the effects admitted by each style group.

use std::collections::BTreeSet;

use super::{
    BindingMode, GENERAL_PROPS, OutputDescriptor, PropSpec, PropType, PropertyEffect, TagSpec,
    builtin_tag, canonical_property, registered_tag,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
/// One of the authorable groups of forwarded root properties.
pub enum StyleGroup {
    /// Geometry and sizing properties.
    Layout,
    /// Visual paint properties.
    Paint,
    /// Text formatting properties.
    Typography,
    /// Animation and transition properties.
    Motion,
    /// Accessibility properties.
    A11y,
}

impl StyleGroup {
    /// All recognized style groups in their declaration order.
    pub const ALL: [Self; 5] = [
        Self::Layout,
        Self::Paint,
        Self::Typography,
        Self::Motion,
        Self::A11y,
    ];

    /// Resolves a style group by its canonical identifier.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|group| name == group.id() || name == group.source_name())
    }

    /// Returns the stable descriptor identifier of this style group.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Layout => "layout",
            Self::Paint => "paint",
            Self::Typography => "typography",
            Self::Motion => "motion",
            Self::A11y => "a11y",
        }
    }

    /// Returns the group name used in authored source.
    pub const fn source_name(self) -> &'static str {
        match self {
            Self::Layout => "Layout",
            Self::Paint => "Paint",
            Self::Typography => "Typography",
            Self::Motion => "Motion",
            Self::A11y => "A11y",
        }
    }

    /// Returns the property effects admitted by the group.
    pub const fn allowed_effects(self) -> &'static [PropertyEffect] {
        use PropertyEffect::*;
        match self {
            Self::Layout => &[Hit, Layout, Match, Paint],
            Self::Paint => &[Match, Paint],
            Self::Typography => &[Layout, Paint],
            Self::Motion => &[Paint],
            Self::A11y => &[A11y],
        }
    }

    /// Reports whether a property and its effects may be forwarded in this group.
    pub fn allows(self, name: &str, effects: &BTreeSet<PropertyEffect>) -> bool {
        let (schema_effects, groups) = property_effects("", name);
        let belongs = if schema_effects == [PropertyEffect::Control] {
            match self {
                Self::Layout => effects.contains(&PropertyEffect::Layout),
                Self::Paint => effects.contains(&PropertyEffect::Paint),
                Self::A11y => effects.contains(&PropertyEffect::A11y),
                Self::Typography | Self::Motion => false,
            }
        } else {
            groups.contains(&self)
        };
        belongs
            && !effects.is_empty()
            && effects
                .iter()
                .all(|effect| self.allowed_effects().contains(effect))
    }
}

pub(super) const fn is_reserved_property(name: &str) -> bool {
    // Event handlers and positional arguments are separate from authored properties.
    matches!(name.as_bytes(), b"arg" | [b'o', b'n', b'-', ..])
}

pub(super) fn common_properties(tag: &str) -> impl Iterator<Item = PropSpec> + '_ {
    GENERAL_PROPS.iter().copied().filter(move |property| {
        !is_reserved_property(property.name)
            && canonical_property(tag, property.name) == property.name
            && !(tag == "rich_text" && property.name == "value")
            && !(tag == "host_slot" && property.name == "id")
    })
}

pub(crate) fn property_effects(
    tag: &str,
    name: &str,
) -> (&'static [PropertyEffect], &'static [StyleGroup]) {
    use PropertyEffect::*;
    use StyleGroup as G;

    match name {
        "id" | "key" | "item-key" | "part" | "test-id" => (&[Identity], &[]),
        "class" => (&[Match], &[G::Layout, G::Paint]),
        "secret" => (&[Privacy], &[]),
        "role" | "label" | "described-by" | "labelled-by" | "description" => (&[A11y], &[G::A11y]),
        name if name.starts_with("aria-") => (&[A11y], &[G::A11y]),
        "direction" | "locale" => (&[A11y, Layout, Paint], &[]),
        "value" if super::is_text_tag(tag) => (&[A11y, Layout, Paint], &[]),
        "display" => (&[Hit, Layout, Paint], &[G::Layout]),
        "visibility" => (&[Hit, Layout, Paint], &[]),
        "clip-children" | "clip-path" => (&[Hit, Paint], &[G::Layout]),
        "pointer-filter" => (&[Hit], &[G::Layout]),
        "anchor"
        | "focus-mode"
        | "focus-scope"
        | "nav-trap"
        | "autofocus"
        | "forward-focus"
        | "return-focus"
        | "hit-slop"
        | "cursor"
        | "stop-scroll"
        | "stop-propagation"
        | "trap-pointer"
        | "z-index"
        | "tab-index"
        | "draggable"
        | "drop-kinds"
        | "drop-zones"
        | "drop-allow-ui-descendant"
        | "drag-effect"
        | "drag-handle"
        | "block-shortcuts"
        | "overscroll-behavior"
        | "touch-action" => (&[Hit], &[]),
        "input-mode" | "enter-key-hint" => (&[Control], &[]),
        name if name.starts_with("nav-") => (&[Hit], &[]),
        "disabled" | "read-only" => (&[A11y, Control, Hit, Match], &[]),
        "checked" | "selected" | "expanded" | "open" | "when" | "dirty" | "closable" => {
            (&[Control, Match], &[])
        }
        "theme" | "key-context" | "visual-from" => (&[Match], &[]),
        "layout-transition" => (&[Hit, Layout, Paint], &[]),
        "translate-x" | "translate-y" | "translate-z" | "scale-x" | "scale-y" | "rotation"
        | "rotate-x" | "rotate-y" | "origin-x" | "origin-y" | "perspective"
        | "transform-origin" | "skew-x" | "skew-y" | "transform" | "scale" => {
            (&[Hit, Paint], &[G::Layout])
        }
        "width"
        | "height"
        | "min-width"
        | "min-height"
        | "max-width"
        | "max-height"
        | "align-items"
        | "align-self"
        | "align-content"
        | "justify-content"
        | "justify-self"
        | "justify-items"
        | "gap"
        | "row-gap"
        | "column-gap"
        | "aspect-ratio"
        | "position"
        | "flex-grow"
        | "flex-shrink"
        | "flex-basis"
        | "flex-direction"
        | "flex-wrap"
        | "grid-column"
        | "grid-row"
        | "grid-auto-columns"
        | "grid-auto-rows"
        | "grid-auto-flow"
        | "grid-template-columns"
        | "grid-template-rows"
        | "overflow"
        | "overflow-x"
        | "overflow-y"
        | "overflow-anchor"
        | "scroll-mode"
        | "scroll-axis"
        | "placement-point"
        | "placement-size"
        | "placement-inset"
        | "reveal-width"
        | "reveal-height" => (&[Hit, Layout], &[G::Layout]),
        name if super::edges(name).is_some() => (&[Hit, Layout], &[G::Layout]),
        "border-width"
        | "border-start-width"
        | "border-end-width"
        | "border-top-width"
        | "border-bottom-width"
        | "border-left-width"
        | "border-right-width" => (&[Hit, Layout, Paint], &[G::Layout]),
        "font"
        | "font-src"
        | "font-family"
        | "font-features"
        | "font-variations"
        | "font-style"
        | "font-size"
        | "font-weight"
        | "font-width"
        | "font-variant-numeric"
        | "line-height"
        | "letter-spacing"
        | "word-spacing"
        | "white-space"
        | "word-break"
        | "overflow-wrap"
        | "wrap"
        | "max-lines"
        | "text-align"
        | "text-direction"
        | "text-box-trim"
        | "text-overflow"
        | "vertical-align" => (&[Layout, Paint], &[G::Typography]),
        "text-decoration"
        | "text-decoration-color"
        | "text-decoration-thickness"
        | "text-underline-offset"
        | "text-stroke-color"
        | "text-stroke-width"
        | "text-shadow-color"
        | "text-shadow-offset-x"
        | "text-shadow-offset-y"
        | "text-effect"
        | "text-shadow" => (&[Paint], &[G::Paint, G::Typography]),
        "opacity" => (&[Paint], &[G::Paint, G::Motion]),
        "animation-delay" => (&[Paint], &[G::Motion]),
        "background"
        | "background-image"
        | "background-clip"
        | "border-color"
        | "border-style"
        | "radius"
        | "radius-start"
        | "radius-end"
        | "radius-top-start"
        | "radius-top-end"
        | "radius-bottom-end"
        | "radius-bottom-start"
        | "radius-top-left"
        | "radius-top-right"
        | "radius-bottom-left"
        | "radius-bottom-right"
        | "gradient"
        | "gradient-start"
        | "gradient-end"
        | "gradient-angle"
        | "tint"
        | "text-color"
        | "selection-color"
        | "placeholder-color"
        | "caret-color"
        | "scrim-color"
        | "filter"
        | "blend-mode"
        | "backdrop-saturation"
        | "backdrop-blur"
        | "isolate-layer"
        | "box-shadow"
        | "shadow"
        | "shadow-color"
        | "shadow-blur"
        | "shadow-offset"
        | "shadow-offset-x"
        | "shadow-offset-y"
        | "shadow-spread"
        | "inset-shadow-color"
        | "inset-shadow-blur"
        | "inset-shadow-offset-x"
        | "inset-shadow-offset-y"
        | "inset-shadow-spread"
        | "ring-color"
        | "ring-width"
        | "ring-offset"
        | "outline-color"
        | "outline-width"
        | "outline-offset"
        | "texture"
        | "uv"
        | "image"
        | "src"
        | "fit"
        | "material"
        | "fallback-texture"
        | "fallback-color"
        | "icon-path"
        | "view-box"
        | "stroke-width"
        | "fill-rule"
        | "stroke-linecap"
        | "stroke-linejoin"
        | "vertex-count"
        | "visible-chars"
        | "visible-chars-mode"
        | "visible-ratio"
        | "mirror-rtl"
        | "nine-slice"
        | "nine-slice-x"
        | "nine-slice-y"
        | "inset-scale"
        | "omit-center"
        | "radial-fill"
        | "radial-start-angle"
        | "radial-clockwise" => (&[Paint], &[G::Paint]),
        name if name.starts_with("material-param.") => (&[Paint], &[]),
        _ => (&[Control], &[]),
    }
}

pub(super) fn effective_spec(tag: &str, name: &str, registered: &[TagSpec]) -> Option<PropSpec> {
    if is_reserved_property(name) {
        return None;
    }
    let name = canonical_property(tag, name);
    registered_tag(registered, tag)
        .or_else(|| builtin_tag(tag))
        .and_then(|spec| spec.property(name))
        .or_else(|| common_properties(tag).find(|property| property.name == name))
}

/// Effective property effects, including explicitly registered tag-local declarations.
pub fn resolve_property_effects(
    tag: &str,
    name: &str,
    registered: &[TagSpec],
) -> Option<BTreeSet<PropertyEffect>> {
    if let Some(descriptor) =
        registered_tag(registered, tag).and_then(TagSpec::authoring_descriptor)
        && let Some(property) = descriptor.effective_property(name)
    {
        return Some(property.effects.clone());
    }
    let canonical = canonical_property(tag, name);
    let (effects, _) = property_effects(tag, canonical);
    (!is_reserved_property(name)
        && (effects != [PropertyEffect::Control]
            || super::property_kind(tag, name, registered).is_some()))
    .then(|| effects.iter().copied().collect())
}

/// Whether a fixed caller root override can reach this effective property through the group.
pub fn forward_property(tag: &str, name: &str, group: &str, registered: &[TagSpec]) -> bool {
    forward_property_mode(tag, name, group, BindingMode::Fixed, registered)
}

pub(crate) fn forward_property_mode(
    tag: &str,
    name: &str,
    group: &str,
    mode: BindingMode,
    registered: &[TagSpec],
) -> bool {
    let Some(group) = StyleGroup::named(group) else {
        return false;
    };
    if let Some(descriptor) =
        registered_tag(registered, tag).and_then(TagSpec::authoring_descriptor)
    {
        return descriptor.allows_forward(name, group, mode);
    }
    let Some(property) = effective_spec(tag, name, registered) else {
        return false;
    };
    property_effects(tag, property.name).1.contains(&group)
}

/// Resolves the named value output in the effective schema for this tag.
pub fn value_output(tag: &str, name: &str, registered: &[TagSpec]) -> Option<OutputDescriptor> {
    let spec = registered_tag(registered, tag).or_else(|| builtin_tag(tag))?;
    let descriptor = spec
        .authoring_descriptor()
        .unwrap_or_else(|| spec.descriptor("fret", 1, tag));
    descriptor.value_output(name).cloned()
}

/// The canonical property supplied by a single positional argument.
pub fn positional_property(tag: &str, registered: &[TagSpec]) -> Option<String> {
    if let Some(descriptor) =
        registered_tag(registered, tag).and_then(TagSpec::authoring_descriptor)
    {
        return descriptor.positional;
    }
    builtin_positional(tag).map(str::to_owned)
}

pub(super) fn builtin_positional(tag: &str) -> Option<&'static str> {
    match tag {
        "text" | "button" | "rich_text" => Some("value"),
        "icon" => Some("icon-path"),
        _ => None,
    }
}

/// The static grouping mode is available on layout tags that have no independent controller.
pub fn supports_display_contents(tag: &str) -> bool {
    matches!(tag, "box" | "row" | "col" | "grid" | "spacer")
}

/// Runtime field for an authored duration property.
pub(crate) fn duration_runtime_property(tag: &str, name: &str) -> Option<&'static str> {
    match (tag, name) {
        ("hold_button", "hold-duration") => Some("hold-ms"),
        ("hover_card" | "tooltip", "delay") => Some("delay-ms"),
        _ => None,
    }
}

/// Type used at the source boundary before descriptor-owned conversions.
pub fn lowering_type(tag: &str, name: &str) -> Option<&'static str> {
    let name = canonical_property(tag, name);
    if duration_runtime_property(tag, name).is_some() {
        return Some("Duration");
    }
    if grid_track_property(tag, name).is_some() {
        return Some("List<TrackSize>");
    }
    match (tag, name) {
        (
            _,
            "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height"
            | "flex-basis",
        ) => Some("Size"),
        ("hold_button", "cancel-threshold") => Some("Length"),
        ("tabs" | "radio_group", "value" | "default-value") => Some("RowKey"),
        _ => None,
    }
}

pub(crate) fn grid_track_property(tag: &str, name: &str) -> Option<&'static str> {
    match (tag, name) {
        (_, "grid-template-columns") | ("grid", "columns") => Some("grid-template-columns"),
        (_, "grid-template-rows") | ("grid", "rows") => Some("grid-template-rows"),
        (_, "grid-auto-columns") => Some("grid-auto-columns"),
        (_, "grid-auto-rows") => Some("grid-auto-rows"),
        _ => None,
    }
}
pub(super) fn shared_kind(tag: &str, name: &str) -> Option<PropType> {
    common_properties(tag)
        .find(|prop| prop.name == name)
        .map(|prop| prop.kind)
}
