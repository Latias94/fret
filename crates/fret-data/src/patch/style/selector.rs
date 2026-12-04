use std::hash::BuildHasher;

use fret_core::PseudoState;
use rustc_hash::FxBuildHasher;
use smol_str::{SmolStr, format_smolstr};

use super::{NodeStyleState, RuntimeAttrs};
use crate::blueprint::{BlueprintEntry as Entry, BlueprintNode as Node, namespace_segment};
use crate::patch::{
    canonical_property,
    expand::{PropertyWinner, selector_key},
};
use crate::value::UiValue;

pub(super) type Specificity = (usize, usize, usize);
type Attribute = (SmolStr, Option<SmolStr>);

#[derive(Debug, PartialEq, Eq)]
pub(in crate::patch) struct Selector {
    pub(super) positive: Compound,
    excluded: Vec<Compound>,
    pub(in crate::patch) specificity: Specificity,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Compound {
    pub(super) tag: SmolStr,
    pub(super) parts: Vec<(bool, SmolStr)>,
    pub(super) part: Option<SmolStr>,
    pub(super) attrs: Vec<Attribute>,
    class_bits: u64,
    rtl: bool,
    states: PseudoState,
}

impl Selector {
    pub(super) fn from_text(text: &str) -> Option<Self> {
        let mut input = text.trim();
        let mut excluded = Vec::new();
        let (positive, specificity) = Compound::parse(&mut input, Some(&mut excluded), "")?;
        input.is_empty().then_some(Self {
            positive,
            excluded,
            specificity,
        })
    }

    pub(in crate::patch) fn tag(&self) -> &SmolStr {
        &self.positive.tag
    }

    pub(super) fn potentially_matches(&self, tag: &str, node: &NodeStyleState) -> bool {
        self.positive.matches_static(tag, node)
            && !self
                .excluded
                .iter()
                .any(|exclude| !exclude.is_dynamic() && exclude.matches_static(tag, node))
    }

    pub(super) fn matches_dynamic(
        &self,
        tag: &str,
        node: &NodeStyleState,
        runtime: RuntimeAttrs<'_>,
    ) -> bool {
        self.positive.matches_state(node, runtime)
            && !self.excluded.iter().any(|exclude| {
                exclude.matches_static(tag, node) && exclude.matches_state(node, runtime)
            })
    }

    pub(super) fn is_dynamic(&self) -> bool {
        self.compounds().any(Compound::is_dynamic)
    }

    pub(super) fn watched_states(&self) -> PseudoState {
        self.compounds()
            .fold(PseudoState::empty(), |states, compound| {
                states | compound.states
            })
    }

    pub(super) fn uses_rtl(&self) -> bool {
        self.compounds().any(|compound| compound.rtl)
    }

    pub(super) fn attributes(&self) -> impl Iterator<Item = &Attribute> {
        self.compounds().flat_map(|compound| &compound.attrs)
    }

    pub(in crate::patch) fn uses_caller_class(&self, node: &NodeStyleState) -> bool {
        node.caller_class.as_deref().is_some_and(|caller| {
            self.positive
                .parts
                .iter()
                .any(|(id, name)| !id && caller.split_whitespace().any(|class| class == name))
        })
    }

    fn compounds(&self) -> impl Iterator<Item = &Compound> {
        std::iter::once(&self.positive).chain(&self.excluded)
    }

