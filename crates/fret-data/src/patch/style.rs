mod gpu;
mod text_effect;

use std::{hash::BuildHasher, sync::Arc};

use fret_core::behaviors::MaterialParam;
use fret_core::layout::{InlineEdgePrecedence, Length, Overflow};
use fret_core::text::{TextDirection, TextStyle};
use fret_core::{ChangeSource, NodeId, NodeKind, NodeStyle, PseudoState, SeatId, TreeId, UiTree};
use fret_render::{TextureFit, UvRect};
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};

use super::{
    CompiledModule, CustomPropSpec, CustomTagSpec, MountedNode, NodeStyleState, Property,
    PropertyValue, canonical_property, is_text_tag,
};
use super::{
    expand::{PropertyWinner, selector_key},
    reconcile::ActiveProps,
};
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintNode as Node, Parsed as Result, SourceSpan, SpanCheck,
    UiBlueprint, fail, invalid, literal_string, namespace_segment,
};
use crate::expr::CompiledExpr as Expr;
use crate::macros::{accessors, data_records};
use crate::motion::{
    Effect, Effects, Keyframes, TRANSFORM_PROPERTIES, authored_spatial_scalar,
    authored_transform_number,
};
use crate::schema::{edge_targets, property_kind, replacement_for};
use crate::store::{BindingExpr, DataStore, MountToken};
use crate::value::{PathId, UiValue, ValueKind, is_system_token};
use UiValue::{I64, Null};

type Specificity = (u8, usize, u32, bool);

data_records! { [] pub(super) struct Selector {
    pub(super) tag: SmolStr, parts: Vec<(bool, SmolStr)>, part: Option<SmolStr>,
    attrs: Vec<(SmolStr, Option<SmolStr>)>, class_bits: u64, rtl: bool,
    pub(super) states: PseudoState, pub(super) specificity: Specificity,
} }
impl Selector {
    fn from_text(mut selector: &str) -> Option<Self> {
        let tag = take_name(&mut selector);
        let tag = if tag == "*" { "" } else { tag };
        if !tag.is_empty() && !namespace_segment(tag) {
            return None;
        }
        let mut parts = Vec::new();
        let mut attrs = Vec::new();
        let mut part = None;
        let mut rtl = false;
        let mut states = PseudoState::empty();
        while !selector.is_empty() {
            if let Some(tail) = selector.strip_prefix("::part(") {
                let (name, next) = tail.split_once(')')?;
                if part.is_some() || !namespace_segment(name) {
                    return None;
                }
                part = Some(SmolStr::new(name));
                selector = next;
                continue;
            }
            let (marker, tail) = selector.split_at_checked(1)?;
            selector = tail;
            if marker == "[" {
                let (spec, next) = selector.split_once(']')?;
                selector = next;
                let (name, value) = match spec.split_once('=') {
                    Some((name, value)) => {
                        let value = value.trim();
                        let quote = value.chars().next().filter(|ch| matches!(ch, '\'' | '"'))?;
                        let value = value.strip_prefix(quote)?.strip_suffix(quote)?;
                        (name.trim(), Some(SmolStr::new(value)))
                    }
                    None => (spec.trim(), None),
                };
                if !namespace_segment(name) {
                    return None;
                }
                attrs.push((canonical_property(tag, name).into(), value));
                continue;
            }
            let name = take_name(&mut selector);
            if !namespace_segment(name) {
                return None;
            }
            if matches!(marker, "." | "#") {
                parts.push((marker == "#", SmolStr::new(name)));
                continue;
            }
            if marker != ":" {
                return None;
            }
            states |= match name {
                "rtl" => {
                    rtl = true;
                    PseudoState::empty()
                }
                "hover" => PseudoState::HOVERED,
                "active" => PseudoState::ACTIVE,
                "focus" => PseudoState::FOCUSED,
                "focus-visible" => PseudoState::FOCUS_VISIBLE,
                "engaged" => PseudoState::ENGAGED,
                "focus-within" => PseudoState::FOCUS_WITHIN,
                "focus-visible-within" => PseudoState::FOCUS_VISIBLE_WITHIN,
                "disabled" => PseudoState::DISABLED,
                "drag-over" => PseudoState::DRAG_OVER,
                "checked" => PseudoState::CHECKED,
                "selected" => PseudoState::SELECTED,
                "invalid" => PseudoState::INVALID,
                "read-only" => PseudoState::READ_ONLY,
                "indeterminate" => PseudoState::INDETERMINATE,
                "open" => PseudoState::OPEN,
                "exiting" => PseudoState::EXITING,
                _ => return None,
            };
        }
        let ids = parts.iter().filter(|(id, _)| *id).count();
        let class_bits = parts
            .iter()
            .filter(|(id, _)| !*id)
            .fold(0, |bits, (_, name)| bits | class_bit(name));
        Some(Self {
            specificity: (
                state_priority(states),
                ids,
                (parts.len() - ids + attrs.len()) as u32
                    + states.bits().count_ones()
                    + u32::from(rtl),
                !tag.is_empty() || part.is_some(),
            ),
            tag: tag.into(),
            parts,
            part,
            attrs,
            class_bits,
            rtl,
            states,
        })
    }
    accessors! {
        fn matches(&self, tag: &str, node: &NodeStyleState) -> bool = (self.tag.is_empty() || self.tag == tag)
            && (!self.rtl || node.rtl)
            && self.part.as_deref().is_none_or(|part| node.part.as_deref() == Some(part))
            && node.class_bits & self.class_bits == self.class_bits
            && self.parts.iter().all(|(is_id, name)| {
                if *is_id { node.selector_id.as_ref() == Some(name) } else { node.classes.contains(name) }
            }) && self.attrs.iter().all(|(name, expected)| node.attrs.iter().any(|(attr, value)|
                attr == name && *value != Null && expected.as_ref().is_none_or(|expected| attribute_eq(value, expected))));
    }

