use std::sync::Arc;

use fret_core::behaviors::MotionProperty;
use fret_core::layout::{InlineEdgePrecedence, Overflow};
use fret_core::text::{TextDirection, TextStyle};
use fret_core::{NodeId, NodeKind, NodeStyle, PseudoState, UiTree};
use fret_render::UvRect;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};

use super::reconcile::ActiveProps;
use super::{
    CompiledModule, CustomPropSpec, CustomTagSpec, MountedNode, Property, PropertyValue,
    canonical_property, is_text_tag,
};
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintNode as Node, Parsed as Result, SpanCheck, UiBlueprint, fail,
    invalid, literal_string, namespace_segment,
};
use crate::expr::CompiledExpr as Expr;
use crate::macros::{accessors, data_records};
use crate::motion::{Effect, Effects, Keyframes, TRANSFORM_PROPERTIES};
use crate::schema::edges;
use crate::store::{BindingExpr, DataStore, MountToken};
use crate::value::{PathId, UiValue, ValueKind, is_system_token};
use UiValue::{I64, Null};

type Specificity = (u8, usize, u32, bool);
pub(super) const OVERFLOW_AXES: [&str; 2] = ["overflow-x", "overflow-y"];

data_records! { [] pub(super) struct Selector {
    tag: SmolStr, parts: Vec<(bool, SmolStr)>, part: Option<SmolStr>,
    pub(super) states: PseudoState, pub(super) specificity: Specificity,
} }
impl Selector {
    fn from_text(selector: &str) -> Option<Self> {
        let (selector, part, tail) = if let Some((prefix, suffix)) = selector.split_once("::part(")
        {
            let (part, tail) = suffix.split_once(')')?;
            let tail = if tail.is_empty() {
                tail
            } else {
                tail.strip_prefix(':')?
            };
            (
                prefix,
                Some(namespace_segment(part).then(|| SmolStr::new(part))?),
                tail,
            )
        } else {
            (selector, None, "")
        };
        let mut terms = selector.split(':');
        let base = terms.next()?;
        let mut states = PseudoState::empty();
        for name in terms.chain(
            (!tail.is_empty())
                .then_some(tail)
                .into_iter()
                .flat_map(|tail| tail.split(':')),
        ) {
            states |= match name {
                "hover" => PseudoState::HOVERED,
                "active" => PseudoState::ACTIVE,
                "focus" => PseudoState::FOCUSED,
                "focus-visible" => PseudoState::FOCUS_VISIBLE,
                "focus-within" => PseudoState::FOCUS_WITHIN,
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
        let mut names = base.split(['.', '#']);
        let tag = names.next()?;
        let tag = if tag == "*" { "" } else { tag };
        ((!selector.is_empty() || part.is_some()) && (tag.is_empty() || namespace_segment(tag)))
            .then_some(())?;
        let markers = base.matches(['.', '#']);
        let parts: Vec<_> = markers
            .zip(names)
            .map(|(marker, name)| {
                namespace_segment(name).then(|| (marker == "#", SmolStr::new(name)))
            })
            .collect::<Option<_>>()?;
        let ids = parts.iter().filter(|(id, _)| *id).count();
        Some(Self {
            specificity: (
                state_priority(states),
                ids,
                (parts.len() - ids) as u32 + states.bits().count_ones(),
                !tag.is_empty() || part.is_some(),
            ),
            tag: tag.into(),
            parts,
            part,
            states,
        })
    }
    accessors! {
        fn matches(&self, tag: &str, node: &super::NodeStyleState) -> bool = (self.tag.is_empty() || self.tag == tag)
            && self.part.as_deref().is_none_or(|part| node.part.as_deref() == Some(part))
            && self.parts.iter().all(|(is_id, name)| {
                if *is_id { node.selector_id.as_ref() == Some(name) } else { node.classes.split_whitespace().any(|class| name == class) }
            });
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
        pub(super) selector: Selector, pub(super) namespace: SmolStr, pub(super) properties: Vec<(Node, Option<Effect>)>,
    }
    [Default] pub(super) struct Theme { pub(super) sheet: StyleSheet, pub(super) tokens: FxHashMap<SmolStr, Entry>, }
    [Default] pub(super) struct StyleSheet {
        pub(super) rules: Vec<Rule>, ids: FxHashMap<SmolStr, Vec<usize>>, classes: FxHashMap<SmolStr, Vec<usize>>,
        tags: FxHashMap<SmolStr, Vec<usize>>, parts: FxHashMap<SmolStr, Vec<usize>>, universal: Vec<usize>,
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
                None => &mut self.universal,
            }
        };
        bucket.push(index);
        self.rules.push(rule);
    }

