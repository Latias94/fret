pub(crate) mod gpu;
pub(crate) mod text_effect;

use std::{iter::successors, sync::Arc};

use fret_core::behaviors::MaterialParam;
use fret_core::layout::{InlineEdgePrecedence, LayoutDirection, Length, Overflow};
use fret_core::text::{TextDirection, TextStyle};
use fret_core::{ChangeSource, NodeId, NodeKind, NodeStyle, PseudoState, SeatId, TreeId, UiTree};
use fret_render::{TextureFit, UvRect};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};

use super::reconcile::ActiveProps;
use super::{
    CompiledModule, CustomPropSpec, CustomTagSpec, MountedNode, Property, PropertyValue,
    canonical_property, is_text_tag,
};
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintNode as Node, Parsed as Result, SourceSpan, SpanCheck,
    UiBlueprint, fail, literal_string,
};
use crate::expr::{CompiledExpr as Expr, NodeMetrics};
use crate::macros::accessors;
use crate::motion::{
    Effects, TRANSFORM_PROPERTIES, animation_delay, authored_spatial_scalar,
    authored_transform_number,
};
use crate::schema::{edge_targets, replacement_for};
use crate::store::{BindingExpr, DataStore, MountToken};
use crate::value::{PathId, UiValue, ValueKind, is_system_token};
use UiValue::{I64, Null};

pub(super) fn resolve_part(
    store: &mut DataStore,
    props: &[Property],
    max_string_bytes: Option<usize>,
) -> Option<SmolStr> {
    props
        .iter()
        .rfind(|Property(name, ..)| name == "part")?
        .1
        .evaluate(store, max_string_bytes)
        .as_str()
        .map(SmolStr::new)
}

pub(super) fn direction_override(tree: &UiTree, node: NodeId) -> Option<bool> {
    match tree.authored_layout_direction(node)? {
        LayoutDirection::Inherit => None,
        LayoutDirection::Ltr => Some(false),
        LayoutDirection::Rtl => Some(true),
    }
}

pub(super) fn inherited_rtl(tree: &UiTree, node: Option<NodeId>, fallback: bool) -> bool {
    successors(node, |&id| tree.layout_parent(id))
        .find_map(|id| direction_override(tree, id))
        .unwrap_or(fallback)
}

#[derive(Debug, Default)]
pub(super) struct Theme {
    pub(super) tokens: FxHashMap<SmolStr, Entry>,
}

impl Theme {
    pub(super) fn add_token(&mut self, source: &UiBlueprint, node: &Node) -> Result<()> {
        if node.tag == "tokens" {
            return node
                .children
                .iter()
                .try_for_each(|n| self.add_token(source, n));
        }
        let entry = node.require_arg(0)?;
        let tag = node.tag.strip_prefix('$').unwrap_or(&node.tag);
        let name = format_smolstr!("${tag}");
        node.span
            .ensure(!is_system_token(&name), "system tokens are read-only")?;
        if source.token_is_shadowed(node.span) {
            return Ok(());
        }
        let name = if node.flag("@token-override") {
            source.token_override(node.span, &name)?
        } else {
            source.token_declaration_at(node.span, &name)
        };
        if !self
            .tokens
            .get(name.as_ref())
            .is_some_and(|previous| source.token_override_shadows(previous.span, entry.span))
        {
            self.tokens.insert(name.into(), entry.clone());
        }
        Ok(())
    }
    accessors! {
        pub(super) fn token_entries(&self) -> impl Iterator<Item = (&str, &Entry)> = self.tokens.iter().map(|(name, entry)| (name.as_str(), entry));
    }
}

pub(super) fn property_group(name: &str) -> &str {
    if name.starts_with("aria-") || matches!(name, "role" | "label" | "description") {
        return "semantics";
    }
    if name.starts_with("font-")
        || name.starts_with("text-") && name != "text-color" && name != "text-shadow"
    {
        return "typography";
    }
    if edge_targets(name).is_some() || is_layout_length(name) || name.starts_with("flex-") {
        return "layout";
    }
    if visual_property(name) || name.starts_with("border-") || name.starts_with("shadow-") {
        return "paint";
    }
    match name {
        "radius" | "gradient" | "texture" | "tint" | "background-clip" => "paint",
        "align-items" | "align-self" | "align-content" | "justify-content" | "display"
        | "overflow" | "overflow-x" | "overflow-y" | "direction" | "aspect-ratio" => "layout",
        "pointer-filter" | "hit-slop" | "focus-mode" | "cursor" | "transform" | "scale"
        | "translate-x" | "translate-y" | "rotation" | "z-index" | "visibility" => "hit",
        "secret" => "privacy",
        "blend-mode" | "backdrop-blur" | "isolate-layer" | "backdrop-saturation" => "compositing",
        _ => name,
    }
}

