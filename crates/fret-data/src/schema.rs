//! Canonical descriptors shared by the compiler, authored widgets, and schema consumers.

use fret_core::{
    PseudoState,
    behaviors::MaterialParam,
    semantics::{SemanticsNode, SemanticsRole},
};

pub(crate) mod canonical_json;
mod descriptor;
pub(crate) mod effective;
mod manifest;
pub(crate) mod material;
pub(crate) mod sha256;
pub use crate::lowering::types::{Members, Type, TypeGraph, TypeId};
pub use canonical_json::{DescriptorNumber, WireValue};
pub use descriptor::*;
pub use effective::*;
pub use manifest::*;

use crate::ValueKind;
pub use crate::patch::TagSpec;
use crate::sandbox::SandboxTags;

/// Returns the canonical `.fret` type spelling for a runtime value kind.
/// Specialized types such as `Angle` and nominal enums keep their own spelling.
pub const fn author_type_name(kind: ValueKind) -> &'static str {
    kind.author_type_name()
}

/// Core state outputs available to a node's `@visual-from` projection.
pub const VISUAL_PROJECTION_STATES: [(&str, PseudoState); 8] = [
    ("hover", PseudoState::HOVERED),
    ("focus-within", PseudoState::FOCUS_WITHIN),
    ("focus-visible-within", PseudoState::FOCUS_VISIBLE_WITHIN),
    ("selected", PseudoState::SELECTED),
    ("open", PseudoState::OPEN),
    ("invalid", PseudoState::INVALID),
    ("disabled", PseudoState::DISABLED),
    ("active", PseudoState::ACTIVE),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// The runtime value domain expected by an authored property.
pub enum PropType {
    /// Accepts any admitted runtime value.
    Any,
    /// Accepts a boolean.
    Bool,
    /// Accepts literal or bound text.
    Text,
    /// Accepts a color, including a supported authored color literal.
    Color,
    /// Accepts a logical layout length.
    Length,
    /// Accepts a numeric scalar or a supported scalar literal.
    Scalar,
    /// Accepts an asset reference.
    Asset,
    /// Accepts one of a closed set of string spellings.
    Enum(&'static [&'static str]),
    /// Accepts the specified runtime value kind.
    Value(ValueKind),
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
            Self::Value(kind) => Some(kind),
            _ => None,
        }
    }
}

/// An authored property and the kind of value consumed by its implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PropSpec {
    /// Canonical property spelling.
    pub name: &'static str,
    /// Value domain consumed by the property.
    pub kind: PropType,
    /// Whether the author must supply a value.
    pub required: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Stable name of a part in a control contract.