    /// Dynamic values and runtime state may make any predicate on that property match.
    pub(in crate::patch) fn could_match<T>(
        &self,
        node: &Node,
        properties: &[PropertyWinner<'_, T>],
    ) -> bool {
        let selector = &self.positive;
        if !selector.tag.is_empty() && selector.tag != node.tag {
            return false;
        }
        let property = |name: &str| {
            properties
                .iter()
                .find_map(|(field, _, entry, _)| (*field == name).then_some(*entry))
        };
        let field_matches = |entry: &Entry, expected: Option<&str>| match &entry.value {
            crate::PropExpr::Literal(value) => {
                *value != UiValue::Null && expected.is_none_or(|text| attribute_eq(value, text))
            }
            _ => true,
        };
        let class_matches = |entry: &Entry, name: &str| match &entry.value {
            crate::PropExpr::Literal(value) => value
                .as_str()
                .is_some_and(|classes| classes.split_whitespace().any(|class| class == name)),
            _ => true,
        };
        selector.part.as_ref().is_none_or(|part| {
            property("part").is_some_and(|entry| field_matches(entry, Some(part)))
        }) && selector.parts.iter().all(|(id, name)| {
            if *id {
                return selector_key(node, properties) == Some(name.as_str());
            }
            property(&format_smolstr!("class:{name}")).is_some_and(|entry| match &entry.value {
                crate::PropExpr::Literal(value) => *value == UiValue::Bool(true),
                _ => true,
            }) || ["class", "@caller-class"]
                .into_iter()
                .any(|field| property(field).is_some_and(|entry| class_matches(entry, name)))
        }) && selector.attrs.iter().all(|(name, expected)| {
            runtime_attr(name)
                || property(name).is_some_and(|entry| field_matches(entry, expected.as_deref()))
        })
    }
}

impl Compound {
    fn parse(
        input: &mut &str,
        mut excluded: Option<&mut Vec<Self>>,
        inherited_tag: &str,
    ) -> Option<(Self, Specificity)> {
        let original = *input;
        let tag = if consume(input, "*") {
            ""
        } else {
            take_name(input)
        };
        let attr_tag = if tag.is_empty() { inherited_tag } else { tag };
        let mut selector = Self {
            tag: tag.into(),
            ..Self::default()
        };
        let mut specificity = (0, 0, 0);
        loop {
            if consume(input, "::part(") {
                let name = take_name(input);
                if selector.part.is_some() || !namespace_segment(name) || !consume(input, ")") {
                    return None;
                }
                selector.part = Some(name.into());
            } else if consume(input, ":not(") {
                let excluded = excluded.as_mut()?;
                let mut highest = (0, 0, 0);
                loop {
                    *input = input.trim_start();
                    let (argument, weight) = Self::parse(input, None, attr_tag)?;
                    excluded.push(argument);
                    highest = highest.max(weight);
                    *input = input.trim_start();
                    if !consume(input, ",") {
                        break;
                    }
                }
                if !consume(input, ")") {
                    return None;
                }
                specificity.0 += highest.0;
                specificity.1 += highest.1;
                specificity.2 += highest.2;
            } else if consume(input, "[") {
                selector.attrs.push(attribute(input, attr_tag)?);
                specificity.1 += 1;
            } else if let Some(marker) = input
                .chars()
                .next()
                .filter(|ch| matches!(ch, '.' | '#' | ':'))
            {
                *input = &input[1..];
                let name = take_name(input);
                if !namespace_segment(name) {
                    return None;
                }
                match marker {
                    '#' => {
                        selector.parts.push((true, name.into()));
                        specificity.0 += 1;
                    }
                    '.' => {
                        selector.parts.push((false, name.into()));
                        selector.class_bits |= class_bit(name);
                        specificity.1 += 1;
                    }
                    ':' => {
                        if name == "rtl" {
                            selector.rtl = true;
                        } else {
                            selector.states |= pseudo(name)?;
                        }
                        specificity.1 += 1;
                    }
                    _ => unreachable!(),
                }
            } else {
                break;
            }
        }
        specificity.2 += usize::from(!tag.is_empty() || selector.part.is_some());
        (original.len() != input.len()).then_some((selector, specificity))
    }

    fn is_dynamic(&self) -> bool {
        !self.states.is_empty() || self.attrs.iter().any(|(name, _)| runtime_attr(name))
    }

    fn matches_static(&self, tag: &str, node: &NodeStyleState) -> bool {
        (self.tag.is_empty() || self.tag == tag)
            && (!self.rtl || node.rtl)
            && self
                .part
                .as_deref()
                .is_none_or(|part| node.part.as_deref() == Some(part))
            && node.class_bits & self.class_bits == self.class_bits
            && self.parts.iter().all(|(id, name)| {
                if *id {
                    node.selector_id.as_ref() == Some(name)
                } else {
                    node.classes.contains(name)
                }
            })
            && self
                .attrs
                .iter()
                .all(|attr| runtime_attr(&attr.0) || authored_attr(node, attr))
    }