fn visual_property(name: &str) -> bool {
    matches!(
        name,
        "opacity"
            | "background"
            | "background-image"
            | "text-color"
            | "border-color"
            | "ring-color"
            | "ring-width"
            | "ring-offset"
            | "shadow"
            | "box-shadow"
            | "text-shadow"
            | "outline-color"
            | "outline-width"
            | "outline-offset"
            | "filter"
    )
}
type Resolved = (UiValue, Option<BindingExpr>);
impl PropertyValue {
    accessors! {
        pub(super) fn path(&self) -> Option<PathId> = match self {
            Self::Bound(expr) => expr.source_path(),
            _ => None,
        };
        pub(super) fn evaluate(&self, store: &mut DataStore, limit: Option<usize>) -> UiValue =
            self.try_evaluate(store, limit).unwrap_or(Null);
        pub(super) fn try_evaluate(&self, store: &mut DataStore, limit: Option<usize>) -> std::result::Result<UiValue, crate::expr::EvalError> = match self {
            Self::Literal(value) => Ok(value.clone()),
            Self::Bound(expr) => store.evaluate_binding(expr, limit.unwrap_or(usize::MAX)),
            Self::Declaration(..) => Ok(Null),
        };
        fn resolve(&self, store: &mut DataStore, defer: bool, seed: Option<UiValue>, inputs: (usize, NodeMetrics), target: (TreeId, NodeId, &str)) -> Resolved = match self {
            Self::Literal(value) => (value.clone(), defer.then(|| Expr::literal(value.clone()).into())),
            Self::Bound(expr) => {
                let seed = seed.filter(|_| expr.self_metrics() == 0 || inputs.1 == NodeMetrics::default());
                let value = seed.unwrap_or_else(|| match store.evaluate_node_binding(expr, inputs) {
                    Ok(value) => value,
                    Err(crate::expr::EvalError::Arithmetic(_)) => store.last_good_binding(target, expr).cloned().unwrap_or(Null),
                    Err(_) => Null,
                });
                (value, Some(expr.clone()))
            }
            Self::Declaration(..) => unreachable!("motion declarations have no property value"),
        };
    }
}
fn resolve_edge((value, expr): &mut Resolved, (incoming, binding): &Resolved, clear: bool) {
    let valid = valid_edge_length(incoming);
    if let Some(binding) = binding {
        let shared = |binding| match binding {
            BindingExpr::Direct(path) => Arc::new(Expr::Direct(path)),
            BindingExpr::Expr(expr) => expr,
        };
        *expr = Some(
            Expr::length_or(
                &shared(binding.clone()),
                expr.take().map(shared),
                value,
                clear,
            )
            .into(),
        );
    } else if valid {
        *expr = None;
    }
    if valid {
        *value = if clear { Null } else { incoming.clone() };
    }
}

pub(crate) fn valid_edge_length(value: &UiValue) -> bool {
    if fret_core::layout::CalcLengths::has_expression_tag(value) {
        return fret_core::layout::CalcLengths::is_expression(value);
    }
    match value.length() {
        Some(Length::MinContent | Length::MaxContent) => false,
        Some(_) => true,
        None => value
            .as_str()
            .is_some_and(|text| NodeStyle::default().calc_length(text).is_some()),
    }
}

pub(super) fn is_layout_length(name: &str) -> bool {
    matches!(
        name,
        "width"
            | "height"
            | "min-width"
            | "min-height"
            | "max-width"
            | "max-height"
            | "flex-basis"
            | "gap"
            | "row-gap"
            | "column-gap"
            | "hit-slop"
    ) || crate::schema::edges(name).is_some()
}

fn layout_value(name: &str, value: &UiValue) -> Option<bool> {
    (is_layout_length(name)
        || matches!(
            name,
            "aspect-ratio"
                | "grid-auto-columns"
                | "grid-auto-rows"
                | "grid-auto-flow"
                | "grid-column"
                | "grid-row"
                | "grid-template-columns"
                | "grid-template-rows"
                | "justify-items"
                | "justify-self"
                | "align-content"
                | "position"
                | "scroll-mode"
                | "overflow-anchor"
                | "reveal-height"
                | "reveal-width"
        ))
    .then(|| NodeStyle::default().apply_property(name, value))
}

accessors! {
    pub(super) fn parse_literal(value: &UiValue) -> Option<UiValue> = literal_string(value.as_str()?)?;
}
pub(crate) fn coerce_kind(value: UiValue, kind: ValueKind) -> UiValue {
    if kind == ValueKind::Length
        && value != Null
        && let Some(length) = value.length()
    {
        return UiValue::Length(length);
    }
    if matches!(kind, ValueKind::Length | ValueKind::Color)
        && let Some(parsed) = parse_literal(&value)
        && ValueKind::from(&parsed) == kind
    {
        return parsed;
    }
    value
}
impl CustomTagSpec {
    accessors! {
        pub(super) fn kind(self, name: &str) -> Option<ValueKind> = self.property(name)?.kind.value_kind();
    }
    pub(super) fn validate(&self, module: &CompiledModule, node: &Node) -> Result<()> {
        let tag = self.tag;
        let authored = |name| {
            let expected = canonical_property(tag, name);
            node.entries
                .iter()
                .rfind(|entry| prop_name(tag, entry.field()).0 == expected)
        };
        for &CustomPropSpec {
            name,
            kind,
            required,
        } in self.props
        {
            if let Some(entry) = authored(name) {
                let bad_kind = |value| crate::expr::value_kind(&coerce_kind(value, kind)) != kind;
                if module
                    .expression(entry)
                    .and_then(Expr::constant)
                    .cloned()
                    .or_else(|| entry.literal())
                    .is_some_and(bad_kind)
                {
                    return fail(
                        entry.span,
                        format!("`{tag}` property `{name}` requires {kind:?}"),
                    );
                }
            } else if required {
                return fail(node.span, format!("`{tag}` requires `{name}`"));
            }
        }
        for prop in self.properties.iter().filter(|prop| prop.required) {
            if authored(prop.name).is_none() {
                return fail(node.span, format!("`{tag}` requires `{}`", prop.name));
            }
        }
        Ok(())
    }
}