pub struct PartId(pub &'static str);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Value domain of a control's read or write port.
pub enum PortKind {
    /// A scalar control value.
    Scalar,
    /// A boolean control value.
    Bool,
    /// A UTF-8 text value.
    String,
    /// A numeric value.
    Number,
    /// A dynamically typed value.
    Value,
    /// A named action route.
    Action,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
/// Stage in which a port participates in the control protocol.
pub enum PortPhase {
    #[serde(rename = "payload")]
    /// The payload write phase.
    Value,
    /// The presence or visibility phase.
    Presence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Declared input, default, and request route of a control port.
pub struct ControlPortSpec {
    /// Stage of the write protocol that owns the port.
    pub phase: PortPhase,
    /// Property supplying the port's live input.
    pub name: &'static str,
    /// Accepted runtime value domain.
    pub kind: PortKind,
    /// Optional property supplying the initial uncontrolled value.
    pub default_prop: Option<&'static str>,
    /// Optional action raised when the host must settle a request.
    pub request_action: Option<&'static str>,
}

impl ControlPortSpec {
    /// Creates the conventional value port with default and change request names.
    pub const fn value(kind: PortKind) -> Self {
        Self {
            name: "value",
            phase: PortPhase::Value,
            kind,
            default_prop: Some("default-value"),
            request_action: Some("change"),
        }
    }

    /// Returns property entries for the live and default values.
    /// # Panics
    /// Panics when the port has no default property.
    pub const fn value_properties(self) -> [PropSpec; 2] {
        let Some(default) = self.default_prop else {
            panic!("missing default property")
        };
        let kind = match self.kind {
            PortKind::Bool => PropType::Bool,
            PortKind::Scalar | PortKind::Number => PropType::Scalar,
            PortKind::String | PortKind::Action => PropType::Text,
            PortKind::Value => PropType::Any,
        };
        [PropSpec::new(self.name, kind), PropSpec::new(default, kind)]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Visual state and semantic role projected onto a controller endpoint.
pub struct ProjectionSpec {
    /// Target part, or the control root when omitted.
    pub part: Option<PartId>,
    /// Accessibility role of the projection target.
    pub role: SemanticsRole,
    /// Pseudo-state bits owned by the projection.
    pub pseudo_states: PseudoState,
    /// State attributes owned by the projection.
    pub state_attrs: &'static [&'static str],
}

/// Behavioral declarations for a control's root and named parts.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ControlMetadata {
    /// Primary focus owner. `None` means the control root.
    pub focus_owner: Option<PartId>,
    /// Part whose instances can be exposed as the active descendant.
    pub active_descendant_target: Option<PartId>,
    /// Parts addressed by logical keys, including recycled row parts.
    pub keyed_parts: &'static [PartId],
    /// Control-wide or shared state attributes, in addition to per-part outputs.
    pub visual_outputs: &'static [&'static str],
    /// Whether the control retains a resident editor while its surrounding UI is parked.
    pub parked_input_keepalive: bool,
}

impl ControlMetadata {
    /// Empty metadata for a control without special attachments or projections.
    pub const EMPTY: Self = Self {
        focus_owner: None,
        active_descendant_target: None,
        keyed_parts: &[],
        visual_outputs: &[],
        parked_input_keepalive: false,
    };
}

pub(crate) fn is_identity_property(name: &str) -> bool {
    name == "item-key"
}

impl PropSpec {
    /// Creates an optional property with the supplied value domain.
    pub const fn new(name: &'static str, kind: PropType) -> Self {
        Self {
            name,
            kind,
            required: false,
        }
    }
}

/// Conversion at a tag's authored property boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PropertyCoercion {
    /// Converts an authored duration to runtime milliseconds.
    DurationToMs,
    /// Converts an authored pixel length to a numeric runtime value.
    LengthPxToF64,
}

impl PropertyCoercion {
    pub(crate) const fn source_kind(self) -> PropType {
        match self {
            Self::DurationToMs => PropType::Scalar,
            Self::LengthPxToF64 => PropType::Length,
        }
    }

    pub(crate) const fn source_type(self) -> &'static str {
        match self {
            Self::DurationToMs => "Duration",
            Self::LengthPxToF64 => "Length",
        }
    }

    pub(crate) fn convert(self, value: &crate::UiValue) -> Option<crate::UiValue> {
        use crate::UiValue;
        use fret_core::layout::Length;
        let number = match (self, value) {
            (_, UiValue::Null) => return Some(UiValue::Null),
            (Self::LengthPxToF64, UiValue::Length(Length::Px(value))) => f64::from(*value),
            (_, UiValue::I64(value)) => *value as f64,
            (_, UiValue::F64(value)) => *value,
            _ => return None,
        };
        (number.is_finite() && number >= 0.0).then_some(UiValue::F64(number))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Schema entry for a conversion at an authored property boundary.
pub struct PropertyCoercionSpec {
    /// Property spelling used in source.
    pub property: &'static str,
    /// Property spelling consumed by the runtime implementation.
    pub runtime: &'static str,
    /// Conversion from the authored domain to the runtime domain.
    pub conversion: PropertyCoercion,
}

impl PropertyCoercionSpec {
    /// Creates a conversion from the authored property to its runtime property.
    pub const fn new(
        property: &'static str,
        runtime: &'static str,
        conversion: PropertyCoercion,
    ) -> Self {
        Self {
            property,
            runtime,
            conversion,
        }
    }
}

/// Optional refinements to a registered payload port's write domain.
/// A RowKey port uses `PortKind::Value` for its runtime representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortDomainSpec {
    /// Port whose accepted domain this entry refines.
    pub port: &'static str,
    /// Whether the port accepts stable collection keys.
    pub row_key: bool,
    /// Property that switches the port to an integer domain.
    pub integer_prop: Option<&'static str>,
    /// Property that permits null values on the port.
    pub nullable_prop: Option<&'static str>,
}

impl PortDomainSpec {
    /// Creates a domain refinement for a port with no optional overrides.
    pub const fn new(port: &'static str) -> Self {
        Self {
            port,
            row_key: false,
            integer_prop: None,
            nullable_prop: None,
        }
    }

    /// Allows stable row-key values on this port.
    pub const fn with_row_key(mut self) -> Self {
        self.row_key = true;
        self
    }

    /// Uses the named property to choose the integer domain.
    pub const fn with_integer_prop(mut self, property: &'static str) -> Self {
        self.integer_prop = Some(property);
        self
    }

    /// Uses the named property to choose whether the port accepts null.
    pub const fn with_nullable_prop(mut self, property: &'static str) -> Self {
        self.nullable_prop = Some(property);
        self
    }
}

/// Selects the owner of a virtual viewport before acquiring its adapter.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum VirtualSourcePolicy {
    #[default]
    /// The source must come from a registered virtual adapter.
    Adapter,
    /// An explicitly supplied slot (including an empty one) wins over a non-null
    /// list in the lexical scope. The adapter is used only when both are absent.
    SlotThenRows {
        /// Slot that holds the inline row values.
        slot: &'static str,
        /// Property defining the rows of the inline source.
        rows: &'static str,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FocusScopePolicy {
    Remember,
    Trap,
    Roving,
}

impl FocusScopePolicy {
    pub(crate) fn named(name: &str) -> Option<Self> {
        Some(match name {
            "remember" => Self::Remember,
            "trap" => Self::Trap,
            "roving" => Self::Roving,
            _ => return None,
        })
    }
}

/// A static reset proof published by a controller registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResetSpec {
    /// Identifier of the reset contract in the descriptor.
    pub id: &'static str,
    /// Transient capabilities revoked when an occupant retires.
    pub revoke: &'static [&'static str],
    /// State restored when a new occupant enters.
    pub restore: &'static [&'static str],
}