    /// Dynamic values can match any predicate on that property. Pseudo states can change at runtime.
    pub(super) fn could_match<T>(&self, node: &Node, properties: &[PropertyWinner<'_, T>]) -> bool {
        if !self.tag.is_empty() && self.tag != node.tag {
            return false;
        }
        let property = |name: &str| {
            properties
                .iter()
                .find_map(|(field, _, entry, _)| (*field == name).then_some(*entry))
        };
        let field_matches = |entry: &Entry, expected: Option<&str>| match &entry.value {
            crate::PropExpr::Literal(value) => {
                *value != Null && expected.is_none_or(|value_text| attribute_eq(value, value_text))
            }
            _ => true,
        };
        let class_matches = |entry: &Entry, name: &str| match &entry.value {
            crate::PropExpr::Literal(value) => value
                .as_str()
                .is_some_and(|classes| classes.split_whitespace().any(|class| class == name)),
            _ => true,
        };
        self.part.as_ref().is_none_or(|part| {
            property("part").is_some_and(|entry| field_matches(entry, Some(part)))
        }) && self.parts.iter().all(|(id, name)| {
            if *id {
                return selector_key(node, properties) == Some(name.as_str());
            }
            property(&format_smolstr!("class:{name}")).is_some_and(|entry| match &entry.value {
                crate::PropExpr::Literal(value) => *value == UiValue::Bool(true),
                _ => true,
            }) || ["class", "@caller-class"]
                .into_iter()
                .any(|field| property(field).is_some_and(|entry| class_matches(entry, name)))
        }) && self.attrs.iter().all(|(name, expected)| {
            property(name).is_some_and(|entry| field_matches(entry, expected.as_deref()))
        })
    }
}

pub(in crate::patch) fn selector_variants(selector: &str) -> Option<Vec<(String, Option<String>)>> {
    Some(
        Selector::from_text(selector)?
            .attrs
            .into_iter()
            .map(|(name, value)| (name.to_string(), value.map(|value| value.to_string())))
            .collect(),
    )
}

fn take_name<'a>(selector: &mut &'a str) -> &'a str {
    let offset = selector
        .find(['.', '#', ':', '['])
        .unwrap_or(selector.len());
    let (name, rest) = selector.split_at(offset);
    *selector = rest;
    name
}