accessors! {
    pub(super) fn prop_name<'a>(tag: &str, name: &'a str) -> (&'a str, bool) =
        (canonical_property(tag, name), name.starts_with("bind:"));
    pub(super) fn text_input_multiline(tag: &str) -> Option<bool> = match tag {
        "text_input" | "text-input" => Some(false),
        "text_area" | "text-area" => Some(true),
        _ => None,
    };
}
accessors! {
pub(super) fn kind(tag: &str, button_container: bool) -> NodeKind = {
    use NodeKind::*;
    match tag {
        tag if !button_container && is_text_tag(tag) => Text(SmolStr::default()),
        "icon" => Icon(empty_icon()),
        "sprite" | "nine_slice" => Sprite { texture: Default::default(), uv: UvRect::FULL, nine_slice: None },
        "viewport" => Viewport { texture: Default::default(), uv: UvRect::FULL, interactive: false, fit: TextureFit::Contain },
        "render-slot" => RenderSlot { id: 0 },
        "custom" => NodeKind::custom(Default::default()),
        _ => Box,
    }
};
}
fn empty_icon() -> fret_render::Icon {
    static EMPTY: std::sync::OnceLock<fret_render::Icon> = std::sync::OnceLock::new();
    EMPTY.get_or_init(|| fret_render::Icon::new([])).clone()
}

fn validate_authored_name(name: &str, span: fret_core::semantics::SourceSpan) -> Result<()> {
    if name.starts_with("material-param.") && MaterialParam::from_name(name).is_none() {
        return fail(
            span,
            "expected a material parameter type and aligned byte offset in 0..64",
        );
    }
    if (name == "context-slot" || name.starts_with("context-slot:"))
        && crate::schema::context_slot_key(name).is_none()
    {
        return fail(span, "expected `context-slot:<key>` with a nonempty key");
    }
    if let Some(replacement) = replacement_for(name) {
        return fail(span, format!("`{name}` was removed. Use {replacement}"));
    }
    Ok(())
}

pub(super) fn validate_authored_property(
    name: &str,
    span: SourceSpan,
    custom_tag: Option<CustomTagSpec>,
) -> Result<()> {
    validate_authored_name(name, span)?;
    let guidance = match name {
        "src" => "Use `texture` on sprites and viewports.",
        "font-src" => "Register the font in the host and select it with `font-family`.",
        _ => return Ok(()),
    };
    if custom_tag.is_some_and(|tag| tag.property(name).is_some()) {
        return Ok(());
    }
    fail(
        span,
        format!("`{name}` requires a registered tag property. {guidance}"),
    )
}

pub(super) fn validate_render_slot_id(value: &UiValue, span: SourceSpan) -> Result<()> {
    span.ensure(
        render_slot_id(value).is_some(),
        "`render-slot` property `id` requires a u32 integer (0..=4294967295)",
    )
}

fn render_slot_id(value: &UiValue) -> Option<u32> {
    u32::try_from(value.as_i64()?).ok()
}

pub(crate) fn valid_compositing_binding(name: &str, value: &UiValue, render_slot: bool) -> bool {
    if name == "display" && value.as_str() == Some("contents") {
        return false;
    }
    if let Some(valid) = gpu::valid(name, value)
        .or_else(|| valid_w2b_typography(name, value))
        .or_else(|| layout_value(name, value))
    {
        return valid;
    }
    match name {
        "id" if render_slot => *value == Null || render_slot_id(value).is_some(),
        "animation-delay" | "blend-mode" | "clip-path" | "fit" | "perspective" | "rotate-x"
        | "rotate-y" | "skew-x" | "skew-y" | "transform-origin" | "translate-z" => {
            valid_authored_value(name, value)
        }
        _ => true,
    }
}

pub(crate) fn valid_filter(value: &UiValue) -> bool {
    gpu::valid("filter", value) == Some(true)
}

pub(super) fn valid_authored_value(name: &str, value: &UiValue) -> bool {
    if let Some(param) = MaterialParam::from_name(name) {
        return param.authored_value(value).is_some();
    }
    if *value == Null {
        return true;
    }
    if let Some(valid) = gpu::valid(name, value)
        .or_else(|| valid_w2b_typography(name, value))
        .or_else(|| super::text_config::valid(name, value))
        .or_else(|| layout_value(name, value))
    {
        return valid;
    }
    if let Some(property) = authored_spatial_scalar(name) {
        return authored_transform_number(property, value).is_some()
            || name == "rotation"
                && matches!(value, UiValue::Length(fret_core::layout::Length::Px(px)) if px.is_finite());
    }
    match name {
        "animation-delay" => animation_delay(value).is_some(),
        "transform-origin" => transform_origin(value).is_some(),
        "stretch-shrink" => matches!(value.length(), Some(Length::Px(_))),
        "isolate-layer" | "clip-children" | "secret" | "aria-expanded" | "aria-hidden" => {
            value.as_bool().is_some()
        }
        "placeholder" | "test-id" | "aria-live" | "vertical-align" => value.as_str().is_some(),
        "pointer-filter" | "touch-action" | "scroll-axis" | "box-shadow" | "gradient"
        | "shadow-blur" | "inset-shadow-blur" | "blend-mode" | "clip-path" => {
            apply_node_style_property(&mut NodeStyle::default(), name, value)
        }
        "font-features"
        | "font-style"
        | "font-variant-numeric"
        | "font-variations"
        | "line-height"
        | "text-box-trim"
        | "text-decoration"
        | "text-decoration-color"
        | "text-decoration-thickness"
        | "text-shadow-color"
        | "text-shadow-offset-x"
        | "text-shadow-offset-y"
        | "text-stroke-color"
        | "text-stroke-width"
        | "text-underline-offset" => TextStyle::default().apply_property(name, value),
        "fit" => matches!(value.as_str(), Some("fill" | "contain" | "cover")),
        "inset-scale" => kind("sprite", false).apply_property(name, value),
        "view-box" | "stroke-linecap" | "stroke-linejoin" => {
            kind("icon", false).apply_property(name, value)
        }
        _ => true,
    }
}