/// The allowed parent of a part within its owning controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PartPlacement {
    /// The part may appear anywhere under the control root.
    Descendant,
    /// Any descendant of the named part within the same controller.
    DescendantOf(&'static str),
    /// The part must be an immediate child of the control root.
    DirectChild,
    /// The controller itself or a direct child carrying the supplied part name.
    DirectChildOrChildOf(&'static str),
}

/// A named part's cardinality and placement within its owning controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartSpec {
    /// Stable authored part name.
    pub name: &'static str,
    /// Minimum number of live parts.
    pub min_count: usize,
    /// Maximum number of live parts, if bounded.
    pub max_count: Option<usize>,
    /// Property enabling the minimum cardinality requirement.
    pub required_when: Option<&'static str>,
    /// Required containment relative to the owning control.
    pub placement: PartPlacement,
    /// Whether the part can carry live bindings.
    pub live_bindings: bool,
    /// Other part whose occurrence must share the same logical key.
    pub paired_key: Option<&'static str>,
    /// Interaction attachment role of this part.
    pub role: PartRole,
    /// Secondary routes this part may claim.
    pub routes: &'static [&'static str],
}

impl PartSpec {
    /// Creates an optional descendant part.
    pub const fn optional(name: &'static str) -> Self {
        Self::at_least(name, 0)
    }

    /// Creates a required descendant part.
    pub const fn required(name: &'static str) -> Self {
        Self::at_least(name, 1)
    }

    /// Creates a descendant part with the supplied minimum occurrence count.
    pub const fn at_least(name: &'static str, min_count: usize) -> Self {
        Self {
            name,
            min_count,
            max_count: None,
            required_when: None,
            placement: PartPlacement::Descendant,
            live_bindings: false,
            paired_key: None,
            role: PartRole::Primary,
            routes: &[],
        }
    }

    /// Requires the part when the named companion part is present.
    pub const fn required_with(name: &'static str, companion: &'static str) -> Self {
        Self {
            required_when: Some(companion),
            ..Self::required(name)
        }
    }

    /// Restricts where the part may be authored.
    pub const fn with_placement(mut self, placement: PartPlacement) -> Self {
        self.placement = placement;
        self
    }

    /// Sets the greatest allowed number of matching parts.
    pub const fn with_max_count(mut self, max_count: usize) -> Self {
        self.max_count = Some(max_count);
        self
    }

    /// Maintains bindings for a hidden part whose values are read by its controller.
    pub const fn with_live_bindings(mut self) -> Self {
        self.live_bindings = true;
        self
    }

    /// Requires a matching logical key on the named counterpart part.
    pub const fn with_paired_key(mut self, counterpart: &'static str) -> Self {
        self.paired_key = Some(counterpart);
        self
    }

    /// Sets the controller attachment role of the part.
    pub const fn with_role(mut self, role: PartRole) -> Self {
        self.role = role;
        self
    }

    /// Defines the secondary routes the part may own.
    pub const fn with_routes(mut self, routes: &'static [&'static str]) -> Self {
        self.routes = routes;
        self
    }
}

/// A rejected control anatomy, reported before the candidate reaches the retained tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlAttachError {
    /// Tag of the controller that could not attach.
    pub tag: &'static str,
    /// Name of the part involved in the failure.
    pub part: &'static str,
    /// Source location associated with the invalid attachment.
    pub span: crate::SourceSpan,
    /// Structured explanation of the failed attachment.
    pub kind: ControlAttachErrorKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// A tagged controller attachment requirement was not met.