fn class_bit(name: &str) -> u64 {
    1 << (FxBuildHasher.hash_one(name) & 63)
}

fn attribute_eq(value: &UiValue, expected: &str) -> bool {
    match value {
        UiValue::Str(text) => text.as_ref() == expected,
        UiValue::Bool(flag) => expected.parse::<bool>() == Ok(*flag),
        UiValue::I64(number) => expected.parse::<i64>() == Ok(*number),
        UiValue::F64(number) => expected.parse::<f64>() == Ok(*number),
        _ => false,
    }
}

impl NodeStyleState {
    pub(super) fn add_classes(&mut self, classes: &str) {
        for name in classes.split_whitespace() {
            let bit = class_bit(name);
            if self.class_bits & bit == 0 || !self.classes.iter().any(|class| class == name) {
                self.classes.push(name.into());
                self.class_bits |= bit;
            }
        }
    }
}

pub(super) fn selector_state(
    program: &CompiledModule,
    store: &mut DataStore,
    props: &[Property],
    (limit, node): (Option<usize>, Option<(TreeId, NodeId)>),
    state: &mut NodeStyleState,
) {
    state.classes.clear();
    state.class_bits = 0;
    state.attrs.clear();
    for Property(name, value, _, _) in props {
        let evaluate = |store: &mut DataStore| {
            if let Some((tree, id)) = node
                && let PropertyValue::Bound(expr) = value
                && expr.self_metrics() != 0
            {
                if let Some(value) = store.published_layout_binding(tree, id, name, expr) {
                    return value.clone();
                }
                let metrics = store.layout_sample(tree, id);
                return store
                    .evaluate_node_binding(expr, (limit.unwrap_or(usize::MAX), metrics))
                    .unwrap_or(Null);
            }
            value.evaluate(store, limit)
        };
        match name.as_str() {
            "class" | "@caller-class" => {
                let value = evaluate(store);
                if let Some(text) = value.as_str() {
                    state.add_classes(text);
                }
            }
            name if name.starts_with("class:") => {
                if evaluate(store) == UiValue::Bool(true) {
                    state.add_classes(&name[6..]);
                }
            }
            "part" => state.part = evaluate(store).as_str().map(SmolStr::new),
            "direction" if program.rtl_rules => match evaluate(store).as_str() {
                Some("rtl") => state.rtl = true,
                Some("ltr") => state.rtl = false,
                _ => {}
            },
            _ => {}
        }
        if program.selector_attrs.contains(name) {
            let next = evaluate(store);
            if let Some((_, value)) = state.attrs.iter_mut().find(|(attr, _)| attr == name) {
                *value = next;
            } else {
                state.attrs.push((name.clone(), next));
            }
        }
    }
}

fn state_priority(states: PseudoState) -> u8 {
    if states.contains(PseudoState::DISABLED) {
        4
    } else if states.contains(PseudoState::ACTIVE) {
        3
    } else if states.contains(PseudoState::HOVERED) {
        2
    } else {
        u8::from(!states.is_empty())
    }
}

data_records! {
    [] pub(super) struct Rule {
        pub(super) selector: Selector, pub(super) file: u32, pub(super) exported: bool,
        pub(super) span: SourceSpan,
        pub(super) properties: Vec<(Node, Option<Effect>)>,
    }
    [Default] pub(super) struct Theme { pub(super) sheet: StyleSheet, pub(super) tokens: FxHashMap<SmolStr, Entry>, }
    [Default] pub(super) struct StyleSheet {
        pub(super) rules: Vec<Rule>, ids: FxHashMap<SmolStr, Vec<usize>>, classes: FxHashMap<SmolStr, Vec<usize>>,
        tags: FxHashMap<SmolStr, Vec<usize>>, parts: FxHashMap<SmolStr, Vec<usize>>,
        attrs: FxHashMap<SmolStr, Vec<usize>>, universal: Vec<usize>,
    }
}