    fn matches_state(&self, node: &NodeStyleState, runtime: RuntimeAttrs<'_>) -> bool {
        node.pseudo.contains(self.states)
            && self.attrs.iter().all(|attr @ (name, expected)| {
                !runtime_attr(name)
                    || authored_attr(node, attr)
                    || runtime.is_some_and(|(tree, id)| {
                        tree.state_attr_matches(id, name, expected.as_deref())
                    })
            })
    }
}

pub(super) fn runtime_attr(name: &str) -> bool {
    name.starts_with("data-")
}

fn authored_attr(node: &NodeStyleState, (name, expected): &Attribute) -> bool {
    node.attrs.iter().any(|(attr, value)| {
        attr == name
            && *value != UiValue::Null
            && expected
                .as_deref()
                .is_none_or(|expected| attribute_eq(value, expected))
    })
}

fn attribute_eq(value: &UiValue, expected: &str) -> bool {
    match value {
        UiValue::Str(text) => text.as_ref() == expected,
        UiValue::Bool(flag) => expected.parse::<bool>() == Ok(*flag),
        UiValue::I64(number) => expected.parse::<i64>() == Ok(*number),
        UiValue::U64(number) => expected.parse::<u64>() == Ok(*number),
        UiValue::F64(number) => expected.parse::<f64>() == Ok(*number),
        _ => false,
    }
}

fn attribute(input: &mut &str, tag: &str) -> Option<Attribute> {
    *input = input.trim_start();
    let name = take_name(input);
    if name.is_empty() {
        return None;
    }
    *input = input.trim_start();
    let value = if consume(input, "=") {
        let tail = input.trim_start();
        let quote = tail.chars().next().filter(|ch| matches!(ch, '\'' | '"'))?;
        let (value, tail) = tail[1..].split_once(quote)?;
        *input = tail.trim_start();
        Some(value.into())
    } else {
        None
    };
    consume(input, "]").then(|| (canonical_property(tag, name).into(), value))
}

fn take_name<'a>(input: &mut &'a str) -> &'a str {
    let end = input
        .find(|ch: char| !ch.is_alphanumeric() && !matches!(ch, '-' | '_'))
        .unwrap_or(input.len());
    let (name, rest) = input.split_at(end);
    *input = rest;
    name
}

fn consume(input: &mut &str, prefix: &str) -> bool {
    if let Some(rest) = input.strip_prefix(prefix) {
        *input = rest;
        true
    } else {
        false
    }
}

pub(super) fn class_bit(name: &str) -> u64 {
    1 << (FxBuildHasher.hash_one(name) & 63)
}

fn pseudo(name: &str) -> Option<PseudoState> {
    use PseudoState as P;
    Some(match name {
        "hover" => P::HOVERED,
        "active" => P::ACTIVE,
        "focus" => P::FOCUSED,
        "focus-visible" => P::FOCUS_VISIBLE,
        "engaged" => P::ENGAGED,
        "focus-within" => P::FOCUS_WITHIN,
        "focus-visible-within" => P::FOCUS_VISIBLE_WITHIN,
        "disabled" => P::DISABLED,
        "drag-over" => P::DRAG_OVER,
        "checked" => P::CHECKED,
        "selected" => P::SELECTED,
        "invalid" => P::INVALID,
        "read-only" => P::READ_ONLY,
        "indeterminate" => P::INDETERMINATE,
        "open" => P::OPEN,
        "exiting" => P::EXITING,
        "starting" => P::STARTING,
        "ending" => P::ENDING,
        "empty" => P::EMPTY,
        "placeholder-shown" => P::PLACEHOLDER_SHOWN,
        "dragging" => P::DRAGGING,
        "resizing" => P::RESIZING,
        _ => return None,
    })
}