pub enum ControlAttachErrorKind {
    /// Too few live parts satisfy the contract.
    Missing {
        /// Minimum required count.
        minimum: usize,
        /// Number of matching parts.
        actual: usize,
    },
    /// Too many live parts satisfy the contract.
    Duplicate {
        /// Maximum permitted count.
        maximum: usize,
        /// Number of matching parts.
        actual: usize,
    },
    /// The part is outside its required containment boundary.
    Misplaced(PartPlacement),
    /// A keyed part has no counterpart with the same logical key.
    UnmatchedKey {
        /// Part that requires a matching counterpart.
        part: &'static str,
    },
    /// The same logical key was assigned to multiple instances of a part.
    DuplicateKey,
    /// Two controllers claim the same projection or primary authority.
    ProjectionConflict {
        /// Tag of the other controller claiming the target.
        controller: &'static str,
    },
}

impl std::fmt::Display for ControlAttachError {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            tag, part, kind, ..
        } = *self;
        match kind {
            ControlAttachErrorKind::DuplicateKey => {
                write!(output, "`{tag}` has a duplicate key on part `{part}`")
            }
            ControlAttachErrorKind::UnmatchedKey { part: source } => write!(
                output,
                "`{tag}` part `{source}` has an unmatched key (expected part `{part}`)",
            ),
            ControlAttachErrorKind::ProjectionConflict { controller } => {
                write!(
                    output,
                    "controller `{controller}` cannot also project as part `{part}` of `{tag}`"
                )
            }
            ControlAttachErrorKind::Missing { minimum: 1, .. } => {
                write!(output, "`{tag}` requires part `{part}`")
            }
            ControlAttachErrorKind::Missing { minimum, .. } => {
                write!(output, "`{tag}` requires at least {minimum} `{part}` parts")
            }
            ControlAttachErrorKind::Duplicate { maximum, actual } => write!(
                output,
                "`{tag}` allows at most {maximum} `{part}` parts, found {actual}"
            ),
            ControlAttachErrorKind::Misplaced(PartPlacement::DescendantOf(parent)) => {
                write!(
                    output,
                    "part `{part}` must be inside the `{parent}` part of `{tag}`"
                )
            }
            ControlAttachErrorKind::Misplaced(placement) => {
                write!(output, "part `{part}` must be a direct child of `{tag}`")?;
                if let PartPlacement::DirectChildOrChildOf(parent) = placement {
                    write!(output, " or its `{parent}` part")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ControlAttachError {}

use PropType::*;

macro_rules! general_properties {
    ($($kind:expr => [$($name:literal),+ $(,)?]),+ $(,)?) => {
        /// Properties that may be used with any authored tag.
        pub const GENERAL_PROPS: &[PropSpec] = &[$($(PropSpec::new($name, $kind)),+),+];

        fn general_kind(name: &str) -> Option<PropType> {
            Some(match name {
                $($($name)|+ => $kind,)+
                _ => return None,
            })
        }
    };
}

general_properties! {
    Any => ["arg", "focus-scope", "nav-trap", "aspect-ratio", "drag-handle", "drop-kinds",
        "grid-column", "grid-row", "grid-auto-columns", "grid-auto-rows", "transform-origin"],
    Bool => [
        "aria-busy", "aria-expanded", "aria-hidden", "aria-invalid", "aria-required", "autofocus", "block-shortcuts", "checked", "click-through-dismiss",
        "clip-children", "disabled", "dismiss-on-backdrop", "dismiss-on-blur", "dismiss-on-escape", "dismiss-on-wheel",
        "draggable", "drop-allow-ui-descendant",
        "focusable", "hide-when-detached", "interactive-tooltip", "isolate-layer", "mirror-rtl", "open", "read-only", "safe-corridor",
        "secret", "selected", "sloppy-outside-press", "stop-propagation", "stop-scroll", "trap-pointer", "wrap", "when", "closable", "dirty", "expanded",
    ],
    Text => [
        "anchor", "aria-errormessage", "aria-keyshortcuts", "aria-label", "aria-valuetext", "box-shadow", "class", "clear-text", "clip-path", "described-by", "drag-preview", "fallback", "filter", "font-family",
        "font-features", "font-style", "font-variations",
        "forward-focus", "gradient", "grid-template-columns", "grid-template-rows", "id", "item-key", "key", "key-context",
        "label", "labelled-by", "locale", "nav-down", "nav-left", "nav-right", "nav-up",
        "nav-up-left", "nav-up-right", "nav-down-left", "nav-down-right",
        "on-drag-start", "on-drag-end", "on-drag-cancel", "on-drop", "part",
        "placement", "placement-size", "placeholder", "return-focus", "test-id", "text-decoration", "text-effect", "theme", "tooltip", "value", "visual-from",
    ],
    Color => [
        "background", "border-color", "caret-color", "gradient-end", "gradient-start", "inset-shadow-color",
        "placeholder-color", "ring-color", "scrim-color", "selection-color", "shadow-color", "text-color",
        "text-decoration-color", "text-shadow-color", "text-stroke-color", "tint",
    ],
    Length => [
        "column-gap", "flex-basis", "font-size", "gap", "height", "hit-slop", "inset", "inset-bottom",
        "inset-end", "inset-left", "inset-right", "inset-start", "inset-top", "inset-x", "inset-y", "letter-spacing",
        "line-height", "margin", "margin-bottom", "margin-end", "margin-left", "margin-right",
        "margin-start", "margin-top", "margin-x", "margin-y", "max-height", "max-width",
        "min-height", "min-width", "backdrop-blur", "placement-inset", "padding", "padding-bottom", "padding-end", "padding-left",
        "padding-right", "padding-start", "padding-top", "padding-x", "padding-y", "row-gap", "width", "word-spacing",
    ],
    Scalar => [
        "animation-delay", "aria-valuenow", "backdrop-saturation", "border-bottom-width", "border-end-width", "border-left-width",
        "border-right-width", "border-start-width", "border-top-width", "border-width", "flex-grow",
        "flex-shrink", "font-weight", "font-width", "gradient-angle", "inset-shadow-blur", "inset-shadow-offset-x",
        "inset-shadow-offset-y", "inset-shadow-spread", "layout-transition", "max-lines", "opacity", "origin-x", "origin-y",
        "perspective", "radius", "radius-bottom-end", "radius-bottom-left", "radius-bottom-right",
        "radius-bottom-start", "radius-end", "radius-start", "radius-top-end", "radius-top-left",
        "radius-top-right", "radius-top-start", "reveal-height", "reveal-width",
        "ring-offset", "ring-width", "rotate-x", "rotate-y", "rotation", "scale-x", "scale-y", "shadow-blur",
        "shadow-offset-x", "shadow-offset-y", "shadow-spread", "skew-x", "skew-y", "tab-index", "text-decoration-thickness",
        "text-shadow-offset-x", "text-shadow-offset-y", "text-stroke-width", "text-underline-offset",
        "translate-x", "translate-y", "translate-z", "visible-ratio", "z-index",
    ],
    Value(ValueKind::Vec2) => ["placement-point", "shadow-offset"],
    Value(ValueKind::I64) => ["vertex-count", "drag-kind", "visible-chars"],
    Asset => ["font", "font-src", "image", "material", "src"],
    Enum(&["start", "center", "end", "stretch", "baseline"]) => ["align-items"],
    Enum(&["auto", "start", "center", "end", "stretch", "baseline"]) => ["align-self", "justify-self", "justify-items"],
    Enum(&["auto", "start", "center", "end", "stretch", "space-between", "space-around", "space-evenly"]) => ["align-content"],
    Enum(&["off", "polite", "assertive"]) => ["aria-live"],
    Enum(&["horizontal", "vertical"]) => ["aria-orientation"],
    Enum(&["none", "ascending", "descending", "other"]) => ["aria-sort"],
    Enum(&["false", "true", "page", "step", "location", "date", "time"]) => ["aria-current"],
    Enum(&["border-box", "padding-box"]) => ["background-clip"],
    Enum(&["src-over", "multiply", "screen", "additive", "darken", "lighten", "subtract", "dst-in"]) => ["blend-mode"],
    Enum(&["solid", "dashed"]) => ["border-style"],
    Enum(&["change", "blur", "enter"]) => ["commit"],
    Enum(fret_core::input::CursorIcon::AUTHORED_NAMES) => ["cursor"],
    Enum(&["inherit", "ltr", "rtl"]) => ["direction"],
    Enum(&["none", "flex", "grid", "contents"]) => ["display"],
    Enum(&["none", "click", "all", "accessibility"]) => ["focus-mode"],
    Enum(&["row", "row-reverse", "column", "column-reverse"]) => ["flex-direction"],
    Enum(&["wrap", "nowrap", "wrap-reverse"]) => ["flex-wrap"],
    Enum(&["row", "column", "row dense", "column dense"]) => ["grid-auto-flow"],
    Enum(&["normal", "tabular"]) => ["font-variant-numeric"],
    Enum(&["start", "center", "end", "stretch", "space-between", "space-around", "space-evenly"]) => ["justify-content"],
    Enum(&["persistent", "popover", "hover-card", "menu", "modal", "tooltip"]) => ["layer"],
    Enum(&["normal", "anywhere", "break-word"]) => ["overflow-wrap"],
    Enum(&["auto", "contain"]) => ["overscroll-behavior"],
    Enum(fret_core::input::TouchAction::AUTHORED_NAMES) => ["touch-action"],
    Enum(&["pass", "stop", "stop-scroll", "ignore-self", "ignore-tree"]) => ["pointer-filter"],
    Enum(&["relative", "absolute", "sticky"]) => ["position"],
    Enum(fret_core::semantics::SemanticsRole::AUTHORED_NAMES) => ["role"],
    Enum(&["auto", "none"]) => ["overflow-anchor"],
    Enum(&["auto", "always", "never", "reserve"]) => ["scroll-mode"],
    Enum(&["move", "copy", "link"]) => ["drag-effect"],
    Enum(&["inside", "horizontal", "vertical", "vertical-split", "vertical-inset"]) => ["drop-zones"],
    Enum(&["vertical", "horizontal", "both"]) => ["scroll-axis"],
    Enum(&["start", "end", "left", "right", "center", "justify"]) => ["text-align"],
    Enum(&["auto", "none", "cap-alphabetic", "cap-baseline"]) => ["text-box-trim"],
    Enum(&["ltr", "rtl", "auto", "inherit"]) => ["text-direction"],
    Enum(&["clip", "ellipsis", "middle-ellipsis"]) => ["text-overflow"],
    Enum(&["top", "center", "bottom"]) => ["vertical-align"],
    Enum(&["after-shaping", "before-shaping"]) => ["visible-chars-mode"],
    Enum(&["normal", "nowrap", "pre", "pre-wrap", "pre-line"]) => ["white-space"],
    Enum(&["normal", "break-all", "keep-all"]) => ["word-break"],
}

pub(crate) const TEXT_INPUT_PROPS: &[PropSpec] = &[
    PropSpec::new("multiline", Bool),
    PropSpec::new("primary-enter-submit", Bool),
    PropSpec::new("clear-on-escape", Bool),
    PropSpec::new("select-all-on-focus", Bool),
    PropSpec::new("deselect-on-focus-loss", Bool),
    PropSpec::new("middle-mouse-paste", Bool),
    PropSpec::new("max-length", Value(ValueKind::I64)),
    PropSpec::new("caret-blink-ms", Value(ValueKind::I64)),
    PropSpec::new(
        "input-mode",
        Enum(fret_core::text::InputMode::AUTHORED_NAMES),
    ),
    PropSpec::new(
        "enter-key-hint",
        Enum(fret_core::text::EnterKeyHint::AUTHORED_NAMES),
    ),
    PropSpec::new(
        "ime-purpose",
        Enum(&[
            "normal", "password", "number", "decimal", "email", "url", "phone", "search",
        ]),
    ),
];
const TEXTURE_FIT: PropSpec = PropSpec::new("fit", Enum(&["fill", "contain", "cover"]));
const RENDER_SLOT_ID: PropSpec = PropSpec {
    name: "id",
    kind: Value(ValueKind::I64),
    required: true,
};
const AXIS_STRETCH: PropType = Enum(&["stretch", "tile", "tile-fit"]);
const FALLBACK_TEXTURE: PropSpec = PropSpec::new("fallback-texture", Asset);
const FALLBACK_COLOR: PropSpec = PropSpec::new("fallback-color", Color);
const SPRITE_PROPS: &[PropSpec] = &[
    PropSpec::new("texture", Asset),
    PropSpec::new("uv", Value(ValueKind::Vec4)),
    TEXTURE_FIT,
    FALLBACK_TEXTURE,
    FALLBACK_COLOR,
    PropSpec::new("nine-slice", Value(ValueKind::Vec4)),
    PropSpec::new("inset-scale", Scalar),
    PropSpec::new("nine-slice-x", AXIS_STRETCH),
    PropSpec::new("nine-slice-y", AXIS_STRETCH),
    PropSpec::new("omit-center", Bool),
    PropSpec::new("radial-fill", Scalar),
    PropSpec::new("radial-start-angle", Scalar),
    PropSpec::new("radial-clockwise", Bool),
];

/// Tags implemented by `fret-data` and `fret-core` without a widget registry.
pub const BUILTIN_TAGS: &[TagSpec] = &[
    TagSpec::new("box", &[]).with_root_part(PartRole::Primary, &["context"]),
    TagSpec::new("row", &[]),
    TagSpec::new("col", &[]),
    TagSpec::new("grid", &[]),
    TagSpec::new("spacer", &[]),
    TagSpec::new("scroll_view", &[]).with_sandbox_tag(SandboxTags::BOX),
    TagSpec::new("scroll-view", &[]).with_sandbox_tag(SandboxTags::BOX),
    TagSpec::new("host_slot", &[])
        .with_sandbox_tag(SandboxTags::NONE)
        .with_properties(&[PropSpec {
            name: "key",
            kind: Text,
            required: true,
        }]),
    TagSpec::new("button", &[])
        .with_root_part(PartRole::Primary, &["context"])
        .with_default_semantics(|| SemanticsNode::new(SemanticsRole::Button))
        .with_sandbox_tag(SandboxTags::TEXT),
    TagSpec::new("text", &[])
        .with_sandbox_tag(SandboxTags::TEXT)
        .with_properties(&[PropSpec::new("selectable", Bool)]),
    TagSpec::new("rich_text", &[])
        .with_sandbox_tag(SandboxTags::TEXT)
        .with_properties(&[PropSpec::new("value", Any)]),
    TagSpec::new("text_input", &[])
        .with_root_part(PartRole::Primary, &["context"])
        .with_sandbox_tag(SandboxTags::TEXT)
        .with_properties(TEXT_INPUT_PROPS)
        .with_value_events(&[("change", "String")]),
    TagSpec::new("text-input", &[])
        .with_root_part(PartRole::Primary, &["context"])
        .with_sandbox_tag(SandboxTags::TEXT)
        .with_properties(TEXT_INPUT_PROPS)
        .with_value_events(&[("change", "String")]),
    TagSpec::new("text_area", &[])
        .with_root_part(PartRole::Primary, &["context"])
        .with_sandbox_tag(SandboxTags::TEXT)
        .with_properties(TEXT_INPUT_PROPS)
        .with_value_events(&[("change", "String")]),
    TagSpec::new("text-area", &[])
        .with_root_part(PartRole::Primary, &["context"])
        .with_sandbox_tag(SandboxTags::TEXT)
        .with_properties(TEXT_INPUT_PROPS)
        .with_value_events(&[("change", "String")]),
    TagSpec::new("sprite", &[])
        .with_sandbox_tag(SandboxTags::SPRITE)
        .with_properties(SPRITE_PROPS),
    TagSpec::new("nine_slice", &[])
        .with_sandbox_tag(SandboxTags::SPRITE)
        .with_properties(SPRITE_PROPS),
    TagSpec::new("viewport", &[])
        .with_sandbox_tag(SandboxTags::VIEWPORT)
        .with_properties(&[
            PropSpec::new("texture", Asset),
            PropSpec::new("uv", Value(ValueKind::Vec4)),
            PropSpec::new("interactive", Bool),
            PropSpec::new("stretch-shrink", Scalar),
            TEXTURE_FIT,
            FALLBACK_TEXTURE,
            FALLBACK_COLOR,
        ]),
    TagSpec::new("render-slot", &[])
        .with_sandbox_tag(SandboxTags::NONE)
        .with_properties(&[RENDER_SLOT_ID]),
    TagSpec::new("icon", &[])
        .with_sandbox_tag(SandboxTags::SPRITE)
        .with_properties(&[
            PropSpec::new("icon-path", Text),
            PropSpec::new("view-box", Text),
            PropSpec::new("stroke-width", Scalar),
            PropSpec::new("fill-rule", Enum(&["evenodd", "nonzero"])),
            PropSpec::new("stroke-linecap", Enum(&["butt", "round", "square"])),
            PropSpec::new("stroke-linejoin", Enum(&["miter", "round", "bevel"])),
        ]),
    TagSpec::new("custom", &[]).with_sandbox_tag(SandboxTags::CUSTOM),
];

pub(crate) fn builtin_tag(tag: &str) -> Option<&'static TagSpec> {
    BUILTIN_TAGS.iter().find(|spec| spec.tag == tag)
}

/// Properties with a variable suffix. Material parameters require aligned byte offsets.
pub const PATTERNED_PROPS: &[PropSpec] = &[
    PropSpec::new("class:*", Bool),
    PropSpec::new("context-slot:*", Any),
    PropSpec::new("on-*", Text),
    PropSpec::new("cue-*", Asset),
    PropSpec::new("material-param.float.*", Scalar),
    PropSpec::new("material-param.vec4.*", Value(ValueKind::Vec4)),
];

pub(crate) fn context_slot_key(name: &str) -> Option<&str> {
    name.strip_prefix("context-slot:")
        .filter(|key| !key.is_empty() && !key.chars().any(char::is_whitespace))
}

/// Returns the kind of an authored property, including registered extension properties.
/// An empty tag looks up properties shared by possible matches of a class or part selector.
pub fn property_kind(tag: &str, name: &str, registered: &[TagSpec]) -> Option<PropType> {
    let name = canonical_property(tag, name);
    if tag == "host_slot" && name == "id" {
        return None;
    }
    if material::UniformField::from_key(name).is_some() {
        return Some(Any);
    }
    if tag.is_empty() {
        return general_kind(name)
            .or_else(|| tag_property_kind(BUILTIN_TAGS, tag, name))
            .or_else(|| tag_property_kind(registered, tag, name))
            .or_else(|| (name == "text").then_some(Text))
            .or_else(|| patterned_kind(name));
    }
    tag_property_kind(registered, tag, name)
        .or_else(|| {
            (tag == "render-slot" && name == RENDER_SLOT_ID.name).then_some(RENDER_SLOT_ID.kind)
        })
        .or_else(|| general_kind(name))
        .or_else(|| tag_property_kind(BUILTIN_TAGS, tag, name))
        .or_else(|| patterned_kind(name))
}

fn tag_property_kind(tags: &[TagSpec], tag: &str, name: &str) -> Option<PropType> {
    if tag.is_empty() {
        return tags
            .iter()
            .find_map(|spec| spec.authored_property_kind(name));
    }
    registered_tag(tags, tag)?.authored_property_kind(name)
}

pub(crate) fn registered_tag<'a>(tags: &'a [TagSpec], name: &str) -> Option<&'a TagSpec> {
    let mut matches = tags.iter().filter(|spec| spec.matches_name(name));
    let first = matches.next()?;
    matches.all(|spec| spec.same_id(first)).then_some(first)
}