    pub(super) fn matching<'a>(
        &'a self,
        tag: &str,
        node: &super::NodeStyleState,
        namespace: &str,
        out: &mut SmallVec<[(usize, &'a Rule); 8]>,
    ) {
        let begin = out.len();
        let mut visit = |ids: Option<&Vec<usize>>| {
            out.extend(ids.into_iter().flatten().filter_map(|&index| {
                let rule = &self.rules[index];
                ((rule.namespace == namespace || rule.selector.part.is_some())
                    && rule.selector.matches(tag, node))
                .then_some((index, rule))
            }));
        };
        visit(node.selector_id.as_ref().and_then(|key| self.ids.get(key)));
        visit(node.part.as_ref().and_then(|key| self.parts.get(key)));
        visit(self.tags.get(tag));
        visit(Some(&self.universal));
        for class in node.classes.split_whitespace() {
            visit(self.classes.get(class));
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
}

impl Theme {
    pub(super) fn add(
        &mut self,
        source: &UiBlueprint,
        node: &Node,
        keyframes: &Keyframes,
    ) -> Result<()> {
        if node.tag != "style" {
            return self.add_token(source, node);
        }
        let name = node.name()?;
        let selector = Selector::from_text(name)
            .ok_or_else(|| invalid(node.span, format!("invalid style selector `{name}`")))?;
        let properties = node.children.iter().map(|node| {
            let effect = Effect::style(node, source, keyframes)?;
            if effect.is_none() {
                node.require_arg(0)?;
            }
            Ok((node.clone(), effect))
        });
        self.sheet.push(Rule {
            selector,
            namespace: source.namespace(node.span.file_id).into(),
            properties: properties.collect::<Result<_>>()?,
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
        pub(super) fn path(&self) -> Option<PathId> = match self { Self::Bound(expr) => expr.direct_path(), _ => None };
        fn resolve(&self, store: &mut DataStore, defer: bool, seed: Option<UiValue>, max_bytes: usize) -> Resolved = match self {
            Self::Literal(value) => (value.clone(), defer.then(|| Expr::literal(value.clone()).into())),
            Self::Bound(expr) => {
                let value = seed.unwrap_or_else(|| store.evaluate_binding(expr, max_bytes).unwrap_or(Null));
                (value, Some(expr.clone()))
            }
            Self::Declaration(..) => unreachable!("motion declarations have no property value"),
        };
    }
}
fn cascade_edge((value, expr): &mut Resolved, (incoming, binding): &Resolved, clear: bool) {
    let valid = incoming.length().is_some();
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

accessors! {
    pub(super) fn parse_literal(value: &UiValue) -> Option<UiValue> = literal_string(value.as_str()?)?;
}
pub(super) fn coerce_kind(value: UiValue, kind: ValueKind) -> UiValue {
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
        pub(super) fn kind(self, name: &str) -> Option<ValueKind> = Some(self.props.iter().find(|prop| canonical_property(self.tag, prop.name) == name)?.kind);
    }
    pub(super) fn validate(&self, module: &CompiledModule, node: &Node) -> Result<()> {
        let tag = self.tag;
        for &CustomPropSpec {
            name,
            kind,
            required,
        } in self.props
        {
            let expected = canonical_property(tag, name);
            let found = |entry: &&Entry| prop_name(tag, entry.field()).0 == expected;
            if let Some(entry) = node.entries.iter().rfind(found) {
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
pub(super) fn kind(tag: &str) -> NodeKind = {
    use NodeKind::*;
    match tag {
        tag if is_text_tag(tag) => Text(SmolStr::default()),
        "sprite" | "nine_slice" => Sprite { texture: Default::default(), uv: UvRect::FULL, nine_slice: None },
        "viewport" => Viewport { texture: Default::default(), uv: UvRect::FULL, interactive: false },
        "custom" => NodeKind::custom(Default::default()),
        _ => Box,
    }
};
}
pub(super) fn refresh_node(
    tree: &mut UiTree,
    store: &mut DataStore,
    id: NodeId,
    node: &mut MountedNode,
    mount: MountToken,
    initialize: bool,
    seeds: &mut [Option<UiValue>],
) {
    let tag = node.tag.as_str();
    let mut kind = kind(tag);
    let is_text = matches!(kind, NodeKind::Text(_));
    let focusable =
        matches!(tag, "toggle" | "dropdown" | "drag_number") || tag != "text" && is_text;
    let mut style = NodeStyle::default().with(|style| {
        style.focusable = focusable;
        if matches!(tag, "scroll_view" | "scroll-view") {
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
        }
    });
    let mut text = TextStyle::default().with(|style| {
        style.direction = TextDirection::Inherit;
    });
    let editing = tree.is_text_editing(id);
    let mut effects = Effects::default();
    let mut edges_resolved = FxHashMap::default();
    let mut edge_order = [[0; 4]; 3];
    let max_bytes = node.max_string_bytes.unwrap_or(usize::MAX);
    let mut overflow = [None, None];
    let mut ordinary = SmallVec::<[_; 8]>::new();
    for (index, Property(name, prop, _, _)) in node.properties() {
        let name = name.as_str();
        let seed = seeds.get_mut(index).and_then(Option::take);
        if let PropertyValue::Declaration(_, effect) = prop {
            effects.apply(effect);
        } else if name == "overflow" {
            overflow = [Some((index, prop, seed.clone())), Some((index, prop, seed))];
        } else if let Some(axis) = OVERFLOW_AXES.iter().position(|&axis| axis == name) {
            overflow[axis] = Some((index, prop, seed));
        } else if let Some((group, sides)) = edges(name) {
            let incoming = prop.resolve(store, false, seed, max_bytes);
            let shorthand = name == group;
            let order = &mut edge_order[match group {
                "padding" => 0,
                "margin" => 1,
                _ => 2,
            }];
            let applicable = sides
                .iter()
                .enumerate()
                .filter(|(_, side)| shorthand || name == **side);
            for (side_index, &side) in applicable {
                let physical = side_index >= 4;
                let default = if physical || group == "inset" {
                    Null
                } else {
                    I64(0)
                };
                cascade_edge(
                    edges_resolved.entry(side).or_insert((default, None)),
                    &incoming,
                    shorthand && physical,
                );
                if let Some(edge) = [0, 1, 4, 5].iter().position(|&value| value == side_index) {
                    order[edge] = index + 1;
                }
            }
        } else {
            ordinary.retain(|(key, _, _)| *key != name);
            ordinary.push((name, prop, seed));
        }
    }
    effects.finish();
    let empty = Effects::default();
    let old_effects = node.effects.as_deref().unwrap_or(&empty);
    let animation_changed =
        old_effects.animation != effects.animation || initialize && effects.animation.is_some();
    let effects_changed = *old_effects != effects;
    effects.set_cues(tree, id, old_effects);
    let transitions = if initialize { &empty } else { &effects };
    transitions.set_transitions(tree, id, old_effects);
    if initialize && old_effects.animation.is_some() {
        tree.set_animation(id, None);
    }
    let mut bindings = SmallVec::<[_; 2]>::new();
    let mut values = ActiveProps::new();
    let [x, y] = overflow;
    let x = x.map(|(index, prop, seed)| (index, prop.resolve(store, false, seed, max_bytes)));
    let y = y.map(|(index, prop, seed)| match &x {
        Some((other, value)) if *other == index => value.clone(),
        _ => prop.resolve(store, false, seed, max_bytes),
    });
    let overflow = OVERFLOW_AXES
        .into_iter()
        .zip([x.map(|(_, value)| value), y])
        .filter_map(|(name, value)| Some((name, value?)));
    let material = ordinary
        .iter()
        .position(|(name, _, _)| *name == "material")
        .map(|index| ordinary.remove(index));
    let resolved =
        material
            .into_iter()
            .chain(ordinary.into_iter().rev())
            .map(|(name, prop, seed)| {
                (
                    name,
                    prop.resolve(store, name == "value" && editing, seed, max_bytes),
                )
            });
    for (name, (value, expr)) in resolved.chain(edges_resolved).chain(overflow) {
        let _ = kind.apply_property(name, &value);
        let _ = style.apply_property(name, &value);
        let _ = text.apply_property(name, &value);
        if let Some(expr) = expr {
            bindings.push((name.into(), expr, Some(value.clone())));
        }
        values.push((name.into(), value));
    }
    style.inline_edge_precedence = edge_order.map(InlineEdgePrecedence::from_order);
    values.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    if !animation_changed && let Some(current) = tree.style(id) {
        effects.preserve_animation_style(&mut style, &current);
    }
    let is_text = matches!(kind, NodeKind::Text(_));
    if editing && !is_text {
        let _ = tree.cancel_text_editing(id);
    }
    if !is_text || !editing {
        tree.node_mut(id)
            .and_then(|mut node| node.set_kind(kind))
            .expect("mounted node");
    }
    tree.node_mut(id)
        .and_then(|mut node| node.set_style(style))
        .expect("mounted node");
    if is_text {
        tree.node_mut(id)
            .and_then(|mut node| node.set_text_style(Some(text)))
            .expect("mounted node");
        tree.set_text_input(id, node.text_edit);
        tree.set_text_selectable(id, node.text_selectable);
    }
    let active = store.mount_changes(mount).expect("active mount");
    let disabled = find_prop(&values, "disabled");
    if disabled.is_some() || find_prop(active.props(id), "disabled").is_some() {
        let _ = tree
            .node_mut(id)
            .is_ok_and(|mut node| node.apply_property("disabled", disabled.unwrap_or(&Null)));
    }
    for &(name, property) in TRANSFORM_PROPERTIES {
        if !animation_changed && effects.animates(property) {
            continue;
        }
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
    if animation_changed {
        tree.set_animation(id, effects.animation.as_deref().cloned());
    }
    store
        .mount_changes_mut(mount)
        .replace(id, values, effects_changed);
    tree.set_action_string_limit(id, node.max_string_bytes);
    store.replace_owned_bindings(
        tree,
        id,
        bindings,
        Some((mount, node.max_string_bytes)),
        |name| MotionProperty::from_name(name).is_some_and(|p| effects.animates(p)),
    );
    if effects_changed {
        node.effects = (effects != empty).then(|| Box::new(effects));
    }
}

accessors! {
    pub(super) fn find_prop<'a>(props: &'a [(SmolStr, UiValue)], name: &str) -> Option<&'a UiValue> =
        props.iter().find_map(|(prop, value)| (prop == name).then_some(value));
}