impl Rule {
    pub(super) fn visible_in(
        &self,
        program: &CompiledModule,
        file: u32,
        named_theme: bool,
    ) -> bool {
        self.file == file
            || self.exported
                && (program.visible_from(file, self.file)
                    || named_theme
                        && program.source.namespace(file) == program.source.namespace(self.file))
    }
}

impl StyleSheet {
    fn push(&mut self, rule: Rule) {
        let index = self.rules.len();
        let selector = &rule.selector;
        let primary = selector
            .parts
            .iter()
            .find(|(is_id, _)| *is_id)
            .or_else(|| selector.parts.first());
        let bucket = if let Some(part) = &selector.part {
            self.parts.entry(part.clone()).or_default()
        } else {
            match primary {
                Some((true, name)) => self.ids.entry(name.clone()).or_default(),
                Some((false, name)) => self.classes.entry(name.clone()).or_default(),
                None if !selector.tag.is_empty() => {
                    self.tags.entry(selector.tag.clone()).or_default()
                }
                None => selector
                    .attrs
                    .first()
                    .map_or(&mut self.universal, |(name, _)| {
                        self.attrs.entry(name.clone()).or_default()
                    }),
            }
        };
        bucket.push(index);
        self.rules.push(rule);
    }

    pub(super) fn matching<'a>(
        &'a self,
        tag: &str,
        node: &super::NodeStyleState,
        visible: impl Fn(&Rule) -> bool,
        out: &mut SmallVec<[(usize, &'a Rule); 8]>,
    ) {
        let begin = out.len();
        let mut visit = |ids: Option<&Vec<usize>>| {
            out.extend(ids.into_iter().flatten().filter_map(|&index| {
                let rule = &self.rules[index];
                (visible(rule) && rule.selector.matches(tag, node)).then_some((index, rule))
            }));
        };
        visit(node.selector_id.as_ref().and_then(|key| self.ids.get(key)));
        visit(node.part.as_ref().and_then(|key| self.parts.get(key)));
        visit(self.tags.get(tag));
        visit(Some(&self.universal));
        for class in &node.classes {
            visit(self.classes.get(class));
        }
        for (name, _) in &node.attrs {
            visit(self.attrs.get(name));
        }
        out[begin..].sort_unstable_by_key(|&(index, rule)| (rule.selector.specificity, index));
        let mut write = begin;
        for read in begin..out.len() {
            if write == begin || out[write - 1].0 != out[read].0 {
                out[write] = out[read];
                write += 1;
            }
        }
        out.truncate(write);
    }

    pub(super) fn selector_attrs(&self, out: &mut FxHashSet<SmolStr>) {
        out.extend(
            self.rules
                .iter()
                .flat_map(|rule| rule.selector.attrs.iter().map(|(name, _)| name.clone())),
        );
    }

    pub(super) fn has_selector_attribute(
        &self,
        tag: &str,
        name: &str,
        visible: impl Fn(&Rule) -> bool,
    ) -> bool {
        self.rules.iter().any(|rule| {
            visible(rule)
                && (rule.selector.tag.is_empty() || rule.selector.tag == tag)
                && rule.selector.attrs.iter().any(|(attr, _)| attr == name)
        })
    }

    pub(super) fn uses_rtl(&self) -> bool {
        self.rules.iter().any(|rule| rule.selector.rtl)
    }
}

impl CompiledModule {
    pub(super) fn has_visible_selector_attribute(&self, file: u32, tag: &str, name: &str) -> bool {
        self.base
            .sheet
            .has_selector_attribute(tag, name, |rule| rule.visible_in(self, file, false))
            || self.themes.values().any(|theme| {
                theme
                    .sheet
                    .has_selector_attribute(tag, name, |rule| rule.visible_in(self, file, true))
            })
    }
}

impl Theme {
    pub(super) fn add(
        &mut self,
        source: &UiBlueprint,
        node: &Node,
        keyframes: &Keyframes,
        custom_tags: &[CustomTagSpec],
    ) -> Result<()> {
        if node.tag != "style" {
            return self.add_token(source, node);
        }
        let name = node.name()?;
        let selector = Selector::from_text(name)
            .ok_or_else(|| invalid(node.span, format!("invalid style selector `{name}`")))?;
        for (name, _) in &selector.attrs {
            validate_authored_name(name, node.span)?;
        }
        let properties = node
            .children
            .iter()
            .map(|node| {
                let name = canonical_property(&selector.tag, &node.tag);
                validate_authored_name(name, node.span)?;
                let effect = Effect::style(node, source, keyframes)?;
                if effect.is_none() {
                    if property_kind(&selector.tag, name, custom_tags).is_none() {
                        return fail(node.span, format!("unknown style property `{}`", node.tag));
                    }
                    node.require_arg(0)?;
                }
                Ok((node.clone(), effect))
            })
            .collect::<Result<_>>()?;
        self.sheet.push(Rule {
            selector,
            file: node.span.file_id,
            exported: node.exported,
            span: node.span,
            properties,
        });
        Ok(())
    }
    fn add_token(&mut self, source: &UiBlueprint, node: &Node) -> Result<()> {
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
        let name = source.canonical_token(node.span.file_id, &name);
        self.tokens.insert(name.into(), entry.clone());
        Ok(())
    }
    accessors! {
        pub(super) fn token_entries(&self) -> impl Iterator<Item = (&str, &Entry)> = self.tokens.iter().map(|(name, entry)| (name.as_str(), entry));
    }
}
type Resolved = (UiValue, Option<BindingExpr>);
impl PropertyValue {
    accessors! {
        pub(super) fn path(&self) -> Option<PathId> = match self {
            Self::Bound(BindingExpr::Direct(path)) => Some(*path),
            Self::Bound(BindingExpr::Expr(expr)) => expr.source_path(),
            _ => None,
        };
        pub(super) fn evaluate(&self, store: &mut DataStore, limit: Option<usize>) -> UiValue = match self {
            Self::Literal(value) => value.clone(),
            Self::Bound(expr) => store.evaluate_binding(expr, limit.unwrap_or(usize::MAX)).unwrap_or(Null),
            Self::Declaration(..) => Null,
        };
        fn resolve(&self, store: &mut DataStore, defer: bool, seed: Option<UiValue>, inputs: (usize, [f32; 4])) -> Resolved = match self {
            Self::Literal(value) => (value.clone(), defer.then(|| Expr::literal(value.clone()).into())),
            Self::Bound(expr) => {
                let seed = seed.filter(|_| expr.self_metrics() == 0 || inputs.1 == [0.0; 4]);
                let value = seed.unwrap_or_else(|| store.evaluate_node_binding(expr, inputs).unwrap_or(Null));
                (value, Some(expr.clone()))
            }
            Self::Declaration(..) => unreachable!("motion declarations have no property value"),
        };
    }
}
fn cascade_edge((value, expr): &mut Resolved, (incoming, binding): &Resolved, clear: bool) {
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
                let bad_kind = |value| ValueKind::from(&coerce_kind(value, kind)) != kind;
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

pub(super) fn validate_authored_name(
    name: &str,
    span: fret_core::semantics::SourceSpan,
) -> Result<()> {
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
    if let Some(valid) = gpu::valid(name, value)
        .or_else(|| valid_w2b_typography(name, value))
        .or_else(|| layout_value(name, value))
    {
        return valid;
    }
    match name {
        "id" if render_slot => *value == Null || render_slot_id(value).is_some(),
        "blend-mode" | "clip-path" | "fit" | "perspective" | "rotate-x" | "rotate-y" | "skew-x"
        | "skew-y" | "translate-z" => valid_authored_value(name, value),
        _ => true,
    }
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
        "stretch-shrink" => matches!(value.length(), Some(Length::Px(_))),
        "isolate-layer" | "clip-children" | "secret" | "aria-expanded" => value.as_bool().is_some(),
        "placeholder" | "test-id" | "aria-live" | "vertical-align" => value.as_str().is_some(),
        "pointer-filter" | "scroll-axis" | "box-shadow" | "gradient" | "shadow-blur"
        | "inset-shadow-blur" | "blend-mode" | "clip-path" => {
            NodeStyle::default().apply_property(name, value)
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
        "box-shadow" | "shadow-offset" | "gradient" => {
            patch_quad_shorthand(tree, id, props, name, value)
        }
        "text-effect" => Some(text_effect::patch(tree, id, value)),
        _ => font_width_ratio(name, value).map(|ratio| {
            tree.node_mut(id)
                .is_ok_and(|mut node| node.apply_property(name, &ratio))
        }),
    })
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
    if name != "box-shadow" && overrides.peek().is_none() {
        return None;
    }

    let mut resolved = NodeStyle::default();
    if !resolved.apply_property(name, value) {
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

pub(super) fn refresh_node(
    tree: &mut UiTree,
    store: &mut DataStore,
    id: NodeId,
    node: &mut MountedNode,
    mount: (MountToken, &CompiledModule),
    initialize: bool,
    seeds: &mut [Option<UiValue>],
) {
    let watched = node
        .rules
        .iter()
        .fold(PseudoState::empty(), |states, rule| states | rule.2);
    tree.watch_pseudo(id, watched);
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
    let mut kind = spec
        .and_then(|spec| spec.default_kind)
        .map_or_else(|| kind(tag, node.button_container), |make| make());
    let focusable = spec
        .and_then(|spec| spec.default_focusable)
        .unwrap_or_else(|| {
            matches!(tag, "button" | "toggle" | "dropdown" | "drag_number")
                || tag != "text" && is_text_tag(tag)
        });
    let mut style = NodeStyle::default().with(|style| {
        style.focus_mode = if focusable {
            fret_core::FocusMode::All
        } else if node.text_selectable {
            fret_core::FocusMode::Click
        } else {
            fret_core::FocusMode::None
        };
        if matches!(tag, "scroll_view" | "scroll-view") {
            style.overflow_y = Overflow::Scroll;
        }
    });
    let mut text = TextStyle::default().with(|style| {
        style.direction = TextDirection::Inherit;
    });
    let editing = tree.is_text_editing(id);
    let mut effects = Effects::default();
    let mut edges_resolved = FxHashMap::default();
    let mut edge_order = [[0; 4]; 4];
    let max_bytes = node.max_string_bytes.unwrap_or(usize::MAX);
    let inputs = (max_bytes, store.layout_sample(tree.id(), id));
    let mut ordinary = SmallVec::<[_; 8]>::new();
    for (index, Property(name, prop, _, _)) in node.properties() {
        let name = name.as_str();
        let seed = seeds.get_mut(index).and_then(Option::take);
        if let PropertyValue::Declaration(_, effect) = prop {
            effects.apply(effect, |name| store.action_interner_mut().intern(name));
        } else if name == "border-width" {
            for (_, side, _) in edge_targets(name).expect("known border group").1 {
                edges_resolved.remove(side);
            }
            ordinary.retain(|(key, _, _)| *key != name);
            ordinary.push((name, prop, seed));
        } else if let Some((group, targets)) = edge_targets(name) {
            let incoming = prop.resolve(store, false, seed, inputs);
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
                let default = if physical || group == "inset" || group == "border-width" {
                    Null
                } else {
                    I64(0)
                };
                cascade_edge(
                    edges_resolved.entry(side).or_insert((default, None)),
                    &incoming,
                    clear_physical,
                );
                if let Some(order) = order.as_mut()
                    && let Some(edge) = [0, 1, 4, 5].iter().position(|&value| value == side_index)
                {
                    order[edge] = index + 1;
                }
            }
        } else {
            ordinary.retain(|(key, _, _)| {
                *key != name
                    && !quad_shorthand_overrides(name, key)
                    && (name != "gap" || !matches!(*key, "row-gap" | "column-gap"))
            });
            ordinary.push((name, prop, seed));
        }
    }
    effects.finish();
    let empty = Effects::default();
    let old_effects = node.effects.as_deref().unwrap_or(&empty);
    let animation_changed = !tree.pseudo_state(id).contains(PseudoState::EXITING)
        && (old_effects.animation != effects.animation
            || initialize && effects.animation.is_some());
    let effects_changed = *old_effects != effects;
    let transitions = if initialize { &empty } else { &effects };
    transitions.set_transitions(tree, id, old_effects);
    if animation_changed && old_effects.animation.is_some() {
        tree.set_animation(id, None);
    }
    effects.set_cues(tree, id, old_effects);
    let mut bindings = SmallVec::<[_; 2]>::new();
    let mut values = ActiveProps::new();
    let mut proposed_part = None;
    let material = ordinary
        .iter()
        .position(|(name, _, _)| *name == "material")
        .map(|index| ordinary.remove(index));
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
    let resolved = material
        .into_iter()
        .chain(ordinary.into_iter().rev())
        .chain(quad_properties)
        .map(|(name, prop, seed)| {
            let (mut value, expr) = prop.resolve(store, name == "value" && editing, seed, inputs);
            if expr.is_some() && !valid_compositing_binding(name, &value, tag == "render-slot") {
                value = store
                    .mount_changes(mount)
                    .and_then(|active| active.prop(id, name))
                    .cloned()
                    .unwrap_or(Null);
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
        let _ = style.apply_property(name, &value);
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
    if let (NodeKind::Icon(icon), Some(NodeKind::Icon(previous))) = (&mut kind, tree.kind(id)) {
        icon.reuse_mask(previous);
    }
    style.inline_edge_precedence = edge_order.map(InlineEdgePrecedence::from_order);
    values[first_quad..].rotate_left(quad_count);
    values[..non_quad_count].sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    let is_text = matches!(kind, NodeKind::Text(_));
    let has_text = kind.text_content().is_some();
    let is_sprite = matches!(kind, NodeKind::Sprite { .. });
    let was_sprite = matches!(tree.kind(id), Some(NodeKind::Sprite { .. }));
    if editing && !is_text {
        let _ = tree.cancel_text_editing(id);
    }
    if !is_text || !editing {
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
        let (old, value) = (find_prop(active.props(id), name), find_prop(&values, name));
        if old != value || animation_changed && old_effects.animates(property) {
            let _ = tree
                .node_mut(id)
                .is_ok_and(|mut node| node.apply_property(name, value.unwrap_or(&Null)));
        }
    }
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
    if animation_changed && let Some(animation) = effects.animation.as_deref().cloned() {
        if should_defer_animation(tree, id, &values) {
            tree.defer_animation(id, animation, source_kind, seat);
        } else {
            tree.set_animation_for_seat(id, Some(animation), source_kind, seat);
        }
    }
    let changes = store.mount_changes_mut(mount);
    changes.replace(id, values, effects_changed);
    if let Some(value) = proposed_part {
        changes.update_binding(id, "part", &value, false);
    }
    store.replace_owned_bindings(tree, id, bindings, Some((mount, node.max_string_bytes)));
    if effects_changed {
        node.effects = (effects != empty).then(|| Box::new(effects));
    }
}

pub(super) fn should_defer_animation(tree: &UiTree, id: NodeId, values: &ActiveProps) -> bool {
    let value = |name| find_prop(values, name).and_then(UiValue::as_str);
    let popup = value("part") == Some("popup");
    let layer = matches!(
        value("layer"),
        Some("persistent" | "popover" | "menu" | "modal" | "tooltip")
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