fn valid_w2b_typography(name: &str, value: &UiValue) -> Option<bool> {
    if name == "text-effect" {
        return Some(text_effect::parse(value).is_some());
    }
    matches!(
        name,
        "overflow-wrap"
            | "word-break"
            | "white-space"
            | "word-spacing"
            | "font-width"
            | "text-overflow"
            | "visible-chars"
            | "visible-ratio"
            | "visible-chars-mode"
            | "caret-color"
            | "selection-color"
            | "placeholder-color"
    )
    .then(|| *value == Null || apply_text_property(&mut TextStyle::default(), name, value))
}

fn font_width_ratio(name: &str, value: &UiValue) -> Option<UiValue> {
    match (name, value) {
        ("font-width", UiValue::Length(Length::Percent(percent))) => {
            Some(UiValue::F64(f64::from(*percent) / 100.0))
        }
        _ => None,
    }
}

fn apply_text_property(style: &mut TextStyle, name: &str, value: &UiValue) -> bool {
    if name == "text-effect" {
        let Some(effect) = text_effect::parse(value) else {
            return false;
        };
        style.text_effect = effect;
        return true;
    }
    style.apply_property(
        name,
        font_width_ratio(name, value).as_ref().unwrap_or(value),
    )
}

fn quad_shorthand_overrides(name: &str, previous: &str) -> bool {
    match name {
        "box-shadow" => previous.starts_with("shadow-") || previous.starts_with("inset-shadow-"),
        "shadow-offset" => matches!(previous, "shadow-offset-x" | "shadow-offset-y"),
        "gradient" => matches!(
            previous,
            "gradient-angle" | "gradient-start" | "gradient-end"
        ),
        _ => false,
    }
}

pub(super) fn shorthand_overrides(name: &str, previous: &str) -> bool {
    quad_shorthand_overrides(name, previous)
        || name == "gap" && matches!(previous, "row-gap" | "column-gap")
        || name == "transform-origin" && matches!(previous, "origin-x" | "origin-y")
}

fn overlapping_quad_property(name: &str) -> bool {
    matches!(name, "box-shadow" | "gradient")
        || name.starts_with("shadow-")
        || name.starts_with("inset-shadow-")
        || name.starts_with("gradient-")
}

pub(super) fn patch_style_binding(
    tree: &mut UiTree,
    id: NodeId,
    props: &[(SmolStr, UiValue)],
    name: &str,
    value: &UiValue,
) -> Option<bool> {
    gpu::patch_binding(tree, id, props, name, value).or_else(|| match name {
        "transform-origin" | "origin-x" | "origin-y" => Some(apply_transform_origin(
            tree,
            id,
            |key| find_prop(props, key),
            |key| {
                if key == name {
                    Some(value)
                } else {
                    find_prop(props, key)
                }
            },
        )),
        "box-shadow" | "shadow-offset" | "gradient" => {
            patch_quad_shorthand(tree, id, props, name, value)
        }
        "radius" => patch_radius_shorthand(tree, id, props, value),
        "radius-top-left"
        | "radius-top-right"
        | "radius-bottom-right"
        | "radius-bottom-left"
        | "radius-top-start"
        | "radius-top-end"
        | "radius-bottom-end"
        | "radius-bottom-start" => patch_radius_corner(tree, id, props, name, value),
        "text-effect" => Some(text_effect::patch(tree, id, value)),
        _ => font_width_ratio(name, value).map(|ratio| {
            tree.node_mut(id)
                .is_ok_and(|mut node| node.apply_property(name, &ratio))
        }),
    })
}

fn lower_gradient(value: &UiValue) -> Option<fret_render::Gradient> {
    use fret_render::{Color, Gradient, GradientColorSpace, GradientStop, MAX_GRADIENT_STOPS};
    let text = value.as_str()?.strip_suffix(')')?;
    let (angle, body) = if let Some(body) = text.strip_prefix("linear-gradient(") {
        let (angle, body) = body.split_once("rad, ")?;
        let angle = angle.parse::<f32>().ok().filter(|v| v.is_finite())?;
        (Some(angle), body)
    } else {
        (None, text.strip_prefix("radial-gradient(")?)
    };
    let mut stops = SmallVec::<[GradientStop; 4]>::new();
    let mut previous = 0.0;
    for stop in body.split(", ") {
        let (channels, offset) = stop.strip_prefix("linear-rgba(")?.split_once(')')?;
        let mut parts = channels.split_whitespace();
        let parse = |s: &str| s.parse::<f32>().ok().filter(|v| v.is_finite());
        let (r, g, b) = (
            parse(parts.next()?)?,
            parse(parts.next()?)?,
            parse(parts.next()?)?,
        );
        if parts.next()? != "/" {
            return None;
        }
        let a = parse(parts.next()?).filter(|a| (0.0..=1.0).contains(a))?;
        if parts.next().is_some() || stops.len() == MAX_GRADIENT_STOPS {
            return None;
        }
        let offset = if offset.is_empty() {
            f32::NAN
        } else {
            previous = parse(offset.strip_prefix(' ')?)?
                .clamp(0.0, 1.0)
                .max(previous);
            if parse(offset.trim())? != previous {
                return None;
            }
            previous
        };
        stops.push(GradientStop {
            color: Color::from_linear(r, g, b, a),
            offset,
        });
    }
    let last = stops.len().checked_sub(1)?;
    if last == 0 {
        return None;
    }
    if stops[0].offset.is_nan() {
        stops[0].offset = 0.0;
    }
    if stops[last].offset.is_nan() {
        stops[last].offset = 1.0;
    }
    let mut start = 0;
    while start < last {
        let end = (start + 1..=last).find(|&i| !stops[i].offset.is_nan())?;
        let first = stops[start].offset;
        let increment = (stops[end].offset - first) / (end - start) as f32;
        for (index, stop) in stops[start + 1..end].iter_mut().enumerate() {
            stop.offset = first + increment * (index + 1) as f32;
        }
        start = end;
    }
    let color_space = GradientColorSpace::Linear;
    Some(if let Some(angle) = angle {
        Gradient::Linear {
            angle,
            stops,
            color_space,
        }
    } else {
        Gradient::Radial {
            center: [0.5; 2],
            radius: [0.5; 2],
            stops,
            color_space,
        }
    })
}