fn patterned_kind(name: &str) -> Option<PropType> {
    let spec = PATTERNED_PROPS.iter().find(|spec| {
        name.strip_prefix(spec.name.trim_end_matches('*'))
            .is_some_and(|suffix| !suffix.is_empty())
    })?;
    (!name.starts_with("material-param.") || MaterialParam::from_name(name).is_some())
        .then_some(())?;
    (!name.starts_with("context-slot:") || context_slot_key(name).is_some()).then_some(spec.kind)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// The resolved domain and optional edge expansion of one property.
pub struct PropSchema<'a> {
    /// Canonical name used after resolving aliases.
    pub name: &'a str,
    /// Domain admitted by this property.
    pub kind: PropType,
    /// Physical edge and logical alternatives for an edge shorthand.
    pub edge: Option<(&'a str, &'static [&'static str; 6])>,
}

impl<'a> PropSchema<'a> {
    /// Looks up the canonical domain and edge expansion for a property on a tag.
    pub fn lookup(tag: &str, name: &'a str) -> Self {
        let name = canonical_property(tag, name);
        let edge = edges(name);
        let kind = match name {
            "duration" | "delay" => Scalar,
            "text" | "item" | "haptic" => Text,
            _ => property_kind(tag, name, &[])
                .or_else(|| tag_property_kind(BUILTIN_TAGS, "", name))
                .unwrap_or(Any),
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
        "color-matrix" => "filter",
        "focusable" => "focus-mode",
        name => name,
    }
}

/// Authored aliases that resolve to a property on the supplied tag.
pub fn property_aliases<'a>(
    tag: &'a str,
    canonical: &'a str,
) -> impl Iterator<Item = &'static str> + 'a {
    [
        "bg",
        "color",
        "align",
        "text",
        "label",
        "value",
        "path",
        "atlas",
        "focusable",
        "color-matrix",
    ]
    .into_iter()
    .filter(move |&alias| alias != canonical && canonical_property(tag, alias) == canonical)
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
        "border-start-start-radius" => Some("radius-top-start"),
        "border-start-end-radius" => Some("radius-top-end"),
        "border-end-end-radius" => Some("radius-bottom-end"),
        "border-end-start-radius" => Some("radius-bottom-start"),
        _ => None,
    }
}

pub(crate) fn is_text_tag(tag: &str) -> bool {
    matches!(
        tag,
        "text" | "rich_text" | "button" | "text_input" | "text-input" | "text_area" | "text-area"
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
        "padding-x" | "margin-x" | "inset-x" => Some(true),
        "padding-y" | "margin-y" | "inset-y" => Some(false),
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
                "radius-top-start",
                "radius-top-end",
                "radius-bottom-end",
                "radius-bottom-start",
                "radius-top-left",
                "radius-top-right",
                "radius-bottom-right",
                "radius-bottom-left",
            ],
        ),
        _ => return None,
    };
    (name == group
        || (group == "radius" && matches!(name, "radius-start" | "radius-end"))
        || sides.contains(&name))
    .then_some((group, sides))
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
        if group == "radius" {
            let matches = name == group
                || name == side
                || (name == "radius-start" && matches!(index, 0 | 3))
                || (name == "radius-end" && matches!(index, 1 | 2));
            return matches.then_some((index, side, false));
        }
        let horizontal = !matches!(index, 2 | 3);
        let shorthand = name == group || axis == Some(horizontal);
        (shorthand || name == side).then_some((index, side, shorthand && index >= 4))
    });
    Some((group, targets))
}