pub(super) fn apply_node_style_property(
    style: &mut NodeStyle,
    name: &str,
    value: &UiValue,
) -> bool {
    if name == "gradient"
        && let Some(gradient) = lower_gradient(value)
    {
        style
            .decoration
            .get_or_insert_with(Default::default)
            .gradient = Some(gradient);
        return true;
    }
    style.apply_property(name, value)
}

fn transform_origin(value: &UiValue) -> Option<[f32; 2]> {
    if let Some(point) = value.as_vec2() {
        return point.into_iter().all(f32::is_finite).then_some(point);
    }
    let mut words = value.as_str()?.split_ascii_whitespace();
    let first = words.next()?;
    let second = words.next().unwrap_or("center");
    if words.next().is_some() {
        return None;
    }
    let position = |word: &str, horizontal: bool| {
        let fraction = match (word, horizontal) {
            ("center", _) => 0.5,
            ("left", true) | ("top", false) => 0.0,
            ("right", true) | ("bottom", false) => 1.0,
            _ => word.strip_suffix('%')?.parse::<f32>().ok()? / 100.0,
        };
        fraction.is_finite().then_some(fraction)
    };
    let axes =
        |horizontal, vertical| Some([position(horizontal, true)?, position(vertical, false)?]);
    axes(first, second).or_else(|| axes(second, first))
}

fn apply_transform_origin<'a>(
    tree: &mut UiTree,
    id: NodeId,
    previous: impl Fn(&str) -> Option<&'a UiValue>,
    current: impl Fn(&str) -> Option<&'a UiValue>,
) -> bool {
    let old_pair = previous("transform-origin").and_then(transform_origin);
    let new_pair = current("transform-origin").and_then(transform_origin);
    let mut explicit = new_pair.is_some();
    let mut watched = old_pair.is_some() || explicit;
    let mut changed = false;
    for (axis, name) in ["origin-x", "origin-y"].into_iter().enumerate() {
        let old = previous(name)
            .cloned()
            .or_else(|| old_pair.map(|pair| UiValue::F64(pair[axis].into())));
        let new = current(name)
            .cloned()
            .or_else(|| new_pair.map(|pair| UiValue::F64(pair[axis].into())));
        explicit |= new.as_ref().is_some_and(|value| *value != Null);
        watched |= old.is_some() || new.is_some();
        if old != new {
            changed |= tree
                .node_mut(id)
                .is_ok_and(|mut node| node.apply_property(name, new.as_ref().unwrap_or(&Null)));
        }
    }
    if watched {
        changed |= tree
            .set_transform_origin_explicit(id, explicit)
            .unwrap_or(false);
    }
    changed
}

pub(super) fn patch_quad_shorthand(
    tree: &mut UiTree,
    id: NodeId,
    props: &[(SmolStr, UiValue)],
    name: &str,
    value: &UiValue,
) -> Option<bool> {
    let mut overrides = props
        .iter()
        .filter(|(other, _)| quad_shorthand_overrides(name, other))
        .peekable();
    if name != "box-shadow"
        && overrides.peek().is_none()
        && !(name == "gradient" && lower_gradient(value).is_some())
    {
        return None;
    }

    let mut resolved = NodeStyle::default();
    if !apply_node_style_property(&mut resolved, name, value) {
        return Some(false);
    }
    for (other, value) in overrides {
        let _ = resolved.apply_property(other, value);
    }
    let next = resolved.decoration.unwrap_or_default();
    let Ok(mut node) = tree.node_mut(id) else {
        return Some(false);
    };
    if name == "shadow-offset" {
        let offset = next
            .shadows
            .first()
            .map_or([0.0; 2], |shadow| shadow.offset);
        return Some(node.apply_property(name, &UiValue::Vec2(offset)));
    }

    let mut patched = false;
    let result = node.edit_style(|style| {
        let decoration = style.decoration.get_or_insert_with(Default::default);
        patched = if name == "box-shadow" {
            let old = std::mem::replace(&mut decoration.shadows, next.shadows);
            old != decoration.shadows
        } else {
            let old = std::mem::replace(&mut decoration.gradient, next.gradient);
            old != decoration.gradient
        };
        if *decoration == Default::default() {
            style.decoration = None;
        }
    });
    Some(result.is_ok() && patched)
}

fn patch_radius_shorthand(
    tree: &mut UiTree,
    id: NodeId,
    props: &[(SmolStr, UiValue)],
    value: &UiValue,
) -> Option<bool> {
    if !props.iter().any(|(other, _)| other.starts_with("radius-")) {
        return None;
    }
    let mut resolved = NodeStyle::default();
    if !apply_node_style_property(&mut resolved, "radius", value) {
        return Some(false);
    }
    for (other, other_value) in props {
        if matches!(
            other.as_str(),
            "radius-top-left" | "radius-top-right" | "radius-bottom-right" | "radius-bottom-left"
        ) {
            let _ = apply_node_style_property(&mut resolved, other, other_value);
        }
    }
    let Ok(mut node) = tree.node_mut(id) else {
        return Some(false);
    };
    let mut patched = false;
    let result = node.edit_style(|style| {
        patched = style.corners != resolved.corners;
        style.corners = resolved.corners;
    });
    Some(result.is_ok() && patched)
}

fn patch_radius_corner(
    tree: &mut UiTree,
    id: NodeId,
    props: &[(SmolStr, UiValue)],
    name: &str,
    value: &UiValue,
) -> Option<bool> {
    if !props
        .iter()
        .any(|(other, _)| other.starts_with("radius-") && other != name)
    {
        return None;
    }
    let mut probe = NodeStyle::default();
    if !apply_node_style_property(&mut probe, name, value) {
        return Some(false);
    }
    let Ok(mut node) = tree.node_mut(id) else {
        return Some(false);
    };
    let mut patched = false;
    let result = node.edit_style(|style| {
        let previous = (style.corners, style.logical_corners);
        let wins = style.corner_physical_wins;
        if apply_node_style_property(style, name, value) {
            style.corner_physical_wins = wins;
            patched = (style.corners, style.logical_corners) != previous;
        }
    });
    Some(result.is_ok() && patched)
}

pub(super) fn refresh_node(
    tree: &mut UiTree,
    store: &mut DataStore,
    id: NodeId,
    node: &mut MountedNode,
    mount: (MountToken, &CompiledModule),
    initialize: bool,
    seeds: &mut [Option<UiValue>],
) {
    refresh_node_with_origin(
        tree,
        store,
        id,
        node,
        mount,
        (initialize, (ChangeSource::Programmatic, SeatId::PRIMARY)),
        seeds,
    );
}

pub(super) fn refresh_node_for_input(
    tree: &mut UiTree,
    store: &mut DataStore,
    id: NodeId,
    node: &mut MountedNode,
    mount: (MountToken, &CompiledModule),
    origin: (ChangeSource, SeatId),
) {
    refresh_node_with_origin(tree, store, id, node, mount, (false, origin), &mut []);
}

pub(super) fn default_overflow(program: &CompiledModule, tag: &str) -> Option<[Overflow; 2]> {
    program
        .custom_tag(tag)
        .and_then(|spec| spec.default_overflow)
        .or_else(|| {
            matches!(tag, "scroll_view" | "scroll-view")
                .then_some([Overflow::Visible, Overflow::Scroll])
        })
}

fn refresh_node_with_origin(
    tree: &mut UiTree,
    store: &mut DataStore,
    id: NodeId,
    node: &mut MountedNode,
    (mount, program): (MountToken, &CompiledModule),
    (initialize, (source_kind, seat)): (bool, (ChangeSource, SeatId)),
    seeds: &mut [Option<UiValue>],
) {
    let tag = node.tag.as_str();
    let spec = program.custom_tag(tag);
    let presence = node.presence;
    store.mount_changes_mut(mount).set_presence(id, presence);
    let mut kind = spec
        .and_then(|spec| spec.default_kind)
        .map_or_else(|| kind(tag, node.button_container), |make| make());
    let focusable = spec
        .and_then(|spec| spec.default_focusable)
        .unwrap_or_else(|| tag != "text" && is_text_tag(tag));
    let overflow = default_overflow(program, tag);
    let mut style = NodeStyle::default().with(|style| {
        style.focus_mode = if focusable {
            fret_core::FocusMode::All
        } else if node.text_selectable {
            fret_core::FocusMode::Click
        } else {
            fret_core::FocusMode::None
        };
        if let Some([horizontal, vertical]) = overflow {
            style.overflow_x = horizontal;
            style.overflow_y = vertical;
        }
    });
    let mut text = TextStyle::default().with(|style| {
        style.direction = TextDirection::Inherit;
    });
    let editing = tree.is_text_editing(id);
    let frozen = tree.is_exiting_subtree(id);
    let mut effects = Effects::default();
    let mut edges_resolved = FxHashMap::default();
    let mut edge_order = [[0; 4]; 4];
    let mut corner_order = [[0; 4]; 2];
    let max_bytes = node.max_string_bytes.unwrap_or(usize::MAX);
    let inputs = (max_bytes, store.layout_sample(tree.id(), id));
    let mut ordinary = SmallVec::<[_; 8]>::new();
    for (index, Property(name, prop, _)) in node.properties() {
        let name = name.as_str();
        let seed = seeds.get_mut(index).and_then(Option::take);
        if let PropertyValue::Declaration(_, effect) = prop {
            effects.apply(effect);
        } else if matches!(name, "border-width" | "radius") {
            for (_, side, _) in edge_targets(name).expect("known shorthand group").1 {
                edges_resolved.remove(side);
            }
            if name == "radius" {
                corner_order = [[0; 4]; 2];
            } else {
                edge_order[3] = [0; 4];
            }
            ordinary.retain(|(key, _, _)| *key != name);
            ordinary.push((name, prop, seed));
        } else if let Some((group, targets)) = edge_targets(name) {
            let incoming = prop.resolve(store, false, seed, inputs, (tree.id(), id, name));
            let order = match group {
                "padding" => Some(&mut edge_order[0]),
                "margin" => Some(&mut edge_order[1]),
                "inset" => Some(&mut edge_order[2]),
                "border-width" => Some(&mut edge_order[3]),
                _ => None,
            };
            let mut order = order;
            for (side_index, side, clear_physical) in targets {
                let physical = side_index >= 4;
                let default = if physical || matches!(group, "inset" | "border-width" | "radius") {
                    Null
                } else {
                    I64(0)
                };
                resolve_edge(
                    edges_resolved.entry(side).or_insert((default, None)),
                    &incoming,
                    clear_physical,
                );
                if group == "radius" {
                    let (row, slot) = match side_index {
                        0 => (0, 0),
                        1 => (0, 1),
                        4 => (0, 2),
                        5 => (0, 3),
                        3 => (1, 0),
                        2 => (1, 1),
                        7 => (1, 2),
                        6 => (1, 3),
                        _ => unreachable!(),
                    };
                    corner_order[row][slot] = index + 1;
                } else if let Some(order) = order.as_mut()
                    && let Some(edge) = [0, 1, 4, 5].iter().position(|&value| value == side_index)
                {
                    order[edge] = index + 1;
                }
            }
        } else {
            ordinary.retain(|(key, _, _)| *key != name && !shorthand_overrides(name, key));
            ordinary.push((name, prop, seed));
        }
    }
    let owns_axis = |axis| ordinary.iter().any(|(name, _, _)| *name == axis);
    if owns_axis("origin-x") && owns_axis("origin-y") {
        ordinary.retain(|(name, _, _)| *name != "transform-origin");
    }
    let mut bindings = SmallVec::<[_; 2]>::new();
    let mut values = ActiveProps::new();
    let mut proposed_part = None;
    let material = ordinary
        .iter()
        .position(|(name, _, _)| *name == "material")
        .map(|index| ordinary.remove(index));
    let material_layout = material
        .as_ref()
        .and_then(|_| program.type_tables.material_layout(tag));
    store
        .mount_changes_mut(mount)
        .set_material_layout(id, material_layout);
    if material_layout.is_none() {
        let _ = tree.set_material_paint_lease(id, None);
    }
    let mut quad_properties = SmallVec::<[_; 4]>::new();
    ordinary.retain_mut(|(name, prop, seed)| {
        if overlapping_quad_property(name) {
            quad_properties.push((*name, *prop, seed.take()));
            false
        } else {
            true
        }
    });
    let first_quad = usize::from(material.is_some()) + ordinary.len();
    let quad_count = quad_properties.len();
    let non_quad_count = first_quad + edges_resolved.len();
    if frozen {
        let active = store.mount_changes(mount).expect("active mount");
        for (&name, (value, binding)) in &mut edges_resolved {
            if binding.is_some()
                && let Some(previous) = active.prop(id, name)
            {
                value.clone_from(previous);
            }
        }
    }
    let mut material_paint_lease = None;
    let resolved = material
        .into_iter()
        .chain(ordinary.into_iter().rev())
        .chain(quad_properties)
        .map(|(name, prop, seed)| {
            if frozen
                && Some(name) != presence.map(|presence| presence.primary)
                && let PropertyValue::Bound(expr) = prop
                && let Some(value) = store
                    .mount_changes(mount)
                    .and_then(|active| active.prop(id, name))
            {
                return (name, (value.clone(), Some(expr.clone())));
            }
            let (mut value, expr) = prop.resolve(
                store,
                name == "value" && editing,
                seed,
                inputs,
                (tree.id(), id, name),
            );
            if expr.is_some() && !valid_compositing_binding(name, &value, tag == "render-slot") {
                value = store
                    .mount_changes(mount)
                    .and_then(|active| active.prop(id, name))
                    .cloned()
                    .unwrap_or(Null);
            }
            if name == "material"
                && !frozen
                && let Some(layout) = material_layout
            {
                let lease = store
                    .resolve_material(&value, prop.path(), layout)
                    .unwrap_or_default();
                if lease.is_none() {
                    value = I64(0);
                }
                material_paint_lease = Some(lease);
            }
            (name, (value, expr))
        });
    for (name, (mut value, expr)) in resolved.chain(edges_resolved) {
        if let Some(param) = MaterialParam::from_name(name)
            && let Some(typed) = param.authored_value(&value)
        {
            value = typed;
        }
        let _ = kind.apply_property(name, &value);
        let _ = apply_node_style_property(&mut style, name, &value);
        let _ = apply_text_property(&mut text, name, &value);
        if let Some(expr) = expr {
            bindings.push((name.into(), expr, Some(value.clone())));
        }
        if name == "part" && value.as_str() != node.style.part.as_deref() {
            let current = node.style.part.as_deref().map_or(Null, UiValue::from);
            proposed_part = Some(std::mem::replace(&mut value, current));
        }
        values.push((name.into(), value));
    }
    if let Some(lease) = material_paint_lease {
        let _ = tree.set_material_paint_lease(id, lease);
    }
    if tag == "rich_text" {
        super::rich_text::apply(tree, id, find_prop(&values, "value").unwrap_or(&Null));
        if let Some(current) = tree.kind(id) {
            kind = current.clone();
        }
    }
    if let (NodeKind::Icon(icon), Some(NodeKind::Icon(previous))) = (&mut kind, tree.kind(id)) {
        icon.reuse_mask(previous);
    }
    style.inline_edge_precedence = edge_order.map(InlineEdgePrecedence::from_order);
    style.corner_physical_wins = corner_order.map(|[start, end, left, right]| {
        let wins = [
            start > 0 && left > start,
            start > 0 && right > start,
            end > 0 && left > end,
            end > 0 && right > end,
        ];
        wins.into_iter()
            .enumerate()
            .fold(0u8, |bits, (bit, win)| bits | (u8::from(win) << bit))
    });
    values[first_quad..].rotate_left(quad_count);
    values[..non_quad_count].sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    effects.set_stagger(find_prop(&values, "animation-delay"));
    effects.finish();
    let empty = Effects::default();
    let old_effects = node.effects.as_deref().unwrap_or(&empty);
    let origin = (source_kind, seat);
    let animation_changed = !tree.pseudo_state(id).contains(PseudoState::EXITING)
        && (!effects.same_animations(old_effects) || initialize && effects.has_animations());
    let effects_changed = *old_effects != effects;
    let transitions = if initialize { &empty } else { &effects };
    transitions.set_transitions(tree, id, old_effects);
    if animation_changed {
        effects.remove_replaced_animations(tree, id, old_effects, origin);
    }
    effects.set_cues(tree, id, old_effects);
    let is_text = matches!(kind, NodeKind::Text(_));
    let has_text = kind.text_content().is_some();
    let is_sprite = matches!(kind, NodeKind::Sprite { .. });
    let was_sprite = matches!(tree.kind(id), Some(NodeKind::Sprite { .. }));
    if editing && !is_text {
        let _ = tree.cancel_text_editing(id);
    }
    let unchanged_text = matches!(&kind, NodeKind::Text(text)
        if !initialize
            && tree.kind(id) == Some(&kind)
            && tree.marked_range_utf16(id).is_none()
            && tree
                .text_edit(id)
                .is_none_or(|edit| edit.draft() == text.as_str()));
    if !is_text || (!editing && !unchanged_text) {
        let mut node = tree.node_mut(id).expect("mounted node");
        node.set_kind(kind).expect("mounted node");
        if is_sprite {
            let _ = node.apply_property("fit", find_prop(&values, "fit").unwrap_or(&Null));
        }
    }
    tree.node_mut(id)
        .and_then(|mut node| node.set_style(style))
        .expect("mounted node");
    if has_text {
        tree.node_mut(id)
            .and_then(|mut node| node.set_text_style(Some(text)))
            .expect("mounted node");
    }
    if is_text {
        tree.set_text_input(id, node.text_edit);
        tree.set_text_selectable(id, node.text_selectable);
    }
    let active = store.mount_changes(mount).expect("active mount");
    gpu::refresh(tree, id, active.props(id), &values, was_sprite);
    {
        let previous = active.props(id);
        let mut target = tree.node_mut(id).expect("mounted node");
        for (name, _) in previous {
            if name.starts_with("material-param.") && find_prop(&values, name).is_none() {
                let _ = target.apply_property(name, &Null);
            }
        }
        for (name, value) in &values {
            if let Some(param) = MaterialParam::from_name(name)
                && (initialize
                    || find_prop(previous, name) != Some(value)
                    || animation_changed
                        && old_effects
                            .animates(fret_core::behaviors::MotionProperty::MaterialParam(param)))
            {
                let _ = target.apply_property(name, value);
            }
        }
    }
    for name in [
        "disabled",
        "selected",
        "checked",
        "read-only",
        "vertical-align",
        "stretch-shrink",
    ] {
        let value = find_prop(&values, name);
        if value.is_some() || find_prop(active.props(id), name).is_some() {
            let _ = tree
                .node_mut(id)
                .is_ok_and(|mut node| node.apply_property(name, value.unwrap_or(&Null)));
        }
    }
    for &(name, property) in TRANSFORM_PROPERTIES {
        if matches!(name, "origin-x" | "origin-y") {
            continue;
        }
        let (old, value) = (find_prop(active.props(id), name), find_prop(&values, name));
        if old != value || animation_changed && old_effects.animates(property) {
            let _ = tree
                .node_mut(id)
                .is_ok_and(|mut node| node.apply_property(name, value.unwrap_or(&Null)));
        }
    }
    apply_transform_origin(
        tree,
        id,
        |name| find_prop(active.props(id), name),
        |name| find_prop(&values, name),
    );
    if initialize {
        // Initialize newly mounted nodes at their authored values before enabling transitions.
        effects.set_transitions(tree, id, &empty);
    }
    if old_effects.exit != effects.exit {
        tree.set_exit_animation(id, effects.exit.clone());
    }
    if old_effects.layout != effects.layout {
        tree.set_layout_transition(id, effects.layout);
    }
    tree.set_action_string_limit(id, node.max_string_bytes);
    if animation_changed {
        effects.play_animations(
            tree,
            id,
            (!initialize).then_some(old_effects),
            should_defer_animation(tree, id, &values),
            origin,
        );
    }
    let changes = store.mount_changes_mut(mount);
    changes.replace(id, values, effects_changed);
    if let Some(value) = proposed_part {
        changes.update_binding(id, "part", &value, false);
    }
    store.replace_owned_bindings(
        tree,
        id,
        bindings,
        Some((mount, node.max_string_bytes)),
        frozen,
    );
    if effects_changed {
        node.effects = (effects != empty).then(|| Box::new(effects));
    }
}

pub(super) fn should_defer_animation(
    tree: &UiTree,
    id: NodeId,
    values: &[(SmolStr, UiValue)],
) -> bool {
    let value = |name| find_prop(values, name).and_then(UiValue::as_str);
    let popup = value("part") == Some("popup");
    let layer = matches!(
        value("layer"),
        Some("persistent" | "popover" | "hover-card" | "menu" | "modal" | "tooltip")
    );
    if tree.layer_surface(id).is_some() {
        tree.layer_waiting_for_placement(id)
    } else {
        popup || layer
    }
}

accessors! {
    pub(super) fn find_prop<'a>(props: &'a [(SmolStr, UiValue)], name: &str) -> Option<&'a UiValue> =
        props.iter().find_map(|(prop, value)| (prop == name).then_some(value));
}
